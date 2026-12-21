//! C ABI for Wi-Fi devices and the RADIO page: the Wi-Fi routes, picking
//! one, Take Control, the link status (liveness, access problem, notices,
//! wired-only gating), and Settings > Wireless over local USB (join, scan,
//! adoption, control switches, resets, Bluetooth). Lists and results come
//! back as JSON, like `dspi_link_*_json`: each `*_json` call returns the
//! length the JSON needs including its NUL (0: nothing), and copies as much
//! as fits.
//!
//! Call `dspi_wifi_init` once after `dspi_core_new` (and after
//! `dspi_link_remote_init`, so Wi-Fi routes join that device list), and
//! `dspi_wifi_shutdown` before `dspi_core_free`. Changes are announced
//! through one callback with a bit mask of `DSPI_WIFI_EVENT_*`, on a core
//! thread: forward it to the UI thread and re-read only what the bits name.
//! After `DSPI_WIFI_EVENT_SELECTION` reload the device state as after
//! `dspi_select_device` (a failover or "Back on USB" keeps it and delivers a
//! BULK_INVALIDATED, so `dspi_process_notifications` re-reads it).
//!
//! The `dspi_radio_*` operations work on the USB board the core has open;
//! the long ones (join, provision, scan, resets) run on a core thread and
//! report through `DSPI_WIFI_EVENT_RADIO` and `dspi_radio_op_json`. A
//! passphrase is copied once, sent, wiped, and never logged.

use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::adoption::{bt_refusal_text, Radio, Timing};
use super::controller::{self, CompositeRoutes, Controller, ControllerTuning, SlotHost, RESYNC_PACKET};
use super::discovery::{DiscoveryTuning, DnsSdSource, MdnsSd};
use super::radio::{self, bluetooth, Area, Failure, JoinStage, RadioNotification, Security};
use super::store::{default_tokens, CachedTokens, RecordStore, TokenBackend};
use super::transport::WifiTransport;
use crate::link::client_ffi;
use crate::transport::{Device, NotificationSink, Transport};
use crate::{c_str, copy_out, with_core, FfiCore};

/// The Wi-Fi device list changed: re-read `dspi_wifi_devices_json` (and the
/// Link device list, which merges it).
pub const DSPI_WIFI_EVENT_DEVICES: u32 = 1;
/// The link status changed: re-read `dspi_wifi_status_json`.
pub const DSPI_WIFI_EVENT_STATUS: u32 = 2;
/// The core's device slot changed: reload the device state.
pub const DSPI_WIFI_EVENT_SELECTION: u32 = 4;
/// A notice appeared or ended (in `dspi_wifi_status_json`).
pub const DSPI_WIFI_EVENT_NOTICE: u32 = 8;
/// A Wireless operation moved on: re-read `dspi_radio_op_json`.
pub const DSPI_WIFI_EVENT_RADIO: u32 = 16;

const _: () = assert!(
    DSPI_WIFI_EVENT_DEVICES == controller::EVENT_DEVICES
        && DSPI_WIFI_EVENT_STATUS == controller::EVENT_STATUS
        && DSPI_WIFI_EVENT_SELECTION == controller::EVENT_SELECTION
        && DSPI_WIFI_EVENT_NOTICE == controller::EVENT_NOTICE
        && DSPI_WIFI_EVENT_RADIO == controller::EVENT_RADIO
);

/// `dspi_wifi_set_discovery` flags.
pub const DSPI_WIFI_DISCOVER_BROADCAST: u32 = 1;
pub const DSPI_WIFI_DISCOVER_MDNS: u32 = 2;
/// Unicast DISCOVER to adopted devices' last addresses.
pub const DSPI_WIFI_DISCOVER_KNOWN: u32 = 4;

/// `dspi_radio_reset` scopes (RADIO.WIFI_FORGET).
pub const DSPI_RADIO_RESET_WIRELESS: u8 = 1;
pub const DSPI_RADIO_RESET_PAIRINGS: u8 = 2;

/// `dspi_radio_presence` results.
pub const DSPI_RADIO_PRESENT: i32 = 1;
pub const DSPI_RADIO_ABSENT: i32 = 0;
pub const DSPI_RADIO_UNKNOWN: i32 = -1;

pub type DspiWifiEventCallback = extern "C" fn(events: u32, user_data: *mut c_void);

struct UserData(*mut c_void);
// SAFETY: the pointer is the caller's; it is only handed back to its callback.
unsafe impl Send for UserData {}
unsafe impl Sync for UserData {}

/// The core's slot, as the controller sees it.
struct Host {
    core: usize,
    callback: Mutex<Option<(DspiWifiEventCallback, UserData)>>,
    /// The Wi-Fi transport this side put in the core's slot.
    slot: Mutex<Option<Arc<WifiTransport>>>,
}

fn same(a: &Arc<dyn Transport>, b: &Arc<WifiTransport>) -> bool {
    Arc::as_ptr(a) as *const u8 == Arc::as_ptr(b) as *const u8
}

impl Host {
    fn ptr(&self) -> *mut FfiCore {
        self.core as *mut FfiCore
    }
}

impl SlotHost for Host {
    fn attach(&self, t: Arc<WifiTransport>, serial: &str, failover: bool) {
        let ptr = self.ptr();
        client_ffi::release_attached(ptr);
        with_core(ptr, |c| {
            let hub = c.device_manager.notify_hub();
            t.set_sink(Some(Arc::clone(&hub) as Arc<dyn NotificationSink>));
            c.device_manager.attach_remote(Arc::clone(&t) as Arc<dyn Transport>, serial);
            if failover {
                hub.push(RESYNC_PACKET.to_vec(), 0);
            } else {
                client_ffi::reset_state(c);
            }
        });
        *self.slot.lock().unwrap() = Some(t);
        crate::link::ffi::dspi_link_usb_changed(ptr);
    }

    fn detach(&self, back_on_usb: Option<&str>) {
        let ptr = self.ptr();
        let ours = self.slot.lock().unwrap().take();
        with_core(ptr, |c| {
            let dm = &mut c.device_manager;
            let in_slot = matches!((dm.transport(), &ours), (Some(a), Some(b)) if same(&a, b));
            let was = in_slot && dm.detach_remote();
            match back_on_usb {
                Some(serial) if dm.select_device(serial).is_ok() => dm.notify_hub().push(RESYNC_PACKET.to_vec(), 0),
                _ if was => client_ffi::reset_state(c),
                _ => {}
            }
        });
        crate::link::ffi::dspi_link_usb_changed(ptr);
    }

    fn sink(&self) -> Option<Arc<dyn NotificationSink>> {
        // Connected first, put in the slot after: nothing reaches the core
        // until then.
        None
    }

    fn emit(&self, bits: u32) {
        if bits & (DSPI_WIFI_EVENT_DEVICES | DSPI_WIFI_EVENT_SELECTION | DSPI_WIFI_EVENT_STATUS) != 0 {
            if let Some(svc) = client_ffi::client(self.ptr()) {
                let s = Arc::clone(&svc);
                svc.queue().post(move || s.composite().wifi_changed());
            }
        }
        if bits & (DSPI_WIFI_EVENT_SELECTION | DSPI_WIFI_EVENT_STATUS) != 0 {
            // The hub shares the Wi-Fi device while this Console drives it.
            crate::link::ffi::wifi_share_changed(self.ptr());
        }
        let cb = self.callback.lock().unwrap().as_ref().map(|(f, u)| (*f, u.0));
        if let Some((f, u)) = cb {
            f(bits, u);
        }
    }
}

/// A Wireless operation and its outcome.
#[derive(Default)]
struct Op {
    name: String,
    running: bool,
    stage: Option<JoinStage>,
    result: Option<Value>,
    scan: Vec<Value>,
    /// Its thread, for shutdown to wait on.
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The Wi-Fi side for the hub: the device the core is on over Wi-Fi while
/// this Console holds it, a failover in progress, or a device another
/// controller took. Takes no core lock.
pub(crate) fn share_state(core: *mut FfiCore) -> crate::link::usb_device::WifiShare {
    let Some((c, host, _)) = find(core) else { return Default::default() };
    let in_slot = host.slot.lock().unwrap().clone();
    c.share_state(in_slot.as_ref())
}

struct Entry {
    core: usize,
    controller: Arc<Controller>,
    host: Arc<Host>,
    op: Arc<Mutex<Op>>,
}

static WIFI: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn find(core: *const FfiCore) -> Option<(Arc<Controller>, Arc<Host>, Arc<Mutex<Op>>)> {
    WIFI.lock()
        .unwrap()
        .iter()
        .find(|e| e.core == core as usize)
        .map(|e| (Arc::clone(&e.controller), Arc::clone(&e.host), Arc::clone(&e.op)))
}

fn write_json(v: Option<Value>, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let Some(v) = v else { return 0 };
    let s = v.to_string();
    copy_out(&s, out_buf, buf_len);
    (s.len() + 1) as u32
}

/// Set up Wi-Fi devices for `core`: the records (`wifi-devices.json`) and
/// tokens (Secret Service, else `wifi-tokens.json`, 0600) in `data_dir`
/// (null: `$XDG_CONFIG_HOME/DSPi/DSPi Console`). Discovery stays off until
/// `dspi_wifi_set_discovery`. False if already set up.
#[no_mangle]
pub extern "C" fn dspi_wifi_init(core: *mut FfiCore, data_dir: *const c_char, callback: Option<extern "C" fn(events: u32, user_data: *mut c_void)>, user_data: *mut c_void) -> bool {
    if core.is_null() || find(core).is_some() {
        return false;
    }
    let Some(dir) = c_str(data_dir).filter(|d| !d.is_empty()).map(PathBuf::from).or_else(crate::link::service::default_data_dir) else {
        return false;
    };
    let tokens: Arc<dyn TokenBackend> = Arc::new(CachedTokens::new(default_tokens(&dir)));
    // Called on the UI thread: a command it sends over Wi-Fi then never
    // waits more than a second (as dspi_link_remote_init).
    let tuning = ControllerTuning { ui_thread: Some(std::thread::current().id()), ..ControllerTuning::default() };
    init_with(core, RecordStore::in_dir(&dir), tokens, tuning, callback, user_data)
}

pub(crate) fn init_with(
    core: *mut FfiCore,
    records: RecordStore,
    tokens: Arc<dyn TokenBackend>,
    tuning: ControllerTuning,
    callback: Option<extern "C" fn(events: u32, user_data: *mut c_void)>,
    user_data: *mut c_void,
) -> bool {
    let host = Arc::new(Host { core: core as usize, callback: Mutex::new(callback.map(|f| (f, UserData(user_data)))), slot: Mutex::new(None) });
    let controller = Controller::new(Arc::clone(&host) as Arc<dyn SlotHost>, records, tokens, tuning);
    if let Some(svc) = client_ffi::client(core) {
        svc.composite().set_wifi_routes(Some(Arc::new(CompositeRoutes(Arc::downgrade(&controller)))));
    }
    WIFI.lock().unwrap().push(Entry { core: core as usize, controller, host, op: Arc::default() });
    usb_changed(core);
    true
}

/// Say BYE to the Wi-Fi device (if any), stop discovery and forget `core`.
#[no_mangle]
pub extern "C" fn dspi_wifi_shutdown(core: *mut FfiCore) {
    let e = {
        let mut list = WIFI.lock().unwrap();
        list.iter().position(|e| e.core == core as usize).map(|i| list.remove(i))
    };
    let Some(e) = e else { return };
    if let Some(svc) = client_ffi::client(core) {
        svc.composite().set_wifi_routes(None);
    }
    *e.host.callback.lock().unwrap() = None;
    let ours = e.host.slot.lock().unwrap().take();
    e.controller.shutdown();
    // A Wireless operation still running holds only its USB transport; wait
    // a moment for it, then let it finish on its own (its events go nowhere).
    let op_thread = e.op.lock().unwrap().thread.take();
    if let Some(t) = op_thread {
        controller::join_bounded(t, std::time::Duration::from_secs(2));
    }
    if let Some(t) = ours {
        with_core(core, |c| {
            if c.device_manager.transport().is_some_and(|a| same(&a, &t)) {
                c.device_manager.detach_remote();
            }
        });
    }
}

/// Replace the event callback (null: none).
#[no_mangle]
pub extern "C" fn dspi_wifi_set_event_callback(core: *mut FfiCore, callback: Option<extern "C" fn(events: u32, user_data: *mut c_void)>, user_data: *mut c_void) {
    if let Some((_, host, _)) = find(core) {
        *host.callback.lock().unwrap() = callback.map(|f| (f, UserData(user_data)));
    }
}

/// Look for Wi-Fi devices with `DSPI_WIFI_DISCOVER_*` flags (rounds every
/// 5 s); 0 stops.
#[no_mangle]
pub extern "C" fn dspi_wifi_set_discovery(core: *mut FfiCore, flags: u32) {
    let Some((c, _, _)) = find(core) else { return };
    c.stop_discovery();
    if flags == 0 {
        return;
    }
    let mdns: Option<Box<dyn DnsSdSource>> = (flags & DSPI_WIFI_DISCOVER_MDNS != 0).then(|| Box::new(MdnsSd::default()) as Box<dyn DnsSdSource>);
    c.start_discovery(DiscoveryTuning { broadcast: flags & DSPI_WIFI_DISCOVER_BROADCAST != 0, ..DiscoveryTuning::default() }, mdns);
}

/// Every device this computer may drive over Wi-Fi:
/// `[{serial, name, host, port, adopted, open_mode, in_use, in_use_by,
/// in_use_text, take_control_help, active, liveness, route_id, label}]`.
#[no_mangle]
pub extern "C" fn dspi_wifi_devices_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(find(core).map(|(c, _, _)| c.routes_json()), out_buf, buf_len)
}

/// How many Wi-Fi devices this computer keeps a record of (adopted here, or
/// remembered): discovery runs while there is one (macOS).
#[no_mangle]
pub extern "C" fn dspi_wifi_record_count(core: *mut FfiCore) -> u32 {
    find(core).map(|(c, _, _)| c.records().all().map(|r| r.len() as u32).unwrap_or(0)).unwrap_or(0)
}

/// Every device discovery has seen, adopted or not (Settings > Wireless):
/// `[{id, serial, mac, host, port, name, firmware, token_provisioned,
/// open_mode, holder, ...}]`.
#[no_mangle]
pub extern "C" fn dspi_wifi_discovered_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(find(core).map(|(c, _, _)| Value::Array(c.discovery().devices().iter().map(|f| f.to_json()).collect())), out_buf, buf_len)
}

/// Use `serial` over Wi-Fi (as the picker's "via Wi-Fi" route). Connects on
/// a core thread; `DSPI_WIFI_EVENT_SELECTION` follows. False without a path.
#[no_mangle]
pub extern "C" fn dspi_wifi_select(core: *mut FfiCore, serial: *const c_char) -> bool {
    let (Some((c, _, _)), Some(serial)) = (find(core), c_str(serial)) else { return false };
    if let Some(svc) = client_ffi::client(core) {
        let s = Arc::clone(&svc);
        let owned = serial.to_string();
        // Through the device list, so it knows the slot moved; directly when
        // the list has not caught up with the route yet.
        return svc.queue().sync(move || s.composite().select(&owned, Some(crate::link::client::composite::WIFI_ROUTE))).unwrap_or(false)
            || c.select(serial);
    }
    c.select(serial)
}

/// Take Control of `serial` from whoever holds it. Call only from a
/// person's action, after the unsaved-changes prompts.
#[no_mangle]
pub extern "C" fn dspi_wifi_take_control(core: *mut FfiCore, serial: *const c_char) -> bool {
    let (Some((c, _, _)), Some(serial)) = (find(core), c_str(serial)) else { return false };
    c.take_control(serial)
}

/// Leave the Wi-Fi device (BYE) and empty the core's slot.
#[no_mangle]
pub extern "C" fn dspi_wifi_disconnect(core: *mut FfiCore) {
    if let Some((c, _, _)) = find(core) {
        c.disconnect();
    }
}

/// The link status: `{link: usb|wifi, serial, liveness, holding,
/// connecting, failing_over, via_failover, wifi_host, access_problem,
/// access_message, conflict: {holder, take_control_help}, notice, error,
/// available, telemetry_live, firmware_install_available,
/// firmware_install_help, wired_only_help, wireless_help,
/// token_store_locked, token_store_message}`.
#[no_mangle]
pub extern "C" fn dspi_wifi_status_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(find(core).map(|(c, _, _)| c.status_json()), out_buf, buf_len)
}

/// True when the device refuses this command from the network (wired-only
/// controls are disabled over Wi-Fi with "Available over USB only.").
#[no_mangle]
pub extern "C" fn dspi_wifi_refused_over_wifi(cmd_id: u16, is_set: bool) -> bool {
    crate::registry::lookup(cmd_id).is_some_and(|c| super::wire::is_refused_over_wifi(c, is_set))
}

/// Decode a RADIO/Bluetooth notification (0x12–0x14) as JSON; 0 for any
/// other packet.
#[no_mangle]
pub extern "C" fn dspi_wifi_decode_notification_json(packet: *const u8, len: u32, out_buf: *mut c_char, buf_len: u32) -> u32 {
    if packet.is_null() {
        return 0;
    }
    // SAFETY: the caller's buffer of `len` bytes.
    let p = unsafe { std::slice::from_raw_parts(packet, len as usize) };
    write_json(RadioNotification::decode(p).map(|n| n.to_json()), out_buf, buf_len)
}

/// Every Wireless and Bluetooth string the UI shows (macOS copy, "this
/// computer").
#[no_mangle]
pub extern "C" fn dspi_radio_strings_json(out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(Some(json!({"wireless": radio::copy_json(), "bluetooth": bluetooth::copy_json()})), out_buf, buf_len)
}

// ── RADIO: reads over USB or Wi-Fi, changes over USB only ──

/// The USB board the core has open (never a Wi-Fi or hub one).
fn usb_device(core: *mut FfiCore) -> Option<Device> {
    with_core(core, |c| {
        let dm = &c.device_manager;
        if dm.remote_serial().is_some() || dm.usb_transport().is_none() {
            return None;
        }
        dm.device()
    })
}

/// The board the core is on over USB or over Wi-Fi (never one reached
/// through a hub), for reads: the Wireless page and the Bluetooth section
/// show over Wi-Fi too, read-only (macOS).
fn readable_device(core: *mut FfiCore) -> Option<Device> {
    usb_device(core).or_else(|| {
        let (_, host, _) = find(core)?;
        let ours = host.slot.lock().unwrap().clone()?;
        with_core(core, |c| {
            let dm = &c.device_manager;
            if dm.transport().is_some_and(|a| same(&a, &ours)) {
                dm.device()
            } else {
                None
            }
        })
    })
}

/// Whether the board the core is on (over USB or Wi-Fi) has a radio
/// (RADIO.PRESENCE); UNKNOWN for none or one reached through a hub.
#[no_mangle]
pub extern "C" fn dspi_radio_presence(core: *mut FfiCore) -> i32 {
    match readable_device(core) {
        Some(d) if d.implements(&crate::registry::vc::RADIO::PRESENCE) == Some(false) => DSPI_RADIO_ABSENT,
        Some(d) => {
            if radio::radio_present(&d) {
                DSPI_RADIO_PRESENT
            } else {
                DSPI_RADIO_ABSENT
            }
        }
        None => DSPI_RADIO_UNKNOWN,
    }
}

fn with_radio<R>(core: *mut FfiCore, f: impl FnOnce(&Radio) -> R) -> Option<R> {
    let (c, _, _) = find(core)?;
    let dev = readable_device(core)?;
    let r = Radio { dev: &dev, tokens: &**c.tokens(), records: c.records(), timing: Timing::default() };
    Some(f(&r))
}

/// The Wireless page's state (read over USB or Wi-Fi): `{ok: true, snapshot: {...}}` or
/// `{ok: false, error: {...}}`. A few GETs; call off the GUI thread if it
/// must never wait.
#[no_mangle]
pub extern "C" fn dspi_radio_snapshot_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let v = with_radio(core, |r| match r.snapshot() {
        Ok(s) => json!({"ok": true, "snapshot": s.to_json()}),
        Err(e) => json!({"ok": false, "error": e.to_json(Area::Network, None)}),
    });
    write_json(v, out_buf, buf_len)
}

/// Bluetooth (read over USB or Wi-Fi): `{ok, config: {sink, discoverable, connectable,
/// auto_switch, raw}, live: {...}}`.
#[no_mangle]
pub extern "C" fn dspi_radio_bt_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let v = with_radio(core, |r| match (r.bt_config(), r.bt_live()) {
        (Ok(c), live) => json!({"ok": true, "config": c.to_json(), "live": live.ok().map(|l| l.to_json())}),
        (Err(e), _) => json!({"ok": false, "error": e.to_json(Area::Network, None)}),
    });
    write_json(v, out_buf, buf_len)
}

/// The running or last Wireless operation: `{op, running, stage, result:
/// {ok, snapshot | error | bluetooth}, networks: [...]}`.
#[no_mangle]
pub extern "C" fn dspi_radio_op_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let v = find(core).map(|(_, _, op)| {
        let o = op.lock().unwrap();
        json!({
            "op": o.name,
            "running": o.running,
            "stage": o.stage.map(|s| s.as_str()),
            "result": o.result,
            "networks": o.scan,
        })
    });
    write_json(v, out_buf, buf_len)
}

type Work = Box<dyn FnOnce(&Radio, &dyn Fn(JoinStage)) -> Result<Value, Failure> + Send>;

/// Run `work` on a core thread against the open USB board. False when no
/// USB board is open or an operation is already running.
fn start_op(core: *mut FfiCore, name: &str, area: Area, ssid: Option<String>, work: Work) -> bool {
    let Some((c, host, op)) = find(core) else { return false };
    let Some(dev) = usb_device(core) else { return false };
    {
        let mut o = op.lock().unwrap();
        if o.running {
            return false;
        }
        *o = Op { name: name.into(), running: true, ..Op::default() };
    }
    host.emit(DSPI_WIFI_EVENT_RADIO);
    let name = name.to_string();
    let op_cell = Arc::clone(&op);
    let spawned = std::thread::Builder::new()
        .name(format!("wifi radio {name}"))
        .spawn(move || {
            // A person started this: a locked keyring may show its unlock
            // prompt (this thread can wait for them).
            super::secret::allow_prompts(true);
            let r = Radio { dev: &dev, tokens: &**c.tokens(), records: c.records(), timing: Timing::default() };
            let (op2, host2) = (Arc::clone(&op), Arc::clone(&host));
            let progress = move |s: JoinStage| {
                op2.lock().unwrap().stage = Some(s);
                host2.emit(DSPI_WIFI_EVENT_RADIO);
            };
            let out = work(&r, &progress);
            let result = match out {
                Ok(v) => {
                    let mut v = v;
                    v["ok"] = json!(true);
                    v
                }
                Err(e) => json!({"ok": false, "error": e.to_json(area, ssid.as_deref()),
                                 "bluetooth_message": bt_refusal_text(e.status)}),
            };
            log::info!("[WIFI] {name}: {}", if result["ok"] == true { "done" } else { "failed" });
            {
                let mut o = op.lock().unwrap();
                o.running = false;
                if let Some(n) = result.get("networks").cloned() {
                    o.scan = n.as_array().cloned().unwrap_or_default();
                }
                o.result = Some(result);
            }
            // Adoption and resets change the routes.
            host.emit(DSPI_WIFI_EVENT_RADIO | DSPI_WIFI_EVENT_DEVICES);
        });
    match spawned {
        Ok(h) => {
            op_cell.lock().unwrap().thread = Some(h);
            true
        }
        Err(_) => {
            op_cell.lock().unwrap().running = false;
            false
        }
    }
}

fn snap(r: Result<radio::RadioSnapshot, Failure>) -> Result<Value, Failure> {
    r.map(|s| json!({"snapshot": s.to_json()}))
}

/// Join a network: `security` 0 auto, 1 open, 2 WPA2, 3 WPA3, 4 WPA2/WPA3;
/// `country` a two-letter code or null. Progress stages through
/// `dspi_radio_op_json`.
#[no_mangle]
pub extern "C" fn dspi_radio_join(core: *mut FfiCore, ssid: *const c_char, passphrase: *const c_char, security: u8, country: *const c_char) -> bool {
    let (Some(ssid), Some(security)) = (c_str(ssid).map(str::to_string), Security::from_u8(security)) else { return false };
    // Wiped when the work is dropped: after the join, or at once when
    // start_op refuses (no USB board, an operation already running).
    let pass = Passphrase(c_str(passphrase).unwrap_or("").to_string());
    let country = c_str(country).filter(|c| !c.is_empty()).map(str::to_string);
    let s2 = ssid.clone();
    start_op(
        core,
        "join",
        Area::Network,
        Some(ssid.clone()),
        Box::new(move |r, progress| snap(r.join(&s2, &pass.0, security, country.as_deref(), progress))),
    )
}

/// This side's copy of a join passphrase, zeroed when dropped.
struct Passphrase(String);

impl Passphrase {
    fn wipe(&mut self) {
        // SAFETY: zero bytes are valid UTF-8.
        unsafe { self.0.as_bytes_mut().fill(0) };
    }
}

impl Drop for Passphrase {
    fn drop(&mut self) {
        self.wipe();
    }
}

#[no_mangle]
pub extern "C" fn dspi_radio_forget_network(core: *mut FfiCore) -> bool {
    start_op(core, "forget_network", Area::Network, None, Box::new(|r, _| snap(r.forget_network())))
}

#[no_mangle]
pub extern "C" fn dspi_radio_set_join_enabled(core: *mut FfiCore, on: bool) -> bool {
    start_op(core, "set_join_enabled", Area::Network, None, Box::new(move |r, _| snap(r.set_join_enabled(on))))
}

/// Adopt the device: a new token for this computer and UDP control on.
/// `port` 0 keeps the stored one; `allow_replace` replaces a token another
/// computer set (after the user confirmed); `name` names the record.
#[no_mangle]
pub extern "C" fn dspi_radio_provision(core: *mut FfiCore, port: u16, allow_replace: bool, name: *const c_char) -> bool {
    let name = c_str(name).map(str::to_string);
    start_op(
        core,
        "provision",
        Area::Control,
        None,
        Box::new(move |r, _| snap(r.provision((port != 0).then_some(port), allow_replace, name.as_deref()))),
    )
}

#[no_mangle]
pub extern "C" fn dspi_radio_disable_control(core: *mut FfiCore) -> bool {
    start_op(core, "disable_control", Area::Control, None, Box::new(|r, _| snap(r.disable_control())))
}

#[no_mangle]
pub extern "C" fn dspi_radio_set_open_mode(core: *mut FfiCore, on: bool) -> bool {
    start_op(core, "set_open_mode", Area::Control, None, Box::new(move |r, _| snap(r.set_open_mode(on))))
}

/// `DSPI_RADIO_RESET_WIRELESS` (every radio setting, this computer's token
/// and every pairing) or `DSPI_RADIO_RESET_PAIRINGS` (Bluetooth pairings
/// only).
#[no_mangle]
pub extern "C" fn dspi_radio_reset(core: *mut FfiCore, scope: u8) -> bool {
    match scope {
        DSPI_RADIO_RESET_WIRELESS => start_op(core, "reset_wireless", Area::Reset, None, Box::new(|r, _| snap(r.reset_wireless()))),
        DSPI_RADIO_RESET_PAIRINGS => start_op(
            core,
            "forget_pairings",
            Area::Reset,
            None,
            Box::new(|r, _| r.forget_pairings().map(|l| json!({"bluetooth": l.to_json()}))),
        ),
        _ => false,
    }
}

/// Scan for networks (`hidden_ssid` to probe one that does not broadcast);
/// the list arrives as `networks` in `dspi_radio_op_json`.
#[no_mangle]
pub extern "C" fn dspi_radio_scan(core: *mut FfiCore, hidden_ssid: *const c_char) -> bool {
    let hidden = c_str(hidden_ssid).filter(|s| !s.is_empty()).map(str::to_string);
    start_op(
        core,
        "scan",
        Area::Network,
        None,
        Box::new(move |r, _| {
            r.scan(hidden.as_deref()).map(|list| {
                json!({"networks": list.iter().map(|e| json!({
                    "ssid": e.ssid, "bssid": e.bssid, "channel": e.channel, "rssi": e.rssi,
                    "secured": e.secured(), "signal": radio::signal_word(e.rssi as i32),
                })).collect::<Vec<_>>()})
            })
        }),
    )
}

/// Write the Bluetooth switches (bits 0x01 sink, 0x02 discoverable, 0x04
/// connectable, 0x08 auto switch; other bits as read). A refusal while
/// Bluetooth is the input source carries `bluetooth_message`.
#[no_mangle]
pub extern "C" fn dspi_radio_set_bt_config(core: *mut FfiCore, bits: u8) -> bool {
    start_op(
        core,
        "set_bt_config",
        Area::Network,
        None,
        Box::new(move |r, _| r.set_bt_config(bluetooth::Config::from_raw(bits)).map(|c| json!({"bluetooth": c.to_json()}))),
    )
}

// ── Hooks ──

/// After every hotplug change and USB select (from `dspi_link_usb_changed`):
/// failover when the open board leaves USB, back to USB when it returns, and
/// letting go of Wi-Fi when the core left it on its own.
pub(crate) fn usb_changed(core: *mut FfiCore) {
    let Some((c, host, _)) = find(core) else { return };
    let ours = host.slot.lock().unwrap().clone();
    let (devices, open, left_wifi) = with_core(core, |cr| {
        let dm = &cr.device_manager;
        let mut devices: Vec<String> = dm.known_devices().iter().map(|d| d.serial_str().to_owned()).collect();
        devices.sort();
        let open = dm.usb_transport().and_then(|t| dm.selected_serial().map(|s| (s.to_owned(), t.generation())));
        let left = ours.as_ref().is_some_and(|w| !dm.transport().is_some_and(|a| same(&a, w)));
        (devices, open, left)
    });
    if left_wifi {
        *host.slot.lock().unwrap() = None;
        c.release();
    }
    c.usb_changed(devices, open);
}

#[cfg(all(test, not(dspi_no_fake_wire)))]
mod tests {
    use super::*;
    use crate::wifi::fake::{FakeDevice, Model};
    use crate::wifi::store::{MemoryTokens, WifiRecord};
    use std::ffi::CString;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    /// m19: a refused join still wipes this side's copy of the passphrase.
    #[test]
    fn a_refused_join_wipes_the_passphrase() {
        let mut p = Passphrase("hunter22".into());
        p.wipe();
        assert!(p.0.bytes().all(|b| b == 0) && p.0.len() == 8);
        // No core set up: start_op refuses, and the work (which owns the
        // copy) is dropped at once rather than leaked.
        struct Probe(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Probe {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe = Probe(Arc::clone(&dropped));
        let refused = start_op(std::ptr::null_mut(), "join", Area::Network, None, Box::new(move |_r, _p| {
            let _keep = &probe;
            Err(Failure::of(super::radio::ErrorKind::Disconnected))
        }));
        assert!(!refused);
        assert!(dropped.load(Ordering::SeqCst), "the refused work was dropped");
    }

    fn json_of(f: impl Fn(*mut c_char, u32) -> u32) -> Value {
        let n = f(std::ptr::null_mut(), 0);
        assert!(n > 0);
        let mut buf = vec![0u8; n as usize];
        assert_eq!(f(buf.as_mut_ptr() as *mut c_char, n), n);
        serde_json::from_slice(&buf[..n as usize - 1]).unwrap()
    }

    static EVENTS: AtomicU32 = AtomicU32::new(0);
    extern "C" fn on_event(bits: u32, _u: *mut c_void) {
        EVENTS.fetch_or(bits, Ordering::SeqCst);
    }

    fn wait(what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < end, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The whole path through the C ABI against the firmware's ctrl_wire:
    /// the route found by unicast DISCOVER, picked, the core's device on it,
    /// commands through the core, Take Control, the status, and back.
    #[test]
    fn a_wifi_device_becomes_the_cores_device_through_the_c_abi() {
        const SN: &str = "AAAA000000000001";
        let token = [3u8, 1, 4, 1, 5, 9, 2, 6];
        let dev = FakeDevice::start(Model::new(SN), Some(token));
        let dir = std::env::temp_dir().join(format!("dspi-wifi-ffi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let records = RecordStore::in_dir(&dir);
        records
            .put(WifiRecord {
                serial: SN.into(),
                mac: None,
                name: Some("Kitchen".into()),
                port: dev.port(),
                last_host: Some("127.0.0.1".into()),
                token_set_here: true,
                open_mode: false,
                adopted_at: 1,
            })
            .unwrap();
        let tokens = Arc::new(MemoryTokens::default());
        tokens.set(SN, &token).unwrap();
        let core = crate::dspi_core_new();
        assert!(init_with(core, records, tokens, ControllerTuning::default(), Some(on_event), std::ptr::null_mut()));
        let d = CString::new(dir.to_str().unwrap()).unwrap();
        assert!(!dspi_wifi_init(core, d.as_ptr(), None, std::ptr::null_mut()), "once per core");
        assert_eq!(json_of(|b, n| dspi_wifi_status_json(core, b, n))["link"], "usb");
        assert_eq!(dspi_radio_presence(core), DSPI_RADIO_UNKNOWN, "no USB board");
        assert!(!dspi_radio_scan(core, std::ptr::null()), "radio operations need USB");

        // Known hosts only: unicast to 127.0.0.1, nothing on the network.
        dspi_wifi_set_discovery(core, DSPI_WIFI_DISCOVER_KNOWN);
        wait("route", || json_of(|b, n| dspi_wifi_devices_json(core, b, n)).as_array().is_some_and(|a| !a.is_empty()));
        let routes = json_of(|b, n| dspi_wifi_devices_json(core, b, n));
        assert_eq!(routes[0]["serial"], SN);
        assert_eq!(routes[0]["label"], "via Wi-Fi");
        dspi_wifi_set_discovery(core, 0);

        let s = CString::new(SN).unwrap();
        EVENTS.store(0, Ordering::SeqCst);
        assert!(dspi_wifi_select(core, s.as_ptr()));
        // The connect thread fills the core's slot, then announces it: the
        // event can come a moment after the core reports a device.
        wait("selected", || crate::dspi_is_connected(core));
        wait("selection event", || EVENTS.load(Ordering::SeqCst) & DSPI_WIFI_EVENT_SELECTION != 0);
        let st = json_of(|b, n| dspi_wifi_status_json(core, b, n));
        assert_eq!(st["link"], "wifi");
        assert_eq!(st["firmware_install_available"], false);
        assert_eq!(st["wired_only_help"], "Available over USB only.");
        // Commands go through the core's device over UDP.
        let serial = with_core(core, |c| {
            c.device_manager.device().unwrap().transport.exec(&crate::transport::CmdRequest::get(&crate::registry::vc::SYS::SERIAL, 0, 16))
        });
        assert!(serial.unwrap().starts_with(SN.as_bytes()));
        assert!(dev.holder().is_some());
        assert!(dspi_wifi_take_control(core, s.as_ptr()));
        // Gating.
        assert!(dspi_wifi_refused_over_wifi(crate::registry::vc::RADIO::WIFI_SSID.id, true));
        assert!(!dspi_wifi_refused_over_wifi(crate::registry::vc::SYS::SERIAL.id, false));
        let note = json_of(|b, n| dspi_wifi_decode_notification_json([0x02u8, 0x13, 1, 0, 0, 0, 0, 0].as_ptr(), 8, b, n));
        assert!(note.is_object());
        assert!(json_of(|b, n| dspi_radio_strings_json(b, n))["wireless"].is_object());

        dspi_wifi_disconnect(core);
        assert!(!crate::dspi_is_connected(core));
        wait("BYE", || dev.holder().is_none());
        dspi_wifi_shutdown(core);
        crate::dspi_core_free(core);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
