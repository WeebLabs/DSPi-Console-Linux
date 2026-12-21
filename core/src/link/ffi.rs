//! C ABI for sharing (the hub half of DSPi Link), modelled on what the macOS
//! `NetworkingSettingsView` uses of `LinkService`.
//!
//! Call `dspi_link_init` once after `dspi_core_new` (it resumes sharing if
//! it was on at the last quit) and `dspi_link_shutdown` before
//! `dspi_core_free`. Lists and state come back as JSON; changes are
//! announced through one callback with a bit mask of `DSPI_LINK_EVENT_*`,
//! called on a core thread (forward it to the UI thread, and re-read only
//! what the bits name).

use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::messages::AuthMode;
use super::policy::Role;
use super::service::{self, LinkService, ServiceConfig};
use crate::{c_str, copy_out, with_core, FfiCore};

/// Sharing state, hub name or access mode, sessions, pairing window,
/// advertising: re-read `dspi_link_status_json`.
pub const DSPI_LINK_EVENT_STATUS: u32 = 1;
/// Paired clients or who is online: re-read `dspi_link_clients_json`.
pub const DSPI_LINK_EVENT_CLIENTS: u32 = 2;

/// `dspi_link_set_sharing` results.
pub const DSPI_LINK_OK: i32 = 0;
pub const DSPI_LINK_PORT_IN_USE: i32 = 1;
pub const DSPI_LINK_START_FAILED: i32 = 2;
pub const DSPI_LINK_NOT_INITIALISED: i32 = -1;

const _: () = assert!(DSPI_LINK_EVENT_STATUS == service::EVENT_STATUS && DSPI_LINK_EVENT_CLIENTS == service::EVENT_CLIENTS);

/// One service per core.
static SERVICES: Mutex<Vec<(usize, Arc<LinkService>)>> = Mutex::new(Vec::new());

fn service(core: *const FfiCore) -> Option<Arc<LinkService>> {
    SERVICES.lock().unwrap().iter().find(|(k, _)| *k == core as usize).map(|(_, s)| Arc::clone(s))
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

/// Writes `s` into the caller's buffer and returns the bytes it needs
/// including the NUL (call again with a bigger buffer when larger than
/// `buf_len`); 0 when sharing is not initialised.
fn write_json(s: Option<String>, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let Some(s) = s else { return 0 };
    copy_out(&s, out_buf, buf_len);
    (s.len() + 1) as u32
}

/// Creates the sharing service for `core`: opens `link-auth.json`,
/// `link-device-names.json` and `link-sharing.json` in `data_dir` (null:
/// `$XDG_CONFIG_HOME/DSPi/DSPi Console`) and starts sharing if it was on.
/// `app_version` is the version the hub reports. Returns false if already
/// initialised.
#[no_mangle]
pub extern "C" fn dspi_link_init(core: *mut FfiCore, data_dir: *const c_char, app_version: *const c_char) -> bool {
    if core.is_null() || service(core).is_some() {
        return false;
    }
    let dir = c_str(data_dir).filter(|d| !d.is_empty()).map(PathBuf::from).or_else(service::default_data_dir);
    let version = c_str(app_version).unwrap_or(env!("CARGO_PKG_VERSION"));
    let svc = LinkService::new(ServiceConfig::new(dir, version));
    SERVICES.lock().unwrap().push((core as usize, Arc::clone(&svc)));
    // Bind whatever board is open now.
    dspi_link_usb_changed(core);
    true
}

/// Stops sharing for this run (connections close with 4003; the preference
/// is kept, so sharing resumes at the next launch) and frees the service.
#[no_mangle]
pub extern "C" fn dspi_link_shutdown(core: *mut FfiCore) {
    let svc = {
        let mut all = SERVICES.lock().unwrap();
        all.iter().position(|(k, _)| *k == core as usize).map(|i| all.remove(i).1)
    };
    if let Some(s) = svc {
        s.set_event_sink(None);
        s.shutdown();
    }
}

/// Sets (or clears, with null) the event callback: `events` is a mask of
/// `DSPI_LINK_EVENT_*`.
#[no_mangle]
pub extern "C" fn dspi_link_set_event_callback(
    core: *mut FfiCore,
    callback: Option<extern "C" fn(events: u32, user_data: *mut c_void)>,
    user_data: *mut c_void,
) {
    let Some(s) = service(core) else { return };
    let sink = callback.map(|cb| {
        let user = UserData(user_data);
        Arc::new(move |bits: u32| cb(bits, user.get())) as service::EventSink
    });
    s.set_event_sink(sink);
}

/// Turns sharing on or off. `port` 0 keeps the saved port (default 11915);
/// another port is saved and, while sharing, restarts on it. Returns
/// `DSPI_LINK_OK`, `DSPI_LINK_PORT_IN_USE` or `DSPI_LINK_START_FAILED` (the
/// message is in the status `last_error`).
#[no_mangle]
pub extern "C" fn dspi_link_set_sharing(core: *mut FfiCore, on: bool, port: u16) -> i32 {
    let Some(s) = service(core) else { return DSPI_LINK_NOT_INITIALISED };
    match s.set_sharing(on, (port != 0).then_some(port)) {
        Ok(()) => DSPI_LINK_OK,
        Err(e) if e.in_use => DSPI_LINK_PORT_IN_USE,
        Err(_) => DSPI_LINK_START_FAILED,
    }
}

/// The Networking page's state:
/// `{enabled, running, port, bound_port, address ("192.168.1.20:11915" or
/// null), sessions, connections, last_error, hub_id, hub_name, auth_mode
/// ("none"|"pin"), pin (or null), pin_expires_ms, keep_awake,
/// keep_awake_held, web, devices: [{serial, name}], fake_device,
/// advertising: {backend, name, host, error} or null}`.
#[no_mangle]
pub extern "C" fn dspi_link_status_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(service(core).map(|s| s.status().to_string()), out_buf, buf_len)
}

/// Paired clients: `[{cid, name, role, created, last_seen, online}]`
/// (times ISO 8601; `last_seen` absent if never connected).
#[no_mangle]
pub extern "C" fn dspi_link_clients_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(service(core).map(|s| s.clients().to_string()), out_buf, buf_len)
}

/// Hub counters: `{sessions, uptime_s, devices: [{handle, cmds, errors,
/// avg_rtt_ms, notify_dropped}], frames_shed}`.
#[no_mangle]
pub extern "C" fn dspi_link_stats_json(core: *mut FfiCore, out_buf: *mut c_char, buf_len: u32) -> u32 {
    write_json(service(core).map(|s| s.stats().to_string()), out_buf, buf_len)
}

/// Renames the hub (trimmed, at most 63 bytes; empty restores the default).
/// While sharing, the service is re-advertised under the new name.
#[no_mangle]
pub extern "C" fn dspi_link_set_hub_name(core: *mut FfiCore, name: *const c_char) -> bool {
    let (Some(s), Some(name)) = (service(core), c_str(name)) else { return false };
    s.set_hub_name(name);
    true
}

/// 0 = open access, 1 = require pairing. Revokes every paired client.
#[no_mangle]
pub extern "C" fn dspi_link_set_auth_mode(core: *mut FfiCore, mode: u8) -> bool {
    let Some(s) = service(core) else { return false };
    let mode = match mode {
        0 => AuthMode::None,
        1 => AuthMode::Pin,
        _ => return false,
    };
    s.set_auth_mode(mode);
    true
}

/// Opens the two-minute pairing window and writes its six-digit PIN.
/// False in open access.
#[no_mangle]
pub extern "C" fn dspi_link_pairing_begin(core: *mut FfiCore, pin_buf: *mut c_char, buf_len: u32) -> bool {
    let Some(pin) = service(core).and_then(|s| s.begin_pairing()) else { return false };
    copy_out(&pin, pin_buf, buf_len)
}

#[no_mangle]
pub extern "C" fn dspi_link_pairing_cancel(core: *mut FfiCore) {
    if let Some(s) = service(core) {
        s.cancel_pairing();
    }
}

/// 0 = viewer, 1 = control, 2 = admin. A connected client's session takes
/// the new role at once.
#[no_mangle]
pub extern "C" fn dspi_link_client_set_role(core: *mut FfiCore, cid: i64, role: u8) -> bool {
    let Some(s) = service(core) else { return false };
    let role = match role {
        0 => Role::Viewer,
        1 => Role::Control,
        2 => Role::Admin,
        _ => return false,
    };
    s.set_role(cid, role)
}

/// Forgets the client; a connected one is closed with 4002.
#[no_mangle]
pub extern "C" fn dspi_link_client_revoke(core: *mut FfiCore, cid: i64) -> bool {
    service(core).is_some_and(|s| s.revoke(cid))
}

#[no_mangle]
pub extern "C" fn dspi_link_client_rename(core: *mut FfiCore, cid: i64, name: *const c_char) -> bool {
    let (Some(s), Some(name)) = (service(core), c_str(name)) else { return false };
    s.rename_client(cid, name)
}

/// Keep the computer from idle-sleeping while sharing (a logind inhibitor).
#[no_mangle]
pub extern "C" fn dspi_link_set_keep_awake(core: *mut FfiCore, on: bool) {
    if let Some(s) = service(core) {
        s.set_keep_awake(on);
    }
}

/// The open board changed (connected, disconnected, another selected): the
/// hub re-reads it. Call after `dspi_connect` / `dspi_disconnect` and on
/// unplug.
#[no_mangle]
pub extern "C" fn dspi_link_usb_changed(core: *mut FfiCore) {
    if core.is_null() {
        return;
    }
    // Wi-Fi first: a failover must own the slot before the device list
    // could pick a hub for it.
    crate::wifi::ffi::usb_changed(core);
    // The client side's device list follows the local boards too.
    super::client_ffi::local_changed(core);
    let Some(s) = service(core) else { return };
    // The USB board, or the Wi-Fi device this Console holds; never a board
    // reached through another hub. A USB board stays shared while the UI
    // drives a remote one (macOS).
    let (transport, serial) = with_core(core, |c| {
        let dm = &c.device_manager;
        (dm.usb_transport(), dm.usb_serial().map(str::to_owned))
    });
    let wifi = crate::wifi::ffi::share_state(core);
    s.board_changed(transport, serial.as_deref(), wifi);
}

/// The Wi-Fi side changed (a link came up, went offline, was taken, a
/// failover started or ended): the hub follows. Never takes the core lock,
/// so it is safe from any Wi-Fi thread.
pub(crate) fn wifi_share_changed(core: *mut FfiCore) {
    if let Some(s) = service(core) {
        s.wifi_changed(crate::wifi::ffi::share_state(core));
    }
}

/// This Console's hub id while its sharing service exists, so the client
/// side leaves its own hub out of the list.
pub(crate) fn own_hub_id(core: usize) -> Option<String> {
    let svc = SERVICES.lock().unwrap().iter().find(|(k, _)| *k == core).map(|(_, s)| Arc::clone(s))?;
    Some(svc.hub().auth.hub_id())
}

/// A notification packet read from the board's interrupt endpoint, for the
/// hub to relay to its clients.
#[no_mangle]
pub extern "C" fn dspi_link_usb_notification(core: *mut FfiCore, data: *const u8, len: u32) {
    if data.is_null() || len == 0 {
        return;
    }
    let Some(s) = service(core) else { return };
    // The core's USB transport hands its packets to the hub itself, with
    // their origin; this is for a board read some other way.
    let packet = unsafe { std::slice::from_raw_parts(data, len as usize) };
    s.usb_notification(packet);
}
