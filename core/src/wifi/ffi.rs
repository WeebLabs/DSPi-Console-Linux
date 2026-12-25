//! C ABI for Wi-Fi (and Bluetooth) devices and the RADIO page: their routes, picking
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
//! `dspi_select_device` (a move between links or "Back on USB" keeps it and delivers a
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

use super::adoption::{Radio, Timing};
use super::controller::{self, CompositeRoutes, Controller, ControllerTuning, SlotHost, RESYNC_PACKET};
use super::discovery::{DiscoveryTuning, DnsSdSource, MdnsSd};
use super::inputs::Inputs;
use super::radio::{self, bluetooth, Area, Failure, JoinStage, RadioNotification, Security};
use super::sources::refusal_message;
use super::store::{default_tokens, CachedTokens, RecordStore, TokenBackend};
use super::sleep::SleepWatch;
use super::transport::WifiTransport;
use crate::ble::bluez::Bus;
use crate::ble::coordinator::{BleCoordinator, BleEvent, Wiring};
use crate::ble::records::BleRecords;
use crate::link::client_ffi;
use crate::transport::{Device, NotificationSink, Transport};
use crate::types::{WIRELESS_ENABLED, WIRELESS_SOURCE_BLUETOOTH};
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
    fn attach(&self, t: Arc<WifiTransport>, serial: &str, continues: bool) {
        let ptr = self.ptr();
        client_ffi::release_attached(ptr);
        if let Some(svc) = client_ffi::client(ptr) {
            svc.composite().local_took_over();
        }
        with_core(ptr, |c| {
            let hub = c.device_manager.notify_hub();
            t.set_sink(Some(Arc::clone(&hub) as Arc<dyn NotificationSink>));
            let analysing = c.device_manager.rta_running();
            c.device_manager.attach_remote(Arc::clone(&t) as Arc<dyn Transport>, serial);
            if continues {
                hub.push(RESYNC_PACKET.to_vec(), 0);
                // The UI does not load the device again: the analyser goes on.
                if analysing {
                    c.device_manager.start_rta();
                }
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
        // Kept open for sharing, or opened again: the UI goes on with its
        // state and is told to read the parameters again.
        fn go_on(c: &mut crate::DspiCore, analysing: bool) {
            c.device_manager.notify_hub().push(RESYNC_PACKET.to_vec(), 0);
            if analysing {
                c.device_manager.start_rta();
            }
        }
        let (open, analysing) = with_core(ptr, |c| {
            let dm = &mut c.device_manager;
            let in_slot = matches!((dm.transport(), &ours), (Some(a), Some(b)) if same(&a, b));
            let analysing = dm.rta_running();
            if let Some(serial) = back_on_usb {
                if dm.resume_usb(serial) {
                    go_on(c, analysing);
                    return (None, analysing);
                }
                let protocol = dm.protocol();
                let open = dm.begin_open(serial, true);
                if in_slot {
                    dm.hold(protocol);
                }
                return (Some(open), analysing);
            }
            if in_slot && dm.detach_remote() {
                client_ffi::reset_state(c);
            }
            (None, analysing)
        });
        crate::link::ffi::dspi_link_usb_changed(ptr);
        if let Some(open) = open {
            // Not on this thread, which may be the UI's: a board just plugged
            // in is still booting
            crate::connect::open_on_thread(ptr, open, move |c, ok| {
                if ok {
                    go_on(c, analysing);
                } else {
                    client_ffi::reset_state(c);
                }
            });
        }
    }

    fn sink(&self) -> Option<Arc<dyn NotificationSink>> {
        // Connected first, put in the slot after: nothing reaches the core
        // until then.
        None
    }

    fn may_auto_connect(&self) -> bool {
        client_ffi::client(self.ptr()).is_none_or(|s| !s.composite().is_remote_picked())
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
    /// The network it is about, if any.
    ssid: Option<String>,
    stage: Option<JoinStage>,
    result: Option<Value>,
    scan: Vec<Value>,
    /// Its thread, for shutdown to wait on.
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The wireless side for the hub: the device the core is on while this
/// Console holds it, one changing links, or a device another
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
    ble: Arc<BleRecords>,
    inputs: Arc<Inputs>,
    bluetooth: Option<Arc<BleCoordinator>>,
    sleep: Option<SleepWatch>,
    /// The USB connection whose Bluetooth control was read.
    learned: u64,
}

static WIFI: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn find(core: *const FfiCore) -> Option<(Arc<Controller>, Arc<Host>, Arc<Mutex<Op>>)> {
    WIFI.lock()
        .unwrap()
        .iter()
        .find(|e| e.core == core as usize)
        .map(|e| (Arc::clone(&e.controller), Arc::clone(&e.host), Arc::clone(&e.op)))
}

/// The boards with Bluetooth control, and the Inputs page's radio settings.
fn parts(core: *const FfiCore) -> Option<(Arc<BleRecords>, Arc<Inputs>)> {
    WIFI.lock().unwrap().iter().find(|e| e.core == core as usize).map(|e| (Arc::clone(&e.ble), Arc::clone(&e.inputs)))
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
    let cached = CachedTokens::new(default_tokens(&dir));
    let tokens: Arc<dyn TokenBackend> = Arc::clone(&cached) as Arc<dyn TokenBackend>;
    // Called on the UI thread: a command it sends over Wi-Fi then never
    // waits more than a second (as dspi_link_remote_init).
    let tuning = ControllerTuning { ui_thread: Some(std::thread::current().id()), ..ControllerTuning::default() };
    // Nor for the keyring, which may have to be started first.
    let key = core as usize;
    cached.spare(std::thread::current().id(), Arc::new(move || records_changed(key as *mut FfiCore)));
    let up = init_with(core, RecordStore::in_dir(&dir), Arc::new(BleRecords::in_dir(&dir)), tokens, tuning, callback, user_data);
    if up {
        // A USB board that is open already comes before any other.
        usb_changed(core);
        start_bluetooth(core);
        watch_sleep(core);
    }
    up
}

/// Bluetooth LE control. The computer's Bluetooth is not used, nor asked
/// for, until a device with that control on is known.
fn start_bluetooth(core: *mut FfiCore) {
    let (Some((c, _, _)), Some((records, _))) = (find(core), parts(core)) else { return };
    let tokens = Arc::clone(c.tokens());
    let weak = Arc::downgrade(&c);
    let events = Arc::new(move |ev: BleEvent| {
        let Some(c) = weak.upgrade() else { return };
        match ev {
            BleEvent::Radio(_) | BleEvent::Reachable => c.ble_changed(),
            BleEvent::Sighted(serial) => c.ble_sighted(&serial),
        }
    });
    let b = Arc::new(BleCoordinator::new(Wiring::system(records, Arc::new(move |s| tokens.get(s).ok().flatten()), c.identity().clone(), events)));
    c.set_ble(Some(Arc::clone(&b) as Arc<dyn controller::BleLinks>));
    b.start();
    if let Some(e) = WIFI.lock().unwrap().iter_mut().find(|e| e.core == core as usize) {
        e.bluetooth = Some(b);
    }
}

fn watch_sleep(core: *mut FfiCore) {
    let Some((c, _, _)) = find(core) else { return };
    let weak = Arc::downgrade(&c);
    let w = SleepWatch::start(Bus::System, Arc::new(move |asleep| {
        if let Some(c) = weak.upgrade() {
            c.system_sleep(asleep);
        }
    }));
    if let Some(e) = WIFI.lock().unwrap().iter_mut().find(|e| e.core == core as usize) {
        e.sleep = Some(w);
    }
}

fn bluetooth_of(core: *const FfiCore) -> Option<Arc<BleCoordinator>> {
    WIFI.lock().unwrap().iter().find(|e| e.core == core as usize).and_then(|e| e.bluetooth.clone())
}

/// Tokens, adoptions or the boards' Bluetooth control changed.
fn records_changed(core: *mut FfiCore) {
    if let Some(b) = bluetooth_of(core) {
        b.records_changed();
    }
    if let Some((c, _, _)) = find(core) {
        c.records_changed();
    }
}

/// Whether the board that just came up on USB has Bluetooth control on: the
/// one thing that makes this Console use Bluetooth (macOS `learnOverUSB`).
fn learn_over_usb(core: *mut FfiCore) {
    let Some(dev) = usb_device(core) else { return };
    {
        let mut all = WIFI.lock().unwrap();
        let Some(e) = all.iter_mut().find(|e| e.core == core as usize) else { return };
        if e.bluetooth.is_none() || e.learned == dev.generation() {
            return;
        }
        e.learned = dev.generation();
    }
    let (Some((c, _, _)), Some((ble, _))) = (find(core), parts(core)) else { return };
    let key = core as usize;
    let _ = std::thread::Builder::new().name("ble learn".into()).spawn(move || {
        // After the reads of the whole state.
        std::thread::sleep(std::time::Duration::from_secs(1));
        let r = Radio { dev: &dev, tokens: &**c.tokens(), records: c.records(), ble: &ble, timing: Timing::default() };
        if r.learn_ble() {
            if let Some(b) = bluetooth_of(key as *const FfiCore) {
                b.records_changed();
            }
        }
    });
}

pub(crate) fn init_with(
    core: *mut FfiCore,
    records: RecordStore,
    ble: Arc<BleRecords>,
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
    WIFI.lock().unwrap().push(Entry { core: core as usize, controller, host, op: Arc::default(), ble, inputs: Arc::default(), bluetooth: None, sleep: None, learned: 0 });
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
    drop(e.sleep);
    // No more scanning or asking who is there; an open link holds on to the
    // computer's Bluetooth until its BYE is out.
    e.controller.set_ble(None);
    drop(e.bluetooth);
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
    pick(core, &c, serial, false)
}

/// Through the device list when there is one: it lets go of a board in use
/// behind a hub first.
fn pick(core: *mut FfiCore, c: &Arc<Controller>, serial: &str, take: bool) -> bool {
    if let Some(svc) = client_ffi::client(core) {
        let s = Arc::clone(&svc);
        let owned = serial.to_string();
        return svc.queue().sync(move || s.composite().pick_wireless(&owned, take)).unwrap_or(false);
    }
    if take { c.take_control(serial) } else { c.select(serial) }
}

/// Take Control of `serial` from whoever holds it. Call only from a
/// person's action, after the unsaved-changes prompts.
#[no_mangle]
pub extern "C" fn dspi_wifi_take_control(core: *mut FfiCore, serial: *const c_char) -> bool {
    let (Some((c, _, _)), Some(serial)) = (find(core), c_str(serial)) else { return false };
    pick(core, &c, serial, true)
}

/// Leave the Wi-Fi device (BYE) and empty the core's slot.
#[no_mangle]
pub extern "C" fn dspi_wifi_disconnect(core: *mut FfiCore) {
    if let Some((c, _, _)) = find(core) {
        c.disconnect();
    }
}

/// The board `serial` is about to restart, by anyone's command: it is waited
/// for, listed and selected, and nothing else is picked automatically
/// meanwhile (`awaited` in the status).
pub(crate) fn expect_return(core: *mut FfiCore, serial: &str) {
    if let Some((c, _, _)) = find(core) {
        c.expect_return(serial);
    }
}

/// A firmware install started or ended: the board it works on is waited for
/// whenever it leaves, for as long as the install runs.
#[no_mangle]
pub extern "C" fn dspi_wifi_set_installing(core: *mut FfiCore, on: bool) {
    if let Some((c, _, _)) = find(core) {
        c.set_installing(on);
    }
}

/// Show the keyring's own unlock prompt, because a person asked for it: the
/// tokens in it are read then (`token_store_locked` in the status). Returns
/// at once.
#[no_mangle]
pub extern "C" fn dspi_wifi_unlock_tokens(core: *mut FfiCore) {
    let Some((c, host, _)) = find(core) else { return };
    let key = core as usize;
    let _ = std::thread::Builder::new().name("wifi unlock".into()).spawn(move || {
        super::secret::allow_prompts(true);
        for r in c.records().all().unwrap_or_default() {
            // Dismissed: once is enough.
            if c.tokens().get(&r.serial) == Err(super::store::StoreError::Locked) {
                break;
            }
        }
        records_changed(key as *mut FfiCore);
        host.emit(DSPI_WIFI_EVENT_STATUS);
    });
}

/// The link status: `{link: usb|wifi|ble, serial, liveness, holding,
/// connecting, auto, moving, awaited, wifi_host, bluetooth: the computer's
/// (unknown|none|denied|off|on), liveness_message, access_problem,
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

/// The board the core is on, however it is reached, for reads: the Wireless
/// page and the radio inputs show off USB too, read-only (macOS).
fn readable_device(core: *mut FfiCore) -> Option<Device> {
    with_core(core, |c| c.device_manager.device())
}

/// Whether the board the core is on has a radio (RADIO.PRESENCE); UNKNOWN
/// for none.
#[no_mangle]
pub extern "C" fn dspi_radio_presence(core: *mut FfiCore) -> i32 {
    match readable_device(core) {
        Some(d) if d.implements(&crate::registry::vc::RADIO::PRESENCE) == Some(false) => DSPI_RADIO_ABSENT,
        Some(d) => match radio::radio_presence(&d) {
            Ok(true) => DSPI_RADIO_PRESENT,
            Ok(false) => DSPI_RADIO_ABSENT,
            Err(_) => DSPI_RADIO_UNKNOWN,
        },
        None => DSPI_RADIO_UNKNOWN,
    }
}

fn with_radio<R>(core: *mut FfiCore, f: impl FnOnce(&Radio) -> R) -> Option<R> {
    let (c, _, _) = find(core)?;
    let (ble, _) = parts(core)?;
    let dev = readable_device(core)?;
    let r = Radio { dev: &dev, tokens: &**c.tokens(), records: c.records(), ble: &ble, timing: Timing::default() };
    Some(f(&r))
}

/// The Wireless page's state: `{ok: true, snapshot: {...}}` or
/// `{ok: false, error: {...}}`. A few GETs; call off the GUI thread if it
/// must never wait.
#[no_mangle]
pub extern "C" fn dspi_radio_snapshot_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let v = with_radio(core, |r| match r.snapshot() {
        Ok(s) => {
            let news = r.note_ble(&s);
            (json!({"ok": true, "snapshot": s.to_json()}), news)
        }
        Err(e) => (json!({"ok": false, "error": e.to_json(Area::Network, None)}), false),
    });
    if v.as_ref().is_some_and(|v| v.1) {
        records_changed(core);
    }
    let v = v.map(|v| v.0);
    write_json(v, out_buf, buf_len)
}

/// Read the radio's inputs from the device (GETs only; call off the GUI
/// thread). `dspi_radio_inputs_json` then has them.
#[no_mangle]
pub extern "C" fn dspi_radio_inputs_refresh(core: *mut FfiCore) -> bool {
    let Some((_, inputs)) = parts(core) else { return false };
    with_radio(core, |r| inputs.refresh(r)).is_some()
}

/// The Inputs page's radio settings as last read, with this app's writes
/// over them; no device access. `source` is the selected input. `{ok,
/// needs_update, config: {sink, discoverable, connectable, auto_switch,
/// raw}, auto_switch_supported, scan_modes_supported, queued, live, wifi:
/// {shown, saving, rows, auto_switch, auto_switch_note}}`; empty before the
/// first read.
#[no_mangle]
pub extern "C" fn dspi_radio_inputs_json(core: *mut FfiCore, source: u8, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(parts(core).map(|(_, i)| i.json(Some(source))), out_buf, buf_len)
}

/// Queue writes with `plan`, on a thread of their own when none runs yet.
fn write_inputs(core: *mut FfiCore, plan: impl FnOnce(&Inputs, u64) -> bool) -> bool {
    let (Some((c, host, _)), Some((ble, inputs)), Some(dev)) = (find(core), parts(core), usb_device(core)) else { return false };
    if !plan(&inputs, dev.generation()) {
        return true;
    }
    let i = Arc::clone(&inputs);
    let spawned = std::thread::Builder::new().name("wifi inputs".into()).spawn(move || {
        let r = Radio { dev: &dev, tokens: &**c.tokens(), records: c.records(), ble: &ble, timing: Timing::default() };
        i.run(&r, &|| host.emit(DSPI_WIFI_EVENT_RADIO));
    });
    if spawned.is_err() {
        inputs.abandon();
    }
    spawned.is_ok()
}

/// Turn a Wi-Fi input (a row of RADIO.WL_SOURCES) on or off. It shows in
/// `dspi_radio_inputs_json` at once; `DSPI_WIFI_EVENT_RADIO` follows it to
/// flash, and a refusal is worded under its row. USB only.
#[no_mangle]
pub extern "C" fn dspi_radio_set_wifi_input(core: *mut FfiCore, source: u8, row: u8, on: bool) -> bool {
    write_inputs(core, |i, g| i.enable(g, Some(source), row, on))
}

/// The one auto switch of every Wi-Fi input.
#[no_mangle]
pub extern "C" fn dspi_radio_set_wifi_auto_switch(core: *mut FfiCore, on: bool) -> bool {
    write_inputs(core, |i, g| i.set_auto_switch(g, on))
}

/// The stream name VBAN's auto switch takes (printable ASCII, 16 at most;
/// empty for none).
#[no_mangle]
pub extern "C" fn dspi_radio_set_vban_name(core: *mut FfiCore, name: *const c_char) -> bool {
    let name = c_str(name).unwrap_or("").to_string();
    write_inputs(core, |i, g| i.set_name(g, &name))
}

/// The running or last Wireless operation: `{op, running, ssid, stage, result:
/// {ok, snapshot | error | bluetooth}, networks: [...]}`.
#[no_mangle]
pub extern "C" fn dspi_radio_op_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let v = find(core).map(|(_, _, op)| {
        let o = op.lock().unwrap();
        json!({
            "op": o.name,
            "running": o.running,
            "ssid": o.ssid,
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
    let Some((ble, _)) = parts(core) else { return false };
    {
        let mut o = op.lock().unwrap();
        if o.running {
            return false;
        }
        *o = Op { name: name.into(), running: true, ssid: ssid.clone(), ..Op::default() };
    }
    host.emit(DSPI_WIFI_EVENT_RADIO);
    let name = name.to_string();
    let key = core as usize;
    let op_cell = Arc::clone(&op);
    let spawned = std::thread::Builder::new()
        .name(format!("wifi radio {name}"))
        .spawn(move || {
            // A person started this: a locked keyring may show its unlock
            // prompt (this thread can wait for them).
            super::secret::allow_prompts(true);
            let r = Radio { dev: &dev, tokens: &**c.tokens(), records: c.records(), ble: &ble, timing: Timing::default() };
            let (op2, host2) = (Arc::clone(&op), Arc::clone(&host));
            let progress = move |s: JoinStage| {
                op2.lock().unwrap().stage = Some(s);
                host2.emit(DSPI_WIFI_EVENT_RADIO);
            };
            let out = work(&r, &progress);
            let result = match out {
                Ok(mut v) => {
                    if v.get("ok").is_none() {
                        v["ok"] = json!(true);
                    }
                    v
                }
                Err(e) => json!({"ok": false, "error": e.to_json(area, ssid.as_deref())}),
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
            records_changed(key as *mut FfiCore);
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
/// progress stages through `dspi_radio_op_json`.
#[no_mangle]
pub extern "C" fn dspi_radio_join(core: *mut FfiCore, ssid: *const c_char, passphrase: *const c_char, security: u8) -> bool {
    let (Some(ssid), Some(security)) = (c_str(ssid).map(str::to_string), Security::from_u8(security)) else { return false };
    // Wiped when the work is dropped: after the join, or at once when
    // start_op refuses (no USB board, an operation already running).
    let pass = Passphrase(c_str(passphrase).unwrap_or("").to_string());
    let s2 = ssid.clone();
    start_op(
        core,
        "join",
        Area::Network,
        Some(ssid.clone()),
        Box::new(move |r, progress| snap(r.join(&s2, &pass.0, security, progress))),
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

/// Switch Bluetooth control on: a token is made only when open mode is off
/// and this computer has none (`allow_replace` as for provisioning).
#[no_mangle]
pub extern "C" fn dspi_radio_enable_ble(core: *mut FfiCore, allow_replace: bool) -> bool {
    start_op(core, "enable_ble", Area::Control, None, Box::new(move |r, _| snap(r.enable_ble(allow_replace))))
}

/// A new access token with the control switches as they are.
#[no_mangle]
pub extern "C" fn dspi_radio_new_token(core: *mut FfiCore) -> bool {
    start_op(core, "new_token", Area::Control, None, Box::new(|r, _| snap(r.new_token())))
}

#[no_mangle]
pub extern "C" fn dspi_radio_disable_ble(core: *mut FfiCore) -> bool {
    start_op(core, "disable_ble", Area::Control, None, Box::new(|r, _| snap(r.disable_ble())))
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
            Box::new(|r, _| r.forget_pairings().map(|_| json!({}))),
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
/// connectable, 0x08 auto switch; other bits as read). A refusal the device
/// documents carries `bluetooth_message`.
#[no_mangle]
pub extern "C" fn dspi_radio_set_bt_config(core: *mut FfiCore, bits: u8) -> bool {
    start_op(
        core,
        "set_bt_config",
        Area::Network,
        None,
        Box::new(move |r, _| match r.set_bt_config(bluetooth::Config::from_raw(bits)) {
            Ok(()) => Ok(json!({})),
            Err(e) => {
                let text = e.status.and_then(|s| refusal_message(s, WIRELESS_SOURCE_BLUETOOTH, bits & WIRELESS_ENABLED == 0));
                Ok(json!({"ok": false, "error": e.to_json(Area::Network, None), "bluetooth_message": text}))
            }
        }),
    )
}

// ── Hooks ──

/// After every hotplug change and USB select (from `dspi_link_usb_changed`):
/// back to USB when the board the core is on wirelessly is plugged in, and
/// letting go of the wireless link when the core left it on its own.
pub(crate) fn usb_changed(core: *mut FfiCore) {
    let Some((c, host, _)) = find(core) else { return };
    let ours = host.slot.lock().unwrap().clone();
    let (devices, open, left_wifi) = with_core(core, |cr| {
        let dm = &cr.device_manager;
        let mut devices: Vec<String> = dm.known_devices().iter().map(|d| d.serial_str().to_owned()).collect();
        devices.sort();
        let open = dm.usb_transport().and_then(|t| dm.usb_serial().filter(|_| t.is_connected()).map(str::to_owned));
        let left = ours.as_ref().is_some_and(|w| !dm.transport().is_some_and(|a| same(&a, w)));
        (devices, open, left)
    });
    if left_wifi {
        *host.slot.lock().unwrap() = None;
        c.release();
    }
    let on_usb = open.is_some();
    c.usb_changed(devices, open);
    if on_usb {
        learn_over_usb(core);
    }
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
        assert!(init_with(core, records, Arc::new(BleRecords::in_dir(&dir)), tokens, ControllerTuning::default(), Some(on_event), std::ptr::null_mut()));
        let d = CString::new(dir.to_str().unwrap()).unwrap();
        assert!(!dspi_wifi_init(core, d.as_ptr(), None, std::ptr::null_mut()), "once per core");
        assert_eq!(json_of(|b, n| dspi_wifi_status_json(core, b, n))["link"], "usb");
        assert_eq!(dspi_radio_presence(core), DSPI_RADIO_UNKNOWN, "no USB board");
        assert!(!dspi_radio_scan(core, std::ptr::null()), "radio operations need USB");

        // Known hosts only: unicast to 127.0.0.1, nothing on the network.
        EVENTS.store(0, Ordering::SeqCst);
        dspi_wifi_set_discovery(core, DSPI_WIFI_DISCOVER_KNOWN);
        wait("route", || json_of(|b, n| dspi_wifi_devices_json(core, b, n)).as_array().is_some_and(|a| !a.is_empty()));
        let routes = json_of(|b, n| dspi_wifi_devices_json(core, b, n));
        assert_eq!(routes[0]["serial"], SN);
        assert_eq!(routes[0]["label"], "via Wi-Fi");
        dspi_wifi_set_discovery(core, 0);

        // The Console was idle, so the device it adopted is connected by
        // itself; picking it is then a person's choice.
        // The connect thread fills the core's slot, then announces it: the
        // event can come a moment after the core reports a device.
        wait("selected", || crate::dspi_is_connected(core));
        wait("selection event", || EVENTS.load(Ordering::SeqCst) & DSPI_WIFI_EVENT_SELECTION != 0);
        assert_eq!(json_of(|b, n| dspi_wifi_status_json(core, b, n))["auto"], true);
        let s = CString::new(SN).unwrap();
        assert!(dspi_wifi_select(core, s.as_ptr()));
        let st = json_of(|b, n| dspi_wifi_status_json(core, b, n));
        assert_eq!((&st["link"], &st["auto"], &st["bluetooth"]), (&json!("wifi"), &json!(false), &json!("unknown")));
        assert_eq!(st["firmware_install_available"], false);
        assert_eq!(st["wired_only_help"], "Available over USB only.");
        // Commands go through the core's device over UDP.
        let serial = with_core(core, |c| {
            c.device_manager.device().unwrap().transport.exec(&crate::transport::CmdRequest::get(&crate::registry::vc::SYS::SERIAL, 0, 16))
        });
        assert!(serial.unwrap().starts_with(SN.as_bytes()));
        assert!(dev.holder().is_some());
        assert!(dspi_wifi_take_control(core, s.as_ptr()));
        // The device moving to another link in place: nobody loads it again,
        // so the analyser has to go on by itself; a fresh one waits for that.
        crate::dspi_rta_start(core);
        let (ctl, host, _) = find(core).unwrap();
        host.attach(ctl.active_transport().unwrap(), SN, true);
        assert!(with_core(core, |c| c.device_manager.rta_running()));
        host.attach(ctl.active_transport().unwrap(), SN, false);
        assert!(!with_core(core, |c| c.device_manager.rta_running()));
        // Back on USB, on a board that takes a while to open: the caller does
        // not wait, the UI stays connected with its state, and is told to read
        // the parameters again once the board is there.
        let (open_now, wait_for) = std::sync::mpsc::channel::<()>();
        let wait_for = Mutex::new(wait_for);
        let t = crate::preset::tests::Board::transport().1;
        with_core(core, |c| {
            c.state.output_gain_db[0] = -4.0;
            c.device_manager.notify_hub().drain();
            c.device_manager.set_opener(Arc::new(move |_| {
                wait_for.lock().unwrap().recv().unwrap();
                Some(t.clone() as Arc<dyn Transport>)
            }));
        });
        let epoch = crate::dspi_state_epoch(core);
        let air = ctl.active_transport().unwrap();
        host.detach(Some(SN));
        assert!(crate::dspi_is_connected(core));
        with_core(core, |c| assert!(c.device_manager.protocol().is_paged() && c.device_manager.device().is_none()));
        open_now.send(()).unwrap();
        wait("the board on USB", || with_core(core, |c| c.device_manager.device().is_some()));
        with_core(core, |c| {
            assert_eq!(c.device_manager.notify_hub().drain().0.len(), 1, "read again");
            assert_eq!(c.state.output_gain_db[0], -4.0);
        });
        assert_eq!(crate::dspi_state_epoch(core), epoch);
        // One that does not open: nothing is left of it.
        with_core(core, |c| c.device_manager.set_opener(Arc::new(|_| None)));
        crate::dspi_disconnect(core);
        host.attach(air, SN, true);
        host.detach(Some(SN));
        wait("given up", || !crate::dspi_is_connected(core));
        assert_ne!(crate::dspi_state_epoch(core), epoch);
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
