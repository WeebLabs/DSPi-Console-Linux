//! C ABI for the client half of DSPi Link: finding hubs, the device list
//! with every route to each board, selecting a route, pairing prompts,
//! notices, analyser sharing and the device lock. Modelled on what the macOS
//! device picker, Networking page and analyser use of `CompositeTransport`,
//! `HubBrowser` and `SpectrumAnalyser`.
//!
//! Call `dspi_link_remote_init` once after `dspi_core_new`, from the UI
//! thread (a command issued on that thread to a remote board never waits
//! more than a second), and `dspi_link_remote_shutdown` before
//! `dspi_core_free`. Lists and state come back as JSON; changes are
//! announced through one callback with a bit mask of
//! `DSPI_LINK_REMOTE_EVENT_*`, called on a core thread (forward it to the UI
//! thread, and re-read only what the bits name).
//!
//! The UI drives either a USB board or one remote board. Selecting a remote
//! route keeps an open USB board open for this Console's hub to share (as
//! macOS does) but takes the UI off it; selecting a USB board (here or with
//! `dspi_select_device`) lets go of the remote one. After a
//! `DSPI_LINK_REMOTE_EVENT_SELECTION`, reload the device state exactly as
//! after `dspi_select_device`.
//!
//! Call `dspi_link_usb_changed` after every hotplug change and USB select,
//! as for sharing: it also keeps this list's local entries current.

use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::client::browser::AddOutcome;
use super::client::composite::Attach;
use super::client::lock::{self, DeviceLockGuard};
use super::client::network::NetworkTransport;
use super::client::service::{self, ClientConfig, ClientService};
use super::service as hub_service;
use crate::transport::{NotificationSink, Transport};
use crate::{c_str, copy_out, with_core, FfiCore};

/// The hubs list or the search state: re-read `dspi_link_hubs_json`.
pub const DSPI_LINK_REMOTE_EVENT_HUBS: u32 = 1;
/// The device list (routes, names, online state, hub status): re-read
/// `dspi_link_devices_json` and `dspi_link_selection_json`.
pub const DSPI_LINK_REMOTE_EVENT_DEVICES: u32 = 2;
/// The core is on another device or route: reload the device state.
pub const DSPI_LINK_REMOTE_EVENT_SELECTION: u32 = 4;
/// A pairing prompt was asked for or answered: re-read
/// `dspi_link_pairing_prompts_json`.
pub const DSPI_LINK_REMOTE_EVENT_PAIRING: u32 = 8;
/// A lock or refusal notice: re-read `dspi_link_notice_json`.
pub const DSPI_LINK_REMOTE_EVENT_NOTICE: u32 = 16;
/// Who drives the analyser: re-read `dspi_link_rta_sharing_json`.
pub const DSPI_LINK_REMOTE_EVENT_RTA_SHARING: u32 = 32;

/// `dspi_link_add_hub_address` results.
pub const DSPI_LINK_ADDRESS_ADDED: i32 = 0;
pub const DSPI_LINK_ADDRESS_DUPLICATE: i32 = 1;
pub const DSPI_LINK_ADDRESS_INVALID: i32 = 2;

const _: () = assert!(
    DSPI_LINK_REMOTE_EVENT_HUBS == service::EVENT_HUBS
        && DSPI_LINK_REMOTE_EVENT_DEVICES == service::EVENT_DEVICES
        && DSPI_LINK_REMOTE_EVENT_SELECTION == service::EVENT_SELECTION
        && DSPI_LINK_REMOTE_EVENT_PAIRING == service::EVENT_PAIRING
        && DSPI_LINK_REMOTE_EVENT_NOTICE == service::EVENT_NOTICE
        && DSPI_LINK_REMOTE_EVENT_RTA_SHARING == service::EVENT_RTA_SHARING
);

struct Entry {
    core: usize,
    service: Arc<ClientService>,
    /// The remote transport the core's slot holds, so it stops feeding the
    /// core's notifications once another device takes the slot.
    attached: Option<Arc<NetworkTransport>>,
    /// The lock `dspi_link_device_lock` took, released on its own transport.
    lock: Option<DeviceLockGuard>,
}

static CLIENTS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

pub(crate) fn client(core: *const FfiCore) -> Option<Arc<ClientService>> {
    CLIENTS.lock().unwrap().iter().find(|e| e.core == core as usize).map(|e| Arc::clone(&e.service))
}

fn with_entry<R>(core: usize, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
    CLIENTS.lock().unwrap().iter_mut().find(|e| e.core == core).map(f)
}

struct UserData(*mut c_void);
// SAFETY: the pointer is the caller's; it is only handed back to its callback.
unsafe impl Send for UserData {}
unsafe impl Sync for UserData {}

impl UserData {
    fn get(&self) -> *mut c_void {
        self.0
    }
}

fn write_json(s: Option<String>, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let Some(s) = s else { return 0 };
    copy_out(&s, out_buf, buf_len);
    (s.len() + 1) as u32
}

/// Another link (Wi-Fi) takes the core's slot: the hub transport there
/// stops feeding the core's notifications.
pub(crate) fn release_attached(core: *const FfiCore) {
    if let Some(t) = with_entry(core as usize, |e| e.attached.take()).flatten() {
        t.set_sink(None);
    }
}

/// Forget the state of the previous device, as `dspi_select_device` does.
pub(crate) fn reset_state(c: &mut crate::DspiCore) {
    c.state = crate::state::DspState::default();
    c.cs = crate::cs::CsState::default();
    c.baseline = None;
    c.state_epoch += 1;
}

/// Put what the composite chose into the core's device slot. Runs on the
/// client queue, never with the core lock held by the caller.
fn attach(core: usize, a: Attach) {
    let ptr = core as *mut FfiCore;
    let previous = with_entry(core, |e| e.attached.take()).flatten();
    match a {
        Attach::Remote { transport, serial } => {
            if let Some(p) = previous.filter(|p| !Arc::ptr_eq(p, &transport)) {
                p.set_sink(None);
            }
            with_core(ptr, |c| {
                transport.set_sink(Some(c.device_manager.notify_hub() as Arc<dyn NotificationSink>));
                c.device_manager.attach_remote(Arc::clone(&transport) as Arc<dyn Transport>, &serial);
                reset_state(c);
            });
            with_entry(core, |e| e.attached = Some(transport));
        }
        Attach::Local { reopen } => {
            if let Some(p) = previous {
                p.set_sink(None);
            }
            with_core(ptr, |c| {
                let was_remote = c.device_manager.detach_remote();
                match reopen {
                    Some(serial) if c.device_manager.select_device(&serial).is_ok() => reset_state(c),
                    _ if was_remote => reset_state(c),
                    _ => {}
                }
            });
        }
    }
    // The hub side shares only a USB board.
    super::ffi::dspi_link_usb_changed(ptr);
}

/// The local side as the core sees it, for the device list.
pub(crate) fn local_changed(core: *mut FfiCore) {
    let Some(svc) = client(core) else { return };
    let (devices, open, remote) = with_core(core, |c| {
        let dm = &c.device_manager;
        let mut devices: Vec<String> = dm.known_devices().iter().map(|d| d.serial_str().to_owned()).collect();
        devices.sort();
        // A USB board kept open for sharing while the UI is on a remote one
        // is not the UI's selection.
        let remote = dm.remote_serial().is_some();
        let open = if remote { None } else { dm.usb_serial().map(str::to_owned) };
        (devices, open, remote)
    });
    if !remote {
        // The core let go of the remote board itself (dspi_select_device,
        // dspi_disconnect): its packets no longer go to the core.
        if let Some(t) = with_entry(core as usize, |e| e.attached.take()).flatten() {
            t.set_sink(None);
        }
    }
    svc.local_changed(devices, open, remote);
}

/// Creates the client side for `core`: opens `link-tokens.json` and
/// `link-client.json` in `data_dir` (null: `$XDG_CONFIG_HOME/DSPi/DSPi
/// Console`), restores the typed hub addresses and, if "Find hubs
/// automatically" was on, starts looking. `client_name` (null: the host
/// name) is how hubs list this Console. Call from the UI thread. Returns
/// false if already initialised.
#[no_mangle]
pub extern "C" fn dspi_link_remote_init(
    core: *mut FfiCore,
    data_dir: *const c_char,
    client_name: *const c_char,
    app_version: *const c_char,
) -> bool {
    if core.is_null() || client(core).is_some() {
        return false;
    }
    let dir = c_str(data_dir).filter(|d| !d.is_empty()).map(PathBuf::from).or_else(hub_service::default_data_dir);
    let name = c_str(client_name).filter(|n| !n.trim().is_empty()).map(str::to_owned).unwrap_or_else(service::default_client_name);
    let version = c_str(app_version).unwrap_or(env!("CARGO_PKG_VERSION"));
    let key = core as usize;
    let mut config = ClientConfig::new(dir, &name, version);
    config.ui_thread = Some(std::thread::current().id());
    config.own_hub_id = Arc::new(move || super::ffi::own_hub_id(key));
    let svc = ClientService::new(config);
    svc.set_attach_hook(Some(Arc::new(move |a| attach(key, a))));
    // Who drives the analyser.
    let rta = with_core(core, |c| c.device_manager.rta_hub());
    let weak = Arc::downgrade(&svc);
    rta.set_sharing_listener(Some(Arc::new(move || {
        if let Some(s) = weak.upgrade() {
            s.emit(service::EVENT_RTA_SHARING);
        }
    })));
    CLIENTS.lock().unwrap().push(Entry { core: key, service: svc, attached: None, lock: None });
    local_changed(core);
    true
}

/// Closes every hub connection and frees the client side. A remote board
/// in the core's slot is let go of.
#[no_mangle]
pub extern "C" fn dspi_link_remote_shutdown(core: *mut FfiCore) {
    let entry = {
        let mut all = CLIENTS.lock().unwrap();
        all.iter().position(|e| e.core == core as usize).map(|i| all.remove(i))
    };
    let Some(entry) = entry else { return };
    drop(entry.lock);
    with_core(core, |c| {
        c.device_manager.rta_hub().set_sharing_listener(None);
        if c.device_manager.detach_remote() {
            reset_state(c);
        }
    });
    if let Some(t) = entry.attached {
        t.set_sink(None);
    }
    entry.service.shutdown();
}

/// Sets (or clears, with null) the event callback: `events` is a mask of
/// `DSPI_LINK_REMOTE_EVENT_*`.
#[no_mangle]
pub extern "C" fn dspi_link_remote_set_event_callback(
    core: *mut FfiCore,
    callback: Option<extern "C" fn(events: u32, user_data: *mut c_void)>,
    user_data: *mut c_void,
) {
    let Some(s) = client(core) else { return };
    let sink = callback.map(|cb| {
        let user = UserData(user_data);
        Arc::new(move |bits: u32| cb(bits, user.get())) as service::EventSink
    });
    s.set_event_sink(sink);
}

// ── Hubs ──

/// "Find hubs automatically" (saved; off by default).
#[no_mangle]
pub extern "C" fn dspi_link_set_look_for_hubs(core: *mut FfiCore, on: bool) {
    if let Some(s) = client(core) {
        s.set_look_for_hubs(on);
    }
}

/// Restart the search now (it also restarts on its own every 30 s).
#[no_mangle]
pub extern "C" fn dspi_link_refresh_hubs(core: *mut FfiCore) {
    if let Some(s) = client(core) {
        s.refresh();
    }
}

/// `{look_for_hubs, browsing, backend, error, hubs: [{id, name, kind,
/// auth, device_count, serials, host, port, address, tls, manual, is_self,
/// paired, connected, error}]}`. `is_self` marks a typed address that is
/// this Console's own hub (listed so it can be removed, never used).
#[no_mangle]
pub extern "C" fn dspi_link_hubs_json(core: *const FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(client(core).map(|s| s.hubs_json().to_string()), out_buf, buf_len)
}

/// Add a hub by address: `host`, `host:port`, `[v6]:port`, `v6%zone` (the
/// port defaults to 11915). Saved. Returns `DSPI_LINK_ADDRESS_*`.
#[no_mangle]
pub extern "C" fn dspi_link_add_hub_address(core: *mut FfiCore, address: *const c_char) -> i32 {
    let (Some(s), Some(text)) = (client(core), c_str(address)) else { return DSPI_LINK_ADDRESS_INVALID };
    match s.add_manual(text) {
        AddOutcome::Added => DSPI_LINK_ADDRESS_ADDED,
        AddOutcome::Duplicate => DSPI_LINK_ADDRESS_DUPLICATE,
        AddOutcome::Invalid => DSPI_LINK_ADDRESS_INVALID,
    }
}

/// Remove a typed address (as typed or as listed).
#[no_mangle]
pub extern "C" fn dspi_link_remove_hub_address(core: *mut FfiCore, address: *const c_char) -> bool {
    let (Some(s), Some(text)) = (client(core), c_str(address)) else { return false };
    s.remove_manual(text)
}

/// Whether `text` would be accepted as a hub address.
#[no_mangle]
pub extern "C" fn dspi_link_is_valid_hub_address(text: *const c_char) -> bool {
    c_str(text).is_some_and(|t| super::client::addr::parse_address(t).is_some())
}

/// Forget this Console's pairing with a hub (its token); the next
/// connection asks for a PIN again.
#[no_mangle]
pub extern "C" fn dspi_link_forget_hub(core: *mut FfiCore, hub_id: *const c_char) {
    if let (Some(s), Some(id)) = (client(core), c_str(hub_id)) {
        s.forget_hub(id);
    }
}

// ── Devices ──

/// Every board, local and shared, one entry each with its default route
/// and, when there is more than one, every route in `routes`:
/// `[{serial, name, display_name, remote, route_id, label, kind
/// ("usb"|"hub"|"bridge"), hub_id, hub_name, handle, known, online, reason,
/// selected, selected_route, routes: [{route_id, label, kind, …}]}]`.
#[no_mangle]
pub extern "C" fn dspi_link_devices_json(core: *const FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(client(core).map(|s| s.devices_json().to_string()), out_buf, buf_len)
}

/// What the core's slot holds: `{remote, serial, name, route_id, hub_id,
/// hub_name, handle, connected, auto_selected, error,
/// can_update_firmware, link}`. Firmware is never installed through a
/// hub: `can_update_firmware` is false for a remote board.
#[no_mangle]
pub extern "C" fn dspi_link_selection_json(core: *const FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(client(core).map(|s| s.selection_json().to_string()), out_buf, buf_len)
}

/// False while the core is on a board reached through a hub.
#[no_mangle]
pub extern "C" fn dspi_link_can_update_firmware(core: *const FfiCore) -> bool {
    client(core).is_none_or(|s| s.composite().active_remote().is_none())
}

/// Select `serial` on route `route_id` ("local" or a hub id; null: its
/// default route). A remote route connects (and may ask for a PIN through
/// `DSPI_LINK_REMOTE_EVENT_PAIRING`); the core's slot changes at once and
/// `DSPI_LINK_REMOTE_EVENT_SELECTION` follows. False when the device or
/// route is not listed.
#[no_mangle]
pub extern "C" fn dspi_link_select_route(core: *mut FfiCore, serial: *const c_char, route_id: *const c_char) -> bool {
    let (Some(s), Some(serial)) = (client(core), c_str(serial)) else { return false };
    s.select(serial, c_str(route_id))
}

// ── Pairing ──

/// Pairing prompts waiting for an answer, oldest first: `[{id, hub_id,
/// hub_name, pin_source ("fixed"|"window"), instructions}]`.
#[no_mangle]
pub extern "C" fn dspi_link_pairing_prompts_json(core: *const FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(client(core).map(|s| s.pairing_json().to_string()), out_buf, buf_len)
}

/// Answer prompt `id` with a PIN, or cancel it with null (the core then
/// returns to the device it was on). False when no such prompt waits.
#[no_mangle]
pub extern "C" fn dspi_link_pairing_reply(core: *mut FfiCore, id: u64, pin: *const c_char) -> bool {
    let Some(s) = client(core) else { return false };
    s.answer_pairing(id, c_str(pin))
}

// ── Notices ──

/// `{lock: {text, detail}|null, refusal: {text, detail}|null,
/// last_refusal}`: the status row's notices while they are up.
#[no_mangle]
pub extern "C" fn dspi_link_notice_json(core: *const FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(client(core).map(|s| s.notice_json().to_string()), out_buf, buf_len)
}

// ── Device lock ──

/// Take the device lock around a long operation (config import, preset
/// save or copy, output config and flash saves, IR learn), waiting up to
/// `timeout_ms` (hubs cap it at 60 s). Always true on USB or a hub without
/// locks. False when refused: show `dspi_link_lock_refusal` and touch
/// nothing. Release with `dspi_link_device_unlock`.
#[no_mangle]
pub extern "C" fn dspi_link_device_lock(core: *mut FfiCore, reason: *const c_char, timeout_ms: u32) -> bool {
    let Some(transport) = with_core(core, |c| c.device_manager.transport()) else {
        super::client::notices::shared().note(super::client::notices::lock_text::NOT_CONNECTED);
        return false;
    };
    let reason = c_str(reason).unwrap_or("Applying changes");
    let Some(guard) = lock::acquire(&transport, reason, Duration::from_millis(timeout_ms as u64)) else { return false };
    // Without the client side the board is a USB one, whose lock is a no-op.
    let _ = with_entry(core as usize, |e| e.lock = Some(guard));
    true
}

/// Release the lock `dspi_link_device_lock` took (on the transport it was
/// taken on).
#[no_mangle]
pub extern "C" fn dspi_link_device_unlock(core: *mut FfiCore) {
    let guard = with_entry(core as usize, |e| e.lock.take()).flatten();
    drop(guard);
}

/// Why the last lock attempt was refused.
#[no_mangle]
pub extern "C" fn dspi_link_lock_refusal(out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(Some(lock::refusal_message()), out_buf, buf_len)
}

// ── Analyser sharing ──

/// `{following, origin, tap, mask}`: while `following`, another console
/// drives the analyser and the views draw its tap and channels.
#[no_mangle]
pub extern "C" fn dspi_link_rta_sharing_json(core: *const FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let st = crate::with_core_const(core, |c| c.device_manager.rta_hub().sharing_state());
    let v = serde_json::json!({ "following": st.following, "origin": st.origin, "tap": st.tap, "mask": st.mask });
    write_json(Some(v.to_string()), out_buf, buf_len)
}

/// Take the analyser back from the console being followed: our own
/// configuration is pushed on the next tick.
#[no_mangle]
pub extern "C" fn dspi_link_rta_take_control(core: *mut FfiCore) {
    let rta = with_core(core, |c| c.device_manager.rta_hub());
    rta.take_control();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::client::tests::{hub_rig, wait_until};
    use crate::link::fixture_device::FIXTURE_SERIAL;
    use crate::link::messages::AuthMode;
    use std::ffi::CString;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn json(f: impl Fn(*mut c_char, u32) -> u32) -> serde_json::Value {
        let mut buf = vec![0u8; 16384];
        let n = f(buf.as_mut_ptr() as *mut c_char, buf.len() as u32);
        assert!(n > 0 && (n as usize) <= buf.len());
        serde_json::from_slice(&buf[..n as usize - 1]).unwrap()
    }

    static EVENTS: AtomicU32 = AtomicU32::new(0);
    extern "C" fn on_event(bits: u32, _user: *mut c_void) {
        EVENTS.fetch_or(bits, Ordering::SeqCst);
    }

    /// The whole path through the C ABI: a typed hub address, its info, the
    /// lone open device picked on its own, the core's slot on the remote
    /// board, commands through the core's device, and back.
    #[test]
    fn a_typed_open_hub_becomes_the_cores_device() {
        let rig = hub_rig(AuthMode::None);
        let dir = std::env::temp_dir().join(format!("dspi-client-ffi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let core = crate::dspi_core_new();
        let d = CString::new(dir.to_str().unwrap()).unwrap();
        let name = CString::new("Tester").unwrap();
        assert!(dspi_link_remote_init(core, d.as_ptr(), name.as_ptr(), std::ptr::null()));
        assert!(!dspi_link_remote_init(core, d.as_ptr(), name.as_ptr(), std::ptr::null()), "once per core");
        dspi_link_remote_set_event_callback(core, Some(on_event), std::ptr::null_mut());
        let hubs = json(|b, n| dspi_link_hubs_json(core, b, n));
        assert_eq!(hubs["look_for_hubs"], false, "off by default");
        assert!(dspi_link_can_update_firmware(core));

        let addr = CString::new(format!("127.0.0.1:{}", rig.port)).unwrap();
        assert_eq!(dspi_link_add_hub_address(core, addr.as_ptr()), DSPI_LINK_ADDRESS_ADDED);
        assert_eq!(dspi_link_add_hub_address(core, addr.as_ptr()), DSPI_LINK_ADDRESS_DUPLICATE);
        let id = rig.id();
        assert!(wait_until(Duration::from_secs(10), || {
            json(|b, n| dspi_link_hubs_json(core, b, n))["hubs"][0]["id"] == serde_json::json!(id)
        }));
        // No local board: the lone device on an open hub is picked.
        assert!(wait_until(Duration::from_secs(10), || crate::dspi_is_connected(core)));
        let sel = json(|b, n| dspi_link_selection_json(core, b, n));
        assert_eq!(sel["remote"], true);
        assert_eq!(sel["serial"], FIXTURE_SERIAL);
        assert_eq!(sel["can_update_firmware"], false);
        assert!(!dspi_link_can_update_firmware(core));
        // The client queue fills the core's slot, then announces it: the
        // event can come a moment after the core reports a device.
        assert!(wait_until(Duration::from_secs(10), || EVENTS.load(Ordering::SeqCst) & DSPI_LINK_REMOTE_EVENT_SELECTION != 0));
        let devices = json(|b, n| dspi_link_devices_json(core, b, n));
        assert_eq!(devices[0]["selected"], true);
        assert_eq!(devices[0]["route_id"], serde_json::json!(id));
        // The command layer reaches the board through the core's device.
        let serial = crate::with_core(core, |c| c.device_manager.device().unwrap().transport.exec(&crate::transport::CmdRequest::get(
            &crate::registry::vc::SYS::SERIAL,
            0,
            16,
        )));
        assert!(serial.unwrap().starts_with(FIXTURE_SERIAL.as_bytes()));
        // The lock round trip.
        let reason = CString::new("test").unwrap();
        assert!(dspi_link_device_lock(core, reason.as_ptr(), 5000));
        dspi_link_device_unlock(core);
        let rta = json(|b, n| dspi_link_rta_sharing_json(core, b, n));
        assert_eq!(rta["following"], false);
        dspi_link_rta_take_control(core);

        // The typed address is saved for the next launch.
        let prefs: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("link-client.json")).unwrap()).unwrap();
        assert_eq!(prefs["manual_hubs"][0], serde_json::json!(format!("127.0.0.1:{}", rig.port)));

        dspi_link_remote_shutdown(core);
        assert!(!crate::dspi_is_connected(core), "the remote board is let go of");
        crate::dspi_core_free(core);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
