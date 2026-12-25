//! DSPi Console — Shared Rust Core Library
//!
//! USB communication, state model and DSP math for DSPi firmware 1.1.7
//! (wire format V42). Exposes a C ABI for the Qt front end.
//!
//! Channel arguments are firmware wire channel indices
//! (`[ inputs ][ outputs ]`, see `types.rs`); output arguments are output
//! indices 0..num_output_channels-1.

#![allow(private_interfaces)] // FfiCore is intentionally opaque via raw pointers

pub mod attribution;
// The C ABI is `backup_ffi`; keep the internals out of the header.
/// cbindgen:ignore
pub mod backup;
pub mod backup_ffi;
/// cbindgen:ignore
pub mod ble;
pub mod bandwriter;
pub mod pinio;
pub mod pinmap;
pub mod upmix;
#[cfg(test)]
mod hwtest;
pub mod commands;
mod connect;
pub mod device;
mod device_ffi;
mod settings_ffi;
pub mod dsp_math;
pub mod notify;
pub mod preset;
pub mod protocol;
pub mod registry;
pub mod rta;
pub mod siggen;
pub mod stats;
pub mod monitor;
pub mod presetfile;
pub mod filterfile;
pub mod cs;
pub mod link;
pub mod links;
pub mod history;
pub mod jobs;
pub mod outputblock;
pub mod presetdiff;
pub mod saving;
pub mod state;
pub mod tone_response;
mod tone_tables;
pub mod transport;
pub mod types;
pub mod usb;
pub mod wifi;
pub mod wireless_stats;

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};

use crate::device::DeviceManager;
use crate::dsp_math::MAGNITUDE_POINTS;
use crate::state::DspState;
use crate::types::*;

// ═══════════════════════════════════════════════════════════════════
// Core Instance
// ═══════════════════════════════════════════════════════════════════

/// Main library instance. Holds device manager and DSP state.
pub struct DspiCore {
    pub(crate) device_manager: DeviceManager,
    pub(crate) state: DspState,
    pub(crate) cs: cs::CsState,
    /// The state when it last matched the active preset (unsaved changes)
    pub(crate) baseline: Option<Box<DspState>>,
    /// The board's pin map, per connection
    pub(crate) pin_map: pinmap::PinMapStore,
    /// Moves on whenever `state` is reset for another device or route, so
    /// the GUI can tell a new connection (read everything) from the same one
    /// continuing on another link (a move between Wi-Fi and Bluetooth keeps the state).
    pub(crate) state_epoch: u64,
    /// The device lock held for an IR learn, from arm to its result
    /// (macOS dbbab79): another console cannot rewrite the IR setup mid-learn
    pub(crate) ir_learn_lock: Option<link::client::lock::DeviceLockGuard>,
    /// Our own preset load already re-read the state: the BULK_INVALIDATED
    /// (source PRESET) it causes needs no second read (macOS
    /// `suppressDeviceResync`). Set by `load_preset`, taken by the first
    /// such notification, ignored once stale.
    pub(crate) own_load_refreshed: Option<std::time::Instant>,
    /// What the device is doing with its settings.
    pub(crate) saving: saving::SavingState,
    /// A preset load replaced the sound: the next full read is the baseline
    /// whatever SAVE_STATE said before it.
    pub(crate) baseline_stale: bool,
    /// What automations changed since the sound was last saved.
    pub(crate) automatic_groups: Vec<&'static str>,
    pub(crate) link_hold: links::LinkHold,
    /// Undo for the Settings window.
    pub(crate) history: history::SettingsHistory,
    /// How far this job's operation is (`jobs.rs`), as f32 bits.
    pub(crate) progress: Option<Arc<AtomicU32>>,
    /// The GUI reads the state again with a job when a notification asks for
    /// it (`NOTIFY_RELOAD`), and whether that reading may be the new baseline.
    pub(crate) reload_by_job: bool,
    pub(crate) reload_rebaselines: bool,
    hotplug_callback: Option<(DeviceEventCallback, *mut c_void)>,
    /// Boards being opened on threads of the core's own (`connect.rs`).
    pub(crate) openers: Vec<std::thread::JoinHandle<()>>,
}

// SAFETY: The FFI layer serializes all access through a Mutex.
// The raw pointer in hotplug_callback is managed by the caller.
unsafe impl Send for DspiCore {}

impl DspiCore {
    /// Nothing read from one board may pass for another's: a new device or
    /// route starts from nothing. (Undo steps go by the board's serial, which
    /// the GUI follows: `dspi_history_forget`.)
    pub(crate) fn forget_device(&mut self) {
        self.state = DspState::default();
        self.cs = cs::CsState::default();
        self.baseline = None;
        self.baseline_stale = false;
        self.own_load_refreshed = None;
        self.saving = Default::default();
        self.automatic_groups.clear();
        self.link_hold = Default::default();
        self.pin_map.reset();
        self.state_epoch += 1;
    }

    pub fn new() -> Self {
        Self {
            device_manager: DeviceManager::new(),
            state: DspState::default(),
            cs: cs::CsState::default(),
            baseline: None,
            pin_map: pinmap::PinMapStore::default(),
            state_epoch: 0,
            ir_learn_lock: None,
            own_load_refreshed: None,
            saving: Default::default(),
            baseline_stale: false,
            automatic_groups: Vec::new(),
            link_hold: Default::default(),
            history: Default::default(),
            progress: None,
            reload_by_job: false,
            reload_rebaselines: false,
            hotplug_callback: None,
            openers: Vec::new(),
        }
    }

    pub fn state(&self) -> &DspState {
        &self.state
    }
}

impl Default for DspiCore {
    fn default() -> Self {
        Self::new()
    }
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Thread-Safe Wrapper
// ═══════════════════════════════════════════════════════════════════

/// Thread-safe wrapper around DspiCore for FFI.
struct FfiCore {
    inner: Mutex<DspiCore>,
}

/// Hot-plug event callback type.
/// event: 0 = arrived, 1 = departed.
/// serial: NUL-terminated ASCII device serial.
pub type DeviceEventCallback = extern "C" fn(event: u8, serial: *const c_char, user_data: *mut c_void);

/// The core's lock. A panic on a core thread while it held the lock (a
/// backup step, say) poisons the mutex; the state it left is still the
/// core's best knowledge, so the lock is taken back rather than taking the
/// whole app down with the next call from the UI (a panic in an `extern "C"`
/// function aborts the process).
fn lock_core(m: &Mutex<DspiCore>) -> std::sync::MutexGuard<'_, DspiCore> {
    m.lock().unwrap_or_else(|poisoned| {
        m.clear_poison();
        poisoned.into_inner()
    })
}

fn with_core<F, R>(ptr: *mut FfiCore, f: F) -> R
where
    F: FnOnce(&mut DspiCore) -> R,
{
    assert!(!ptr.is_null(), "DspiCore pointer is null");
    let ffi = unsafe { &*ptr };
    let mut guard = lock_core(&ffi.inner);
    f(&mut guard)
}

/// The open board's command handle, taken under the core's lock and used
/// after it is released: for reads that need nothing else of the core.
fn device_of(core: *mut FfiCore) -> Option<transport::Device> {
    with_core(core, |c| c.dev().ok())
}

/// A read's value to the caller's struct; false without one (or without a struct).
fn write_out<T>(out: *mut T, value: Option<T>) -> bool {
    match (unsafe { out.as_mut() }, value) {
        (Some(out), Some(v)) => {
            *out = v;
            true
        }
        _ => false,
    }
}

fn with_core_const<F, R>(ptr: *const FfiCore, f: F) -> R
where
    F: FnOnce(&DspiCore) -> R,
{
    assert!(!ptr.is_null(), "DspiCore pointer is null");
    let ffi = unsafe { &*ptr };
    let guard = lock_core(&ffi.inner);
    f(&guard)
}

/// Borrow a NUL-terminated UTF-8 C string.
fn c_str<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

/// Copy `s` into a caller buffer as a NUL-terminated string.
fn copy_out(s: &str, out_buf: *mut c_char, buf_len: u32) -> bool {
    if out_buf.is_null() || buf_len == 0 {
        return false;
    }
    let bytes = s.as_bytes();
    // Never half a character
    let n = (0..=bytes.len().min((buf_len - 1) as usize)).rev().find(|&n| s.is_char_boundary(n)).unwrap_or(0);
    let out = unsafe { std::slice::from_raw_parts_mut(out_buf as *mut u8, buf_len as usize) };
    out[..n].copy_from_slice(&bytes[..n]);
    out[n] = 0;
    true
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Lifecycle
// ═══════════════════════════════════════════════════════════════════

/// Create a new DspiCore instance. Free it with `dspi_core_free`.
#[no_mangle]
pub extern "C" fn dspi_core_new() -> *mut FfiCore {
    let _ = env_logger::try_init();
    Box::into_raw(Box::new(FfiCore { inner: Mutex::new(DspiCore::new()) }))
}

/// Destroy a DspiCore instance.
#[no_mangle]
pub extern "C" fn dspi_core_free(core: *mut FfiCore) {
    if !core.is_null() {
        let openers = with_core(core, |c| {
            c.device_manager.cancel_open();
            std::mem::take(&mut c.openers)
        });
        for t in openers {
            let _ = t.join();
        }
        unsafe { drop(Box::from_raw(core)) };
    }
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Device Management
// ═══════════════════════════════════════════════════════════════════

/// Scan for connected DSPi devices. Writes up to `max_devices` entries to
/// `out_devices` and returns the number found.
#[no_mangle]
pub extern "C" fn dspi_scan_devices(core: *mut FfiCore, out_devices: *mut DeviceInfo, max_devices: u32) -> u32 {
    with_core(core, |c| {
        let devices = c.device_manager.scan();
        let count = devices.len().min(max_devices as usize);
        if !out_devices.is_null() && count > 0 {
            let slice = unsafe { std::slice::from_raw_parts_mut(out_devices, count) };
            slice.clone_from_slice(&devices[..count]);
        }
        count as u32
    })
}

/// The highest preamp (dB) the connected chip applies correctly: +18 on
/// RP2040, +24 on RP2350. The lowest is -60.
#[no_mangle]
pub extern "C" fn dspi_preamp_max_db(core: *mut FfiCore) -> f32 {
    with_core(core, |c| c.state.preamp_range().1)
}

/// DSPis seen on the bus by the last scan or hot-plug poll that couldn't be
/// opened for want of permission (the udev rule is missing).
#[no_mangle]
pub extern "C" fn dspi_inaccessible_devices(core: *mut FfiCore) -> u32 {
    with_core(core, |c| c.device_manager.inaccessible())
}

/// What the open board speaks (`dspi_protocol_info`).
pub const DSPI_PROTOCOL_NONE: u8 = 0;
/// Opened, but the probe has not settled yet.
pub const DSPI_PROTOCOL_UNKNOWN: u8 = 1;
/// Firmware 1.1.6 or older: only the firmware update is offered, and the
/// board is never sent anything but the probe and the bootloader request.
pub const DSPI_PROTOCOL_LEGACY: u8 = 2;
/// The paged vendor protocol (firmware 1.1.7 and later).
pub const DSPI_PROTOCOL_PAGED: u8 = 3;
/// A paged protocol major newer than this build understands.
pub const DSPI_PROTOCOL_UNSUPPORTED: u8 = 4;

/// The open board's protocol, from the probe at open.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DspiProtocolInfo {
    /// `DSPI_PROTOCOL_*`.
    pub kind: u8,
    /// Paged protocol version (paged and unsupported boards).
    pub major: u8,
    pub minor: u8,
    /// Firmware version from the probe (legacy boards; the state holds a
    /// paged board's).
    pub fw_major: u8,
    pub fw_minor: u8,
    pub fw_patch: u8,
    pub fw_beta: u8,
    pub platform_id: u8,
}

#[no_mangle]
pub extern "C" fn dspi_protocol_info(core: *mut FfiCore, out: *mut DspiProtocolInfo) {
    use crate::transport::ProtocolState;
    let info = with_core(core, |c| {
        if !c.device_manager.is_connected() {
            return DspiProtocolInfo::default();
        }
        let mut i = DspiProtocolInfo::default();
        match c.device_manager.protocol() {
            ProtocolState::Unknown => i.kind = DSPI_PROTOCOL_UNKNOWN,
            ProtocolState::Legacy(p) => {
                i.kind = DSPI_PROTOCOL_LEGACY;
                (i.fw_major, i.fw_minor, i.fw_patch, i.fw_beta, i.platform_id) =
                    (p.fw_major, p.fw_minor, p.fw_patch, p.fw_beta, p.platform_id);
            }
            ProtocolState::Paged { major, minor } => {
                i.kind = DSPI_PROTOCOL_PAGED;
                (i.major, i.minor) = (major, minor);
            }
            ProtocolState::Unsupported { major } => {
                i.kind = DSPI_PROTOCOL_UNSUPPORTED;
                i.major = major;
            }
        }
        i
    });
    if !out.is_null() {
        unsafe { *out = info };
    }
}

/// Called (from any thread) when the device refused a change. It must only
/// schedule `dspi_next_refusal` on the GUI thread.
pub type RefusalCallback = extern "C" fn(user_data: *mut c_void);

#[no_mangle]
pub extern "C" fn dspi_set_refusal_callback(core: *mut FfiCore, callback: RefusalCallback, user_data: *mut c_void) {
    with_core(core, |c| c.device_manager.refusals().set_waker(Some(callback), user_data));
}

/// Take the oldest refusal: the banner text ("Device refused a change:
/// <reason>") and the detail for the log ("<PAGE.NAME> (wValue n):
/// <reason>"). False when none is waiting. The device's state may now
/// differ from what the UI shows: re-read it (`dspi_refresh_params`).
#[no_mangle]
pub extern "C" fn dspi_next_refusal(core: *mut FfiCore, message: *mut c_char, message_len: u32,
                                    detail: *mut c_char, detail_len: u32) -> bool {
    // The queue has its own lock: no need to wait for the core's
    let queue = with_core(core, |c| c.device_manager.refusals());
    let Some(r) = queue.take() else { return false };
    copy_out(&r.message(), message, message_len);
    copy_out(&r.detail(), detail, detail_len);
    true
}

/// Select and open a device by serial number. Returns true on success.
#[no_mangle]
pub extern "C" fn dspi_select_device(core: *mut FfiCore, serial: *const c_char) -> bool {
    let Some(serial) = c_str(serial) else { return false };
    with_core(core, |c| {
        let ok = c.device_manager.select_device(serial).is_ok();
        if ok {
            c.forget_device();
        }
        ok
    })
}

/// Moves on each time the core forgets its device state (a device or route
/// picked), never when one connection continues on another link (USB to
/// Wi-Fi to Bluetooth or back, back on USB): those keep the state and re-read it through
/// a BULK_INVALIDATED.
#[no_mangle]
pub extern "C" fn dspi_state_epoch(core: *const FfiCore) -> u64 {
    with_core_const(core, |c| c.state_epoch)
}

#[no_mangle]
pub extern "C" fn dspi_disconnect(core: *mut FfiCore) {
    with_core(core, |c| {
        c.device_manager.disconnect();
        c.pin_map.reset();
    });
}

#[no_mangle]
pub extern "C" fn dspi_is_connected(core: *const FfiCore) -> bool {
    with_core_const(core, |c| c.device_manager.is_connected())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Sync / Status
// ═══════════════════════════════════════════════════════════════════

/// Identify the firmware and read all parameters. Returns false only when the
/// device could not be talked to; check `DspState.compat` for compatibility.
#[no_mangle]
pub extern "C" fn dspi_fetch_all(core: *mut FfiCore) -> bool {
    // On a copy, as every operation this long (`jobs.rs`): the UI's getters
    // would wait on each of its round trips
    let Some(mut job) = with_core(core, |c| c.job(jobs::Op::Fetch)) else {
        return with_core(core, |c| c.fetch_all().is_ok());
    };
    job.run();
    with_core(core, |c| c.finish_job(&mut job));
    job.ok()
}

/// Let the calling thread's reads over a hub or Wi-Fi wait a second at most,
/// as the UI thread's do: for a worker that reads on the UI's behalf.
#[no_mangle]
pub extern "C" fn dspi_set_thread_reads_capped(on: bool) {
    transport::set_reads_capped(on);
}

/// Re-read the bulk parameter image only.
#[no_mangle]
pub extern "C" fn dspi_refresh_params(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.refresh_params().is_ok())
}

/// Write the whole cached state to the device in one bulk transfer.
#[no_mangle]
pub extern "C" fn dspi_apply_all_params(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.apply_all_params().is_ok())
}

/// Fetch device status into `out_status`. Returns true on success.
#[no_mangle]
pub extern "C" fn dspi_fetch_status(core: *mut FfiCore, out_status: *mut SystemStatus) -> bool {
    // The read runs without the core's lock: safe from a worker thread, and
    // the UI's getters never wait on the network for it.
    let Some((dev, n)) = with_core(core, |c| c.dev().ok().map(|d| (d, c.state.num_channels as usize))) else { return false };
    match commands::read_status(&dev, n) {
        Ok(status) => {
            if !out_status.is_null() {
                unsafe { *out_status = status };
            }
            true
        }
        Err(_) => false,
    }
}

/// Pointer to the cached state. Valid until the next mutating FFI call.
#[no_mangle]
pub extern "C" fn dspi_get_state(core: *const FfiCore) -> *const DspState {
    with_core_const(core, |c| c.state() as *const DspState)
}

/// Longest channel/output delay the connected platform supports, in ms.
#[no_mangle]
pub extern "C" fn dspi_max_delay_ms(core: *const FfiCore) -> f32 {
    with_core_const(core, |c| c.max_delay_ms())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — EQ
// ═══════════════════════════════════════════════════════════════════

/// Set PEQ band `band` (0..9) of wire channel `ch`.
#[no_mangle]
pub extern "C" fn dspi_set_filter(core: *mut FfiCore, ch: u8, band: u8, params: FilterParams) -> bool {
    with_core(core, |c| c.set_filter(ch, band, params).is_ok())
}

/// Set crossover band `xband` (0..3) of an output's wire channel `ch`.
#[no_mangle]
pub extern "C" fn dspi_set_crossover(core: *mut FfiCore, ch: u8, xband: u8, params: FilterParams) -> bool {
    with_core(core, |c| c.set_crossover(ch, xband, params).is_ok())
}

/// Bypass one band. `band` is a PEQ band (0..9) or crossover band (20..23).
#[no_mangle]
pub extern "C" fn dspi_set_band_bypass(core: *mut FfiCore, ch: u8, band: u8, bypass: bool) -> bool {
    with_core(core, |c| c.set_band_bypass(ch, band, bypass).is_ok())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Preamp / Bypass / Volume
// ═══════════════════════════════════════════════════════════════════

/// Legacy preamp: sets every input to the same value.
#[no_mangle]
pub extern "C" fn dspi_set_preamp(core: *mut FfiCore, db: f32) -> bool {
    with_core(core, |c| c.set_preamp(db).is_ok())
}

/// Preamp of one input (input index).
#[no_mangle]
pub extern "C" fn dspi_set_input_preamp(core: *mut FfiCore, input: u8, db: f32) -> bool {
    with_core(core, |c| c.set_input_preamp(input, db).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_bypass(core: *mut FfiCore, enabled: bool) -> bool {
    with_core(core, |c| c.set_bypass(enabled).is_ok())
}

/// Master volume in dB (−128 = mute, otherwise −127..0).
#[no_mangle]
pub extern "C" fn dspi_set_master_volume(core: *mut FfiCore, db: f32) -> bool {
    with_core(core, |c| c.set_master_volume(db).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_user_volume(core: *mut FfiCore, db: f32) -> bool {
    with_core(core, |c| c.set_user_volume(db).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_user_mute(core: *mut FfiCore, muted: bool) -> bool {
    with_core(core, |c| c.set_user_mute(muted).is_ok())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Delay
// ═══════════════════════════════════════════════════════════════════

/// Delay of wire channel `ch` (an output channel's delay is its output delay).
#[no_mangle]
pub extern "C" fn dspi_set_delay(core: *mut FfiCore, ch: u8, ms: f32) -> bool {
    with_core(core, |c| c.set_delay(ch, ms).is_ok())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Loudness
// ═══════════════════════════════════════════════════════════════════

#[no_mangle]
pub extern "C" fn dspi_set_loudness(core: *mut FfiCore, enabled: bool) -> bool {
    with_core(core, |c| c.set_loudness(enabled).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_loudness_ref(core: *mut FfiCore, spl: f32) -> bool {
    with_core(core, |c| c.set_loudness_ref(spl).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_loudness_intensity(core: *mut FfiCore, pct: f32) -> bool {
    with_core(core, |c| c.set_loudness_intensity(pct).is_ok())
}

/// Bit k: loudness compensates output k.
#[no_mangle]
pub extern "C" fn dspi_set_loudness_mask(core: *mut FfiCore, mask: u16) -> bool {
    with_core(core, |c| c.set_loudness_mask(mask).is_ok())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Crossfeed
// ═══════════════════════════════════════════════════════════════════

#[no_mangle]
pub extern "C" fn dspi_set_crossfeed(core: *mut FfiCore, enabled: bool) -> bool {
    with_core(core, |c| c.set_crossfeed(enabled).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_crossfeed_preset(core: *mut FfiCore, preset: u8) -> bool {
    with_core(core, |c| c.set_crossfeed_preset(preset).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_crossfeed_freq(core: *mut FfiCore, freq: f32) -> bool {
    with_core(core, |c| c.set_crossfeed_freq(freq).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_crossfeed_feed(core: *mut FfiCore, feed: f32) -> bool {
    with_core(core, |c| c.set_crossfeed_feed(feed).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_crossfeed_itd(core: *mut FfiCore, enabled: bool) -> bool {
    with_core(core, |c| c.set_crossfeed_itd(enabled).is_ok())
}

/// Bit p: crossfeed runs on output pair p.
#[no_mangle]
pub extern "C" fn dspi_set_crossfeed_outputs(core: *mut FfiCore, pair_mask: u8) -> bool {
    with_core(core, |c| c.set_crossfeed_outputs(pair_mask).is_ok())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Volume Leveller
// ═══════════════════════════════════════════════════════════════════

#[no_mangle]
pub extern "C" fn dspi_set_leveller_enabled(core: *mut FfiCore, enabled: bool) -> bool {
    with_core(core, |c| c.set_leveller_enabled(enabled).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_leveller_amount(core: *mut FfiCore, pct: f32) -> bool {
    with_core(core, |c| c.set_leveller_amount(pct).is_ok())
}

/// 0 = slow, 1 = medium, 2 = fast.
#[no_mangle]
pub extern "C" fn dspi_set_leveller_speed(core: *mut FfiCore, speed: u8) -> bool {
    with_core(core, |c| c.set_leveller_speed(speed).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_leveller_max_gain(core: *mut FfiCore, db: f32) -> bool {
    with_core(core, |c| c.set_leveller_max_gain(db).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_leveller_lookahead(core: *mut FfiCore, enabled: bool) -> bool {
    with_core(core, |c| c.set_leveller_lookahead(enabled).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_leveller_gate(core: *mut FfiCore, db: f32) -> bool {
    with_core(core, |c| c.set_leveller_gate(db).is_ok())
}

/// Bit k of each mask = input k.
#[no_mangle]
pub extern "C" fn dspi_set_leveller_masks(core: *mut FfiCore, detector: u8, apply: u8) -> bool {
    with_core(core, |c| c.set_leveller_masks(detector, apply).is_ok())
}

/// Select the audio input source (firmware InputSource enum). Bluetooth (7)
/// is a checked write: false when the device refused it (its input is off;
/// `bluetooth_enabled` is read again).
#[no_mangle]
pub extern "C" fn dspi_set_input_source(core: *mut FfiCore, source: u8) -> bool {
    with_core(core, |c| c.set_input_source(source).is_ok())
}

/// Set psybass parameter `param` (PSYBASS_PARAM_*).
#[no_mangle]
pub extern "C" fn dspi_set_psybass_param(core: *mut FfiCore, param: u8, value: f32) -> bool {
    with_core(core, |c| c.set_psybass_param(param, value).is_ok())
}

/// Bit k: psybass processes output k.
#[no_mangle]
pub extern "C" fn dspi_set_psybass_mask(core: *mut FfiCore, mask: u16) -> bool {
    with_core(core, |c| c.set_psybass_mask(mask).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_psybass_enabled(core: *mut FfiCore, enabled: bool) -> bool {
    with_core(core, |c| c.set_psybass_enabled(enabled).is_ok())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Matrix / Outputs
// ═══════════════════════════════════════════════════════════════════

#[no_mangle]
pub extern "C" fn dspi_set_matrix_route(
    core: *mut FfiCore,
    input: u8,
    output: u8,
    enabled: bool,
    gain: f32,
    invert: bool,
) -> bool {
    with_core(core, |c| c.set_matrix_route(input, output, enabled, gain, invert).is_ok())
}

/// Enable/disable an output. Returns the resulting state (1 on, 0 off; the
/// firmware may refuse a PDM / Core 1 conflict), or −1 on error.
#[no_mangle]
pub extern "C" fn dspi_set_output_enable(core: *mut FfiCore, output: u8, enabled: bool) -> i8 {
    with_core(core, |c| match c.set_output_enable(output, enabled) {
        Ok(v) => v as i8,
        Err(_) => -1,
    })
}

#[no_mangle]
pub extern "C" fn dspi_set_output_gain(core: *mut FfiCore, output: u8, db: f32) -> bool {
    with_core(core, |c| c.set_output_gain(output, db).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_output_mute(core: *mut FfiCore, output: u8, muted: bool) -> bool {
    with_core(core, |c| c.set_output_mute(output, muted).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_output_delay(core: *mut FfiCore, output: u8, ms: f32) -> bool {
    with_core(core, |c| c.set_output_delay(output, ms).is_ok())
}

/// Set limiter parameter `param` (LIMITER_PARAM_*) of `output`
/// (LIMITER_ALL_OUTPUTS = every output).
#[no_mangle]
pub extern "C" fn dspi_set_limiter_param(core: *mut FfiCore, output: u8, param: u8, value: f32) -> bool {
    with_core(core, |c| c.set_limiter_param(output, param, value).is_ok())
}

/// Read gain reduction (dB, positive = reducing) for every output into
/// `out_gr`, which must hold MAX_OUTPUTS floats.
#[no_mangle]
pub extern "C" fn dspi_fetch_limiter_meter(core: *mut FfiCore, out_gr: *mut f32) -> bool {
    if out_gr.is_null() {
        return false;
    }
    let Some((dev, n)) = with_core(core, |c| c.dev().ok().map(|d| (d, c.state.num_output_channels as usize))) else { return false };
    match commands::read_limiter_meter(&dev, n) {
        Ok(gr) => {
            unsafe { std::slice::from_raw_parts_mut(out_gr, MAX_OUTPUTS) }.copy_from_slice(&gr);
            true
        }
        Err(_) => false,
    }
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Pins / Output config
// ═══════════════════════════════════════════════════════════════════

/// Returns a PIN_CONFIG_* status (0 = success), 0xFF on communication error.
#[no_mangle]
pub extern "C" fn dspi_set_output_pin(core: *mut FfiCore, slot: u8, pin: u8) -> u8 {
    with_core(core, |c| c.set_output_pin(slot, pin).unwrap_or(0xFF))
}

/// Returns the pin number, 0xFF on error.
#[no_mangle]
pub extern "C" fn dspi_fetch_output_pin(core: *mut FfiCore, slot: u8) -> u8 {
    with_core(core, |c| c.fetch_output_pin(slot).unwrap_or(0xFF))
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Channel Names
// ═══════════════════════════════════════════════════════════════════

#[no_mangle]
pub extern "C" fn dspi_set_channel_name(core: *mut FfiCore, ch: u8, name: *const c_char) -> bool {
    let Some(name) = c_str(name) else { return false };
    with_core(core, |c| c.set_channel_name(ch, name).is_ok())
}

/// Read a channel name from the device into `out_buf`.
#[no_mangle]
pub extern "C" fn dspi_get_channel_name(core: *mut FfiCore, ch: u8, out_buf: *mut c_char, buf_len: u32) -> bool {
    with_core(core, |c| match c.fetch_channel_name(ch) {
        Ok(name) => copy_out(&name, out_buf, buf_len),
        Err(_) => false,
    })
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Presets
// ═══════════════════════════════════════════════════════════════════

#[no_mangle]
pub extern "C" fn dspi_set_preset_name(core: *mut FfiCore, slot: u8, name: *const c_char) -> bool {
    let Some(name) = c_str(name) else { return false };
    with_core(core, |c| c.set_preset_name(slot, name).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_get_preset_name(core: *mut FfiCore, slot: u8, out_buf: *mut c_char, buf_len: u32) -> bool {
    with_core(core, |c| match c.get_preset_name(slot) {
        Ok(name) => copy_out(&name, out_buf, buf_len),
        Err(_) => false,
    })
}

#[no_mangle]
pub extern "C" fn dspi_get_preset_directory(core: *mut FfiCore, out_dir: *mut PresetDirectory) -> bool {
    if out_dir.is_null() {
        return false;
    }
    with_core(core, |c| match c.get_preset_directory() {
        Ok(dir) => {
            unsafe { *out_dir = dir };
            true
        }
        Err(_) => false,
    })
}

/// mode 0 = load `default_slot` at boot, 1 = load the last active slot.
#[no_mangle]
pub extern "C" fn dspi_set_preset_startup(core: *mut FfiCore, mode: u8, default_slot: u8) -> bool {
    with_core(core, |c| c.set_preset_startup(mode, default_slot).is_ok())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Flash / System
// ═══════════════════════════════════════════════════════════════════

/// Restart the device into its USB bootloader.
#[no_mangle]
pub extern "C" fn dspi_enter_bootloader(core: *mut FfiCore) -> bool {
    let (serial, sent) = with_core(core, |c| (c.device_manager.usb_serial().map(str::to_owned), c.enter_bootloader().is_ok()));
    // The board drops to restart, and is waited for. (The hot-plug poll that
    // sees it go runs on this thread too.)
    if let (Some(serial), true) = (serial, sent) {
        wifi::ffi::expect_return(core, &serial);
    }
    sent
}

/// Core 1 mode (0 = idle, 1 = PDM, 2 = EQ worker), −1 on error.
#[no_mangle]
pub extern "C" fn dspi_fetch_core1_mode(core: *mut FfiCore) -> i8 {
    with_core(core, |c| c.fetch_core1_mode().map(|v| v as i8).unwrap_or(-1))
}

/// 1 if enabling `output` would conflict with Core 1's mode, 0 if not, −1 on error.
#[no_mangle]
pub extern "C" fn dspi_check_core1_conflict(core: *mut FfiCore, output: u8) -> i8 {
    with_core(core, |c| c.check_core1_conflict(output).map(|v| v as i8).unwrap_or(-1))
}

#[no_mangle]
pub extern "C" fn dspi_clear_clips(core: *mut FfiCore) -> bool {
    // Without the core's lock, as the meter read it follows.
    device_of(core).is_some_and(|d| d.send_ok(&registry::vc::MEAS::CLIP_CLEAR, 0, &[]).is_ok())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — DSP Math (stateless, no device needed)
// ═══════════════════════════════════════════════════════════════════

/// Whether Bypass Master EQ switches off wire channel `ch`'s bands (inputs 1-2).
#[no_mangle]
pub extern "C" fn dspi_channel_eq_bypassed(core: *const FfiCore, ch: u8) -> bool {
    with_core_const(core, |c| c.channel_eq_bypassed(ch))
}

/// The band as another type (macOS `retyped(to:)`): frequency, Q and gain are
/// kept, except across a Linkwitz Transform, whose gain is a frequency.
#[no_mangle]
pub extern "C" fn dspi_retype_band(band: FilterParams, new_type: u8) -> FilterParams {
    dsp_math::retype_band(band, new_type)
}

/// Magnitude in dB at one frequency for a chain of bands.
#[no_mangle]
pub extern "C" fn dspi_compute_response(filters: *const FilterParams, num_filters: u32, freq: f32) -> f32 {
    if filters.is_null() || num_filters == 0 {
        return 0.0;
    }
    let slice = unsafe { std::slice::from_raw_parts(filters, num_filters as usize) };
    dsp_math::response_at(freq, slice)
}

/// 201-point magnitude curve (dB, 10 Hz..20 kHz log-spaced).
/// `out_magnitudes` must hold 201 doubles.
#[no_mangle]
pub extern "C" fn dspi_compute_magnitude_curve(
    filters: *const FilterParams,
    num_filters: u32,
    out_magnitudes: *mut f64,
) -> bool {
    if out_magnitudes.is_null() {
        return false;
    }
    let slice = if filters.is_null() || num_filters == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(filters, num_filters as usize) }
    };
    let curve = dsp_math::compute_magnitude_curve(slice);
    unsafe { std::slice::from_raw_parts_mut(out_magnitudes, MAGNITUDE_POINTS) }.copy_from_slice(&curve);
    true
}

/// 201-point phase curve in degrees over the same grid; continuous when
/// `unwrap` is set, otherwise wrapped to ±180°.
#[no_mangle]
pub extern "C" fn dspi_compute_phase_curve(
    filters: *const FilterParams,
    num_filters: u32,
    unwrap: bool,
    out_phases: *mut f64,
) -> bool {
    if out_phases.is_null() {
        return false;
    }
    let slice = if filters.is_null() || num_filters == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(filters, num_filters as usize) }
    };
    let curve = dsp_math::compute_phase_curve(slice, unwrap);
    unsafe { std::slice::from_raw_parts_mut(out_phases, MAGNITUDE_POINTS) }.copy_from_slice(&curve);
    true
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Hot-Plug
// ═══════════════════════════════════════════════════════════════════

/// Register a callback for device arrival/departure events.
#[no_mangle]
pub extern "C" fn dspi_set_hotplug_callback(
    core: *mut FfiCore,
    callback: DeviceEventCallback,
    user_data: *mut c_void,
) -> bool {
    with_core(core, |c| {
        c.hotplug_callback = Some((callback, user_data));
        true
    })
}

/// Poll for hot-plug changes (~every 500 ms). Fires the registered callback
/// for arrivals (event 0) and departures (event 1).
#[no_mangle]
pub extern "C" fn dspi_poll_hotplug(core: *mut FfiCore) {
    let reopen = with_core(core, |c| {
        let (arrivals, departures, reopen) = c.device_manager.poll_changes();
        if let Some((callback, user_data)) = c.hotplug_callback {
            for (event, serials) in [(0u8, &arrivals), (1u8, &departures)] {
                for serial in serials {
                    let mut buf = serial.as_bytes().to_vec();
                    buf.push(0);
                    callback(event, buf.as_ptr() as *const c_char, user_data);
                }
            }
        }
        reopen
    });
    if let Some(open) = reopen {
        connect::open_on_thread(core, open, |_, _| {});
    }
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Upmixer, subharmonic synth, tube modeller
// ═══════════════════════════════════════════════════════════════════

/// Set upmixer parameter `id` (UPMIX_PARAM_*). RP2350 only.
#[no_mangle]
pub extern "C" fn dspi_set_upmix_param(core: *mut FfiCore, id: u8, value: f32) -> bool {
    with_core(core, |c| c.set_upmix_param(id, value).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_fetch_upmix_status(core: *mut FfiCore, out: *mut UpmixStatus) -> bool {
    if out.is_null() {
        return false;
    }
    // Read without the core's lock (a worker polls it over a hub or Wi-Fi)
    let Some(dev) = device_of(core) else { return false };
    match commands::read_upmix_status(&dev) {
        Ok(st) => {
            unsafe { *out = st };
            true
        }
        Err(_) => false,
    }
}

/// Set parameter `id` (UPMIX_PARAM_*, 0..17) of upmixer profile `profile`.
#[no_mangle]
pub extern "C" fn dspi_set_upmix_profile_param(core: *mut FfiCore, profile: u8, id: u8, value: f32) -> bool {
    with_core(core, |c| c.set_upmix_profile_param(profile, id, value).is_ok())
}

/// Route generated channel `g` of `profile` to the outputs in `mask`.
#[no_mangle]
pub extern "C" fn dspi_set_upmix_route(core: *mut FfiCore, profile: u8, g: u8, mask: u16, trim_db: f32, invert: bool) -> bool {
    with_core(core, |c| c.set_upmix_route(profile, g, mask, trim_db, invert).is_ok())
}

/// One upmixer profile from the state.
#[no_mangle]
pub extern "C" fn dspi_upmix_profile(core: *mut FfiCore, profile: u8, out: *mut UpmixProfileInfo) -> bool {
    if out.is_null() {
        return false;
    }
    with_core(core, |c| match c.upmix_profile_info(profile) {
        Some(p) => {
            unsafe { *out = p };
            true
        }
        None => false,
    })
}

/// Replace a whole upmixer profile (routes first, then the rest).
#[no_mangle]
pub extern "C" fn dspi_apply_upmix_profile(core: *mut FfiCore, profile: u8, info: *const UpmixProfileInfo) -> bool {
    if info.is_null() {
        return false;
    }
    let info = unsafe { *info };
    with_core(core, |c| c.apply_upmix_profile(profile, &upmix::UpmixProfile::from_info(&info)).is_ok())
}

/// Re-read both upmixer profiles from the device.
#[no_mangle]
pub extern "C" fn dspi_fetch_upmix_config(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.fetch_upmix_config().is_ok())
}

/// Set spatializer parameter `id` (SPATIAL_PARAM_*).
#[no_mangle]
pub extern "C" fn dspi_set_spatial_param(core: *mut FfiCore, id: u8, value: f32) -> bool {
    with_core(core, |c| c.set_spatial_param(id, value).is_ok())
}

/// Current value of spatializer parameter `id` (SPATIAL_PARAM_*).
#[no_mangle]
pub extern "C" fn dspi_spatial_param(core: *mut FfiCore, id: u8) -> f32 {
    with_core(core, |c| c.spatial_param(id))
}

/// The whole spatializer config in one write; `floats` holds the seven
/// parameters from SPATIAL_PARAM_WIDTH on.
#[no_mangle]
pub extern "C" fn dspi_apply_spatial_config(core: *mut FfiCore, enabled: bool, mode: u8, pairs: u8, floats: *const f32) -> bool {
    if floats.is_null() {
        return false;
    }
    let mut f = [0.0f32; protocol::SPATIAL_PARAM_COUNT];
    f.copy_from_slice(unsafe { std::slice::from_raw_parts(floats, protocol::SPATIAL_PARAM_COUNT) });
    with_core(core, |c| c.apply_spatial_config(enabled, mode, pairs, &f).is_ok())
}

/// Re-read the spatializer config from the device.
#[no_mangle]
pub extern "C" fn dspi_fetch_spatial_config(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.fetch_spatial_config().is_ok())
}

/// Output pairs the spatializer can run on.
#[no_mangle]
pub extern "C" fn dspi_spatial_pair_count(core: *mut FfiCore) -> u8 {
    with_core(core, |c| c.spatial_pair_count())
}

/// Set subharmonic synth parameter `id` (SUBHARM_PARAM_*).
#[no_mangle]
pub extern "C" fn dspi_set_subharm_param(core: *mut FfiCore, id: u8, value: f32) -> bool {
    with_core(core, |c| c.set_subharm_param(id, value).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_subharm_solo(core: *mut FfiCore, solo: bool) -> bool {
    with_core(core, |c| c.set_subharm_solo(solo).is_ok())
}

/// Headroom the subharm settings cost, dB (0 = none).
#[no_mangle]
pub extern "C" fn dspi_fetch_subharm_headroom(core: *mut FfiCore, out_db: *mut f32) -> bool {
    if out_db.is_null() {
        return false;
    }
    let Some(dev) = device_of(core) else { return false };
    match commands::read_subharm_headroom(&dev) {
        Ok(db) => {
            unsafe { *out_db = db };
            true
        }
        Err(_) => false,
    }
}

/// Synthesized sub peak per output, 0..1. `out` must hold MAX_OUTPUTS floats.
#[no_mangle]
pub extern "C" fn dspi_fetch_subharm_meter(core: *mut FfiCore, out: *mut f32) -> bool {
    if out.is_null() {
        return false;
    }
    // Read without the core's lock (a worker polls it over a hub or Wi-Fi)
    let Some((dev, n)) = with_core(core, |c| c.dev().ok().map(|d| (d, c.state.num_output_channels as usize))) else {
        return false;
    };
    match commands::read_subharm_meter(&dev, n) {
        Ok(m) => {
            unsafe { std::slice::from_raw_parts_mut(out, MAX_OUTPUTS) }.copy_from_slice(&m);
            true
        }
        Err(_) => false,
    }
}

/// Set tube parameter `idx` (TUBE_PARAM_*).
#[no_mangle]
pub extern "C" fn dspi_set_tube_param(core: *mut FfiCore, idx: u8, value: f32) -> bool {
    with_core(core, |c| c.set_tube_param(idx, value).is_ok())
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Hardware IO (outputs, clocks, inputs). Status-returning calls
// give the PIN_CONFIG_* code, or 255 when the device did not answer.
// ═══════════════════════════════════════════════════════════════════

/// Slot type: 0 = S/PDIF, 1 = I2S.
#[no_mangle]
pub extern "C" fn dspi_set_output_type(core: *mut FfiCore, slot: u8, kind: u8) -> u8 {
    with_core(core, |c| c.set_output_type(slot, kind).unwrap_or(255))
}

/// I2S BCK pin (LRCLK = +1); role 0 = master/shared, 1 = slave pair.
#[no_mangle]
pub extern "C" fn dspi_set_i2s_bck_pin(core: *mut FfiCore, role: u8, pin: u8) -> u8 {
    with_core(core, |c| c.set_i2s_bck_pin(role, pin).unwrap_or(255))
}

/// 0 = shared clock pins, 1 = separate slave pins.
#[no_mangle]
pub extern "C" fn dspi_set_i2s_clock_pin_mode(core: *mut FfiCore, mode: u8) -> u8 {
    with_core(core, |c| c.set_i2s_clock_pin_mode(mode).unwrap_or(255))
}

/// Master clock output on/off.
#[no_mangle]
pub extern "C" fn dspi_set_mck_enabled(core: *mut FfiCore, enabled: bool) -> u8 {
    with_core(core, |c| c.set_mck_enabled(enabled).unwrap_or(255))
}

/// Master clock pin (MCK off first).
#[no_mangle]
pub extern "C" fn dspi_set_mck_pin(core: *mut FfiCore, pin: u8) -> u8 {
    with_core(core, |c| c.set_mck_pin(pin).unwrap_or(255))
}

/// 0 = 128 x fs, 1 = 256 x fs.
#[no_mangle]
pub extern "C" fn dspi_set_mck_multiplier(core: *mut FfiCore, mult: u8) -> u8 {
    with_core(core, |c| c.set_mck_multiplier(mult).unwrap_or(255))
}

/// ADAT optical output (RP2350).
#[no_mangle]
pub extern "C" fn dspi_set_adat_out_enabled(core: *mut FfiCore, enabled: bool) -> u8 {
    with_core(core, |c| c.set_adat_out_enabled(enabled).unwrap_or(255))
}

/// ADAT output data pin.
#[no_mangle]
pub extern "C" fn dspi_set_adat_out_pin(core: *mut FfiCore, pin: u8) -> u8 {
    with_core(core, |c| c.set_adat_out_pin(pin).unwrap_or(255))
}

/// S/PDIF input RX pin (index 0-3).
#[no_mangle]
pub extern "C" fn dspi_set_spdif_rx_pin(core: *mut FfiCore, index: u8, pin: u8) -> u8 {
    with_core(core, |c| c.set_spdif_rx_pin(index, pin).unwrap_or(255))
}

/// Enable S/PDIF input 2-4 (index 1-3).
#[no_mangle]
pub extern "C" fn dspi_set_spdif_input_enabled(core: *mut FfiCore, index: u8, enabled: bool) -> u8 {
    with_core(core, |c| c.set_spdif_input_enabled(index, enabled).unwrap_or(255))
}

/// I2S input data pin of a pair (0-3).
#[no_mangle]
pub extern "C" fn dspi_set_i2s_rx_pin(core: *mut FfiCore, pair: u8, pin: u8) -> u8 {
    with_core(core, |c| c.set_i2s_rx_pin(pair, pin).unwrap_or(255))
}

/// I2S input channels: 2, 4, 6 or 8.
#[no_mangle]
pub extern "C" fn dspi_set_i2s_input_channels(core: *mut FfiCore, channels: u8) -> u8 {
    with_core(core, |c| c.set_i2s_input_channels(channels).unwrap_or(255))
}

/// ADAT input on/off (needs a pin).
#[no_mangle]
pub extern "C" fn dspi_set_adat_input_enabled(core: *mut FfiCore, enabled: bool) -> u8 {
    with_core(core, |c| c.set_adat_input_enabled(enabled).unwrap_or(255))
}

/// S/PDIF input block switch (INPUT.SPDIF_RX_ENABLE). PIN_CONFIG_* status.
#[no_mangle]
pub extern "C" fn dspi_set_spdif_rx_enable(core: *mut FfiCore, enabled: bool) -> u8 {
    with_core(core, |c| c.set_spdif_rx_enable(enabled).unwrap_or(255))
}

/// S/PDIF inputs in the block, 1-4 (INPUT.SPDIF_RX_COUNT). PIN_CONFIG_* status.
#[no_mangle]
pub extern "C" fn dspi_set_spdif_rx_count(core: *mut FfiCore, count: u8) -> u8 {
    with_core(core, |c| c.set_spdif_rx_count(count).unwrap_or(255))
}

/// I2S input block switch (INPUT.I2S_RX_ENABLE). PIN_CONFIG_* status.
#[no_mangle]
pub extern "C" fn dspi_set_i2s_input_enable(core: *mut FfiCore, enabled: bool) -> u8 {
    with_core(core, |c| c.set_i2s_input_enable(enabled).unwrap_or(255))
}

/// Whether the device would accept `source` as the input source now: its
/// input block is on (and, for S/PDIF, within the count; ADAT needs a pin).
#[no_mangle]
pub extern "C" fn dspi_input_source_selectable(core: *mut FfiCore, source: u8) -> bool {
    clean_bool(with_core(core, |c| c.input_source_selectable(source)))
}

/// PWM right-channel pin of a slot. PIN_CONFIG_* status.
#[no_mangle]
pub extern "C" fn dspi_set_output_pin_r(core: *mut FfiCore, slot: u8, pin: u8) -> u8 {
    with_core(core, |c| c.set_output_pin_r(slot, pin).unwrap_or(0xFF))
}

/// PWM quality level of a slot: 0 Low, 1 Medium, 2 High.
#[no_mangle]
pub extern "C" fn dspi_set_pwm_level(core: *mut FfiCore, slot: u8, level: u8) -> bool {
    with_core(core, |c| c.set_pwm_level(slot, level).is_ok())
}

/// AC-3 / DTS decode: enable, DRC mode (0 off, 1 full, 2 half), dialnorm
/// (0 ignore, 1 apply).
#[no_mangle]
pub extern "C" fn dspi_set_decode_config(core: *mut FfiCore, enabled: bool, drc: u8, dialnorm: u8) -> bool {
    with_core(core, |c| c.set_decode_config(enabled, drc, dialnorm).is_ok())
}

/// Re-read the decode settings (sets `decode_supported`).
#[no_mangle]
pub extern "C" fn dspi_fetch_decode_config(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.fetch_decode_config().is_ok())
}

/// Read the S/PDIF bitstream view, from any thread; the state changes only
/// with `dspi_adopt_bitstream_status`.
#[no_mangle]
pub extern "C" fn dspi_fetch_bitstream_status(core: *mut FfiCore, out: *mut SpdifBitstreamStatus) -> bool {
    write_out(out, device_of(core).and_then(|dev| commands::read_bitstream_status(&dev).ok()))
}

/// Put a read of the bitstream view into the state, on the UI thread; null
/// when the read failed (the device has no such view).
#[no_mangle]
pub extern "C" fn dspi_adopt_bitstream_status(core: *mut FfiCore, status: *const SpdifBitstreamStatus) {
    with_core(core, |c| c.adopt_bitstream_status(unsafe { status.as_ref() }));
}

/// ADAT input data pin; 0xFF clears it.
#[no_mangle]
pub extern "C" fn dspi_set_adat_input_pin(core: *mut FfiCore, pin: u8) -> u8 {
    with_core(core, |c| c.set_adat_input_pin(pin).unwrap_or(255))
}

/// ADAT input clock: 0 = master, 1 = slave.
#[no_mangle]
pub extern "C" fn dspi_set_adat_input_clock_mode(core: *mut FfiCore, mode: u8) -> u8 {
    with_core(core, |c| c.set_adat_input_clock_mode(mode).unwrap_or(255))
}

/// Master-mode input rate for I2S and ADAT: 0 = 44.1k, 1 = 48k, 2 = 96k.
#[no_mangle]
pub extern "C" fn dspi_set_input_rate(core: *mut FfiCore, index: u8) -> bool {
    with_core(core, |c| c.set_input_rate(index).is_ok())
}

/// The rate the pipeline runs at now, Hz (0 if unknown).
#[no_mangle]
pub extern "C" fn dspi_fetch_input_rate(core: *mut FfiCore) -> u32 {
    with_core(core, |c| c.fetch_input_rate().unwrap_or(0))
}

/// I2S input clock: 0 = master, 1 = slave (applied by the device later).
#[no_mangle]
pub extern "C" fn dspi_set_i2s_clock_mode(core: *mut FfiCore, mode: u8) -> bool {
    with_core(core, |c| c.set_i2s_clock_mode(mode).is_ok())
}

/// `which`: 0 = I2S slave lock, 1 = ADAT input lock. From any thread.
#[no_mangle]
pub extern "C" fn dspi_fetch_input_lock(core: *mut FfiCore, which: u8, out: *mut InputLockStatus) -> bool {
    let read = if which == 0 { commands::read_i2s_slave_status } else { commands::read_adat_input_status };
    write_out(out, device_of(core).and_then(|dev| read(&dev).ok()))
}

/// From any thread.
#[no_mangle]
pub extern "C" fn dspi_fetch_adat_out_status(core: *mut FfiCore, out: *mut AdatOutStatus) -> bool {
    write_out(out, device_of(core).and_then(|dev| commands::read_adat_out_status(&dev).ok()))
}

// ═══════════════════════════════════════════════════════════════════
// FFI — DAC hardware mute, LG Sound Sync, UART / I2C control
// ═══════════════════════════════════════════════════════════════════

/// Send a DAC mute config; read it back with `dspi_fetch_dac_mute` ~150 ms later.
#[no_mangle]
pub extern "C" fn dspi_set_dac_mute(core: *mut FfiCore, enabled: bool, active_low: bool, pin: u8, hold_ms: u16, release_ms: u16) -> bool {
    with_core(core, |c| c.set_dac_mute(enabled, active_low, pin, hold_ms, release_ms).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_fetch_dac_mute(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.fetch_dac_mute().is_ok())
}

/// Pulse the DAC mute output for ~1 s. Returns 0 when started, 3 when the
/// feature is disabled, 255 if the device did not answer.
#[no_mangle]
pub extern "C" fn dspi_test_dac_mute(core: *mut FfiCore) -> u8 {
    with_core(core, |c| c.test_dac_mute().unwrap_or(255))
}

#[no_mangle]
pub extern "C" fn dspi_set_lg_sound_sync(core: *mut FfiCore, enabled: bool) -> bool {
    with_core(core, |c| c.set_lg_sound_sync(enabled).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_fetch_lg_status(core: *mut FfiCore, out: *mut LgStatus) -> bool {
    if out.is_null() {
        return false;
    }
    with_core(core, |c| match c.fetch_lg_status() {
        Ok(st) => {
            unsafe { *out = st };
            true
        }
        Err(_) => false,
    })
}

/// Re-read both control interface configs and their status into the state.
#[no_mangle]
pub extern "C" fn dspi_fetch_ctrl_ifaces(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.fetch_ctrl_ifaces().is_ok())
}

/// Send a UART config; read the outcome with `dspi_fetch_ctrl_ifaces` ~250 ms
/// later. Returns 0 when the device accepted it, else the PIN_CONFIG_* code of
/// its refusal (0xFF when it gave none).
#[no_mangle]
pub extern "C" fn dspi_set_uart(core: *mut FfiCore, config: UartConfig) -> u8 {
    with_core(core, |c| c.set_uart(config).unwrap_or(0xFF))
}

/// As `dspi_set_uart`: 0 accepted, else the PIN_CONFIG_* refusal (0xFF none).
#[no_mangle]
pub extern "C" fn dspi_set_i2c(core: *mut FfiCore, config: I2cConfig) -> u8 {
    with_core(core, |c| c.set_i2c(config).unwrap_or(0xFF))
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Device notifications
// ═══════════════════════════════════════════════════════════════════

/// Register the callback the notification listener thread calls when
/// packets are waiting. It runs on that thread: it must only schedule
/// `dspi_process_notifications` on the GUI thread.
#[no_mangle]
pub extern "C" fn dspi_set_notify_callback(
    core: *mut FfiCore,
    callback: notify::NotifyCallback,
    user_data: *mut c_void,
) {
    with_core(core, |c| c.device_manager.notify_hub().set_waker(callback, user_data));
}

/// Apply the queued device notifications to the state. `out` receives what
/// changed (`NOTIFY_*` flags and the wire channels whose filters changed).
#[no_mangle]
pub extern "C" fn dspi_process_notifications(core: *mut FfiCore, out: *mut notify::NotifyResult) {
    let r = with_core(core, |c| c.process_notifications());
    if !out.is_null() {
        unsafe { *out = r };
    }
}

/// `dspi_process_notifications` for the batch held back while a device
/// backup or restore ran. Those packets are stale: the run's own preset
/// loads announced them and it kept the baseline itself, so a preset load
/// among them re-reads the state but does not make it the baseline (that
/// would mark the unsaved changes the run put back as saved).
#[no_mangle]
pub extern "C" fn dspi_process_stale_notifications(core: *mut FfiCore, out: *mut notify::NotifyResult) {
    let r = with_core(core, |c| c.process_notifications_keeping_baseline());
    if !out.is_null() {
        unsafe { *out = r };
    }
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Spectrum analyser
// ═══════════════════════════════════════════════════════════════════

/// Register the callback the analyser worker calls (on its own thread) when
/// the caps or the snapshot changed. It must only schedule work on the GUI
/// thread. NULL stops the calls; once this returns, no call is in progress.
#[no_mangle]
pub extern "C" fn dspi_rta_set_callback(core: *mut FfiCore, callback: Option<extern "C" fn(user_data: *mut c_void)>, user_data: *mut c_void) {
    with_core(core, |c| c.device_manager.rta_hub().set_waker(callback, user_data));
}

/// Probe and start polling the connected device's analyser (compatible
/// firmware only). Stops by itself on disconnect.
#[no_mangle]
pub extern "C" fn dspi_rta_start(core: *mut FfiCore) {
    with_core(core, |c| c.device_manager.start_rta());
}

/// What to analyse. A zero mask releases the analyser.
#[no_mangle]
pub extern "C" fn dspi_rta_set_request(core: *mut FfiCore, request: *const rta::RtaRequest) {
    if request.is_null() {
        return;
    }
    let r = unsafe { *request };
    with_core(core, |c| c.device_manager.rta_hub().set_request(r));
}

/// The analyser's capabilities (`supported` false until probed or without one).
#[no_mangle]
pub extern "C" fn dspi_rta_get_caps(core: *mut FfiCore, out: *mut rta::RtaCapsInfo) {
    if out.is_null() {
        return;
    }
    let caps = with_core(core, |c| c.device_manager.rta_hub().caps());
    unsafe { *out = caps };
}

/// Copy the latest snapshot into `out`.
#[no_mangle]
pub extern "C" fn dspi_rta_get_snapshot(core: *mut FfiCore, out: *mut rta::RtaSnapshot) {
    if out.is_null() {
        return;
    }
    let hub = with_core(core, |c| c.device_manager.rta_hub());
    unsafe { *out = hub.snapshot() };
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Signal generator
// ═══════════════════════════════════════════════════════════════════

/// The generator's caps and signal types. False on a USB error; true with
/// `supported` false when the firmware has no generator.
#[no_mangle]
pub extern "C" fn dspi_siggen_fetch_caps(core: *mut FfiCore, out: *mut siggen::SiggenCaps) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(dev) = device_of(core) else { return false };
    match dev.fetch_siggen_caps() {
        Ok(caps) => {
            unsafe { *out = caps };
            true
        }
        Err(_) => false,
    }
}

/// The config the generator runs (as the device sanitised it).
#[no_mangle]
pub extern "C" fn dspi_siggen_get_config(core: *mut FfiCore, out: *mut siggen::SiggenConfig) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(dev) = device_of(core) else { return false };
    match dev.fetch_siggen_config() {
        Ok(cfg) => {
            unsafe { *out = cfg };
            true
        }
        Err(_) => false,
    }
}

/// Stage a config; a running generator restarts with it. The device ACKs
/// even a config it refuses: read it back to check.
#[no_mangle]
pub extern "C" fn dspi_siggen_set_config(core: *mut FfiCore, cfg: *const siggen::SiggenConfig) -> bool {
    if cfg.is_null() {
        return false;
    }
    let cfg = unsafe { *cfg };
    device_of(core).is_some_and(|d| d.set_siggen_config(&cfg).is_ok())
}

/// SIGGEN_CTL_START / STOP (fade) / STOP_NOW. False if refused.
#[no_mangle]
pub extern "C" fn dspi_siggen_control(core: *mut FfiCore, action: u16) -> bool {
    device_of(core).is_some_and(|d| d.siggen_control(action).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_siggen_get_status(core: *mut FfiCore, out: *mut siggen::SiggenStatus) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(dev) = device_of(core) else { return false };
    match dev.fetch_siggen_status() {
        Ok(s) => {
            unsafe { *out = s };
            true
        }
        Err(_) => false,
    }
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Statistics
// ═══════════════════════════════════════════════════════════════════

/// Every Statistics-window counter, each telemetry struct read once.
#[no_mangle]
pub extern "C" fn dspi_fetch_stats(core: *mut FfiCore, out: *mut crate::stats::StatsSnapshot) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(dev) = device_of(core) else { return false };
    match dev.fetch_stats() {
        Ok(v) => {
            unsafe { *out = v };
            true
        }
        Err(_) => false,
    }
}

/// One REQ_GET_STATUS u32 counter (STAT_*).
#[no_mangle]
pub extern "C" fn dspi_fetch_stat(core: *mut FfiCore, which: u16, out: *mut u32) -> bool {
    if out.is_null() {
        return false;
    }
    with_core(core, |c| match c.fetch_stat(which) {
        Ok(v) => {
            unsafe { *out = v };
            true
        }
        Err(_) => false,
    })
}

#[no_mangle]
pub extern "C" fn dspi_fetch_buffer_stats(core: *mut FfiCore, out: *mut stats::BufferStats) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(dev) = device_of(core) else { return false };
    match dev.fetch_buffer_stats() {
        Ok(s) => {
            unsafe { *out = s };
            true
        }
        Err(_) => false,
    }
}

/// Re-express a buffer stats packet against the 512-frame output ring
/// (firmware with the latency setting; the wire keeps a 768-frame scale).
#[no_mangle]
pub extern "C" fn dspi_buffer_stats_to_ring(stats: *mut stats::BufferStats) {
    if stats.is_null() {
        return;
    }
    let s = unsafe { &mut *stats };
    for o in s.spdif.iter_mut() {
        *o = o.rescaled_to_ring();
    }
}

/// Fill of one buffer slot in %, to frame resolution.
#[no_mangle]
pub extern "C" fn dspi_buffer_precise_fill(slot: *const stats::SpdifBufferStats) -> f64 {
    if slot.is_null() {
        return 0.0;
    }
    unsafe { &*slot }.precise_fill_pct()
}

/// The output ring health. Returns 1 and fills `out` when read, 0 on
/// firmware without it (no latency setting), −1 when a read timed out
/// (keep what is shown).
#[no_mangle]
pub extern "C" fn dspi_fetch_ring_health(core: *mut FfiCore, out: *mut stats::RingHealth) -> i8 {
    if out.is_null() {
        return -1;
    }
    let Some(dev) = device_of(core) else { return -1 };
    match dev.fetch_ring_health() {
        Ok(Some(h)) => {
            unsafe { *out = h };
            1
        }
        Ok(None) => 0,
        Err(_) => -1,
    }
}

/// System Statistics' section for a wireless input (`wireless_stats::read`)
/// as JSON; `{}` for none. Returns its length with the NUL, 0 when a read
/// timed out (keep what is shown). Reads the device: ask once, with room.
#[no_mangle]
pub extern "C" fn dspi_fetch_wireless_stats(core: *mut FfiCore, source: u8, out_buf: *mut c_char, buf_len: u32) -> u32 {
    let Some(dev) = device_of(core) else { return 0 };
    let Ok(section) = wireless_stats::read(&dev, source) else { return 0 };
    let s = section.unwrap_or_else(|| serde_json::json!({})).to_string();
    if s.len() >= buf_len as usize || !copy_out(&s, out_buf, buf_len) {
        return 0;
    }
    (s.len() + 1) as u32
}

/// Set every VBAN counter back to zero (only while VBAN is the input).
#[no_mangle]
pub extern "C" fn dspi_clear_vban_stats(core: *mut FfiCore) -> bool {
    device_of(core).is_some_and(|d| d.set(&registry::vc::RADIO::VBAN_STATUS, 0, &[1], false) == transport::VcStatus::Ok)
}

/// Restart the buffer watermarks.
#[no_mangle]
pub extern "C" fn dspi_reset_buffer_stats(core: *mut FfiCore) -> bool {
    device_of(core).is_some_and(|d| d.reset_buffer_stats().is_ok())
}

// ═══════════════════════════════════════════════════════════════════
// Output latency and names
// ═══════════════════════════════════════════════════════════════════

/// Re-read the latency status and option table into the state.
#[no_mangle]
pub extern "C" fn dspi_fetch_output_latency(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.fetch_output_latency().is_ok())
}

/// The latency status alone (cheap; for polling `pending` after a set).
#[no_mangle]
pub extern "C" fn dspi_fetch_latency_status(core: *mut FfiCore, out: *mut LatencyStatus) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(dev) = device_of(core) else { return false };
    match commands::read_latency_status(&dev) {
        Ok(s) => {
            unsafe { *out = s };
            true
        }
        Err(_) => false,
    }
}

/// Select an output latency option (stored and applied by the device on
/// its main loop; poll `dspi_fetch_latency_status` until not pending).
#[no_mangle]
pub extern "C" fn dspi_set_output_latency(core: *mut FfiCore, id: u8) -> bool {
    with_core(core, |c| c.set_output_latency(id).is_ok())
}

/// Store the board name (sanitized to printable ASCII, 31 characters).
#[no_mangle]
pub extern "C" fn dspi_set_device_name(core: *mut FfiCore, name: *const c_char) -> bool {
    let Some(name) = c_str(name) else { return false };
    with_core(core, |c| c.set_device_name(name).is_ok())
}

/// Store an input source's name; empty restores the built-in one.
#[no_mangle]
pub extern "C" fn dspi_set_source_name(core: *mut FfiCore, source: u8, name: *const c_char) -> bool {
    let Some(name) = c_str(name) else { return false };
    with_core(core, |c| c.set_source_name(source, name).is_ok())
}

/// Re-read the board and source names into the state.
#[no_mangle]
pub extern "C" fn dspi_fetch_names(core: *mut FfiCore) -> bool {
    with_core(core, |c| {
        let a = c.fetch_source_names().is_ok();
        c.fetch_device_name().is_ok() && a
    })
}

/// A name sanitized as the device stores it (printable ASCII, 31 chars).
#[no_mangle]
pub extern "C" fn dspi_sanitize_name(name: *const c_char, out_buf: *mut c_char, buf_len: u32) -> bool {
    let Some(name) = c_str(name) else { return false };
    copy_out(&sanitize_name(name), out_buf, buf_len)
}

#[no_mangle]
pub extern "C" fn dspi_fetch_spdif_rx_status(core: *mut FfiCore, out: *mut stats::SpdifRxStatus) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(dev) = device_of(core) else { return false };
    match dev.fetch_spdif_rx_status() {
        Ok(s) => {
            unsafe { *out = s };
            true
        }
        Err(_) => false,
    }
}

/// `out` receives 24 bytes of IEC 60958 channel status.
#[no_mangle]
pub extern "C" fn dspi_fetch_spdif_rx_channel_status(core: *mut FfiCore, out: *mut u8) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(dev) = device_of(core) else { return false };
    match dev.fetch_spdif_rx_channel_status() {
        Ok(b) => {
            unsafe { std::slice::from_raw_parts_mut(out, 24) }.copy_from_slice(&b);
            true
        }
        Err(_) => false,
    }
}

/// GPIO of S/PDIF receiver `index`; false if it has none.
#[no_mangle]
pub extern "C" fn dspi_fetch_spdif_rx_pin(core: *mut FfiCore, index: u8, out: *mut u8) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(dev) = device_of(core) else { return false };
    match dev.fetch_spdif_rx_pin(index) {
        Ok(p) => {
            unsafe { *out = p };
            true
        }
        Err(_) => false,
    }
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Interrupt Monitor
// ═══════════════════════════════════════════════════════════════════

/// Copy the notification log lines after `after_id` into `buf` as
/// "time_ms<TAB>text<LF>" (ms since the Unix epoch), stopping before `buf`
/// would overflow. Returns the id of the last line written (`after_id` if
/// none); call again from there to get the rest.
#[no_mangle]
pub extern "C" fn dspi_monitor_read(core: *mut FfiCore, after_id: u64, buf: *mut c_char, buf_len: u32) -> u64 {
    if buf.is_null() || buf_len == 0 {
        return after_id;
    }
    let hub = with_core(core, |c| c.device_manager.notify_hub());
    let mut text = String::new();
    let mut last = after_id;
    let limit = buf_len as usize - 1;
    let mut full = false;
    hub.monitor.read_after(after_id, |e| {
        if full {
            return;
        }
        let line = format!("{}\t{}\n", e.time_ms, e.text);
        if text.len() + line.len() > limit {
            full = true;
            return;
        }
        text.push_str(&line);
        last = e.id;
    });
    copy_out(&text, buf, buf_len);
    last
}

/// Why the board's notifications cannot be read ("" while they can).
#[no_mangle]
pub extern "C" fn dspi_monitor_error(core: *mut FfiCore, buf: *mut c_char, buf_len: u32) -> u32 {
    let text = with_core(core, |c| c.device_manager.notify_hub()).monitor.error();
    copy_text(&text, buf, buf_len)
}

/// Empty the notification log.
#[no_mangle]
pub extern "C" fn dspi_monitor_clear(core: *mut FfiCore) {
    with_core(core, |c| c.device_manager.notify_hub().monitor.clear());
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Configuration and filter files
// ═══════════════════════════════════════════════════════════════════

/// Copy `s` into `buf` (NUL-terminated); returns the bytes needed including
/// the NUL, so a caller with too small a buffer can retry.
fn copy_text(s: &str, buf: *mut c_char, len: u32) -> u32 {
    let needed = s.len() as u32 + 1;
    if !buf.is_null() && len >= needed {
        copy_out(s, buf, len);
    }
    needed
}

/// The device's configuration as a `.dspipreset` document. Returns the length needed (see copy_text).
#[no_mangle]
pub extern "C" fn dspi_config_export(core: *mut FfiCore, name: *const c_char, app_version: *const c_char,
                                     buf: *mut c_char, len: u32) -> u32 {
    let text = with_core(core, |c| presetfile::export(&c.state, c_str(name).unwrap_or(""), c_str(app_version).unwrap_or("")));
    copy_text(&text, buf, len)
}

/// Check a document and describe it, as JSON {ok, error, name, platform,
/// firmware, savedUtc}. Returns the length needed.
#[no_mangle]
pub extern "C" fn dspi_config_inspect(text: *const c_char, buf: *mut c_char, len: u32) -> u32 {
    let out = match presetfile::parse(c_str(text).unwrap_or("")) {
        Ok(v) => {
            let (name, platform, firmware, saved) = presetfile::provenance(&v);
            serde_json::json!({ "ok": true, "name": name, "platform": platform, "firmware": firmware, "savedUtc": saved })
        }
        Err(e) => serde_json::json!({ "ok": false, "error": e }),
    };
    copy_text(&out.to_string(), buf, len)
}

/// Every channel's filters as a text file (`inputs` = live inputs to write).
#[no_mangle]
pub extern "C" fn dspi_filters_export(core: *mut FfiCore, inputs: u8, buf: *mut c_char, len: u32) -> u32 {
    let text = with_core(core, |c| filterfile::export(&c.state, inputs as usize));
    copy_text(&text, buf, len)
}

/// What a filter file holds, for the channel picker (JSON).
#[no_mangle]
pub extern "C" fn dspi_filters_inspect(core: *mut FfiCore, text: *const c_char, inputs: u8, buf: *mut c_char, len: u32) -> u32 {
    let out = with_core(core, |c| filterfile::inspect(&c.state, c_str(text).unwrap_or(""), inputs as usize));
    copy_text(&out.to_string(), buf, len)
}

/// Read the whole control surfaces configuration from the device (bindings,
/// IR commands, groups, macros, display, aux). Returns false on a transfer
/// error; firmware without control surfaces reads as unsupported.
#[no_mangle]
pub extern "C" fn dspi_cs_fetch(core: *mut FfiCore) -> bool {
    cs_detached(core, "refresh", |io| io.cs_fetch_all().map(|_| serde_json::Value::Null)).is_ok()
}

/// A Control Surfaces device operation without the core's lock: on a copy of
/// the state and the board's handle, put back after unless another board was
/// opened meanwhile. The GUI runs these on a worker, one at a time (macOS
/// reads and writes them off the main thread); the UI's getters never wait
/// on the ~180 round trips of a full read over Wi-Fi or a hub.
fn cs_detached(
    core: *mut FfiCore, kind: &str, f: impl FnOnce(&mut cs::CsIo) -> transport::Result<serde_json::Value>,
) -> transport::Result<serde_json::Value> {
    let (dev, mut copy) = with_core(core, |c| c.dev().map(|d| (d, c.cs.clone())))?;
    let generation = dev.generation();
    let r = f(&mut cs::CsIo { dev: &dev, cs: &mut copy });
    with_core(core, |c| {
        if c.dev().ok().map(|d| d.generation()) != Some(generation) {
            return;
        }
        // What notifications changed meanwhile stays: the IR learn result,
        // and the aux outputs unless this operation read or wrote them
        let learn = c.cs.learn;
        let (aux_state, aux_level) = (c.cs.aux_state, c.cs.aux_level);
        c.cs = copy;
        c.cs.learn = learn;
        if !matches!(kind, "refresh" | "binding" | "auxRead" | "auxState" | "auxLevel") {
            c.cs.aux_state = aux_state;
            c.cs.aux_level = aux_level;
        }
    });
    r
}

/// The control surfaces configuration as JSON (see cs::cs_snapshot).
#[no_mangle]
pub extern "C" fn dspi_cs_snapshot(core: *mut FfiCore, buf: *mut c_char, len: u32) -> u32 {
    let out = with_core(core, |c| c.cs_snapshot());
    copy_text(&out.to_string(), buf, len)
}

/// Perform one control surfaces operation, given as JSON {op, index, ...}.
/// Writes JSON {ok, status, error, ...}.
#[no_mangle]
pub extern "C" fn dspi_cs_apply(core: *mut FfiCore, op: *const c_char, buf: *mut c_char, len: u32) -> u32 {
    let out = match serde_json::from_str::<serde_json::Value>(c_str(op).unwrap_or("")) {
        Ok(v) => {
            let kind = v.get("op").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            // The catalogue needs no device; the IR learn keeps the core's
            // device lock field, so it runs on the core
            let r = match kind.as_str() {
                "catalog" | "learnArm" | "learnCancel" | "learnRead" => with_core(core, |c| c.cs_apply(&v)),
                _ => cs_detached(core, &kind, |io| io.apply(&v)),
            };
            match r {
                Ok(r) => r,
                Err(e) => serde_json::json!({ "ok": false, "error": format!("{e}") }),
            }
        }
        Err(e) => serde_json::json!({ "ok": false, "error": format!("{e}") }),
    };
    copy_text(&out.to_string(), buf, len)
}

/// GPIOs held by live control surface bindings: fills `pins` and `slots`
/// (up to `max` each) and returns how many there are.
#[no_mangle]
pub extern "C" fn dspi_cs_pin_uses(core: *mut FfiCore, pins: *mut u8, slots: *mut u8, max: u32) -> u32 {
    let uses = with_core(core, |c| c.cs_pin_uses());
    if !pins.is_null() && !slots.is_null() {
        for (i, (p, s)) in uses.iter().take(max as usize).enumerate() {
            unsafe {
                *pins.add(i) = *p;
                *slots.add(i) = *s;
            }
        }
    }
    uses.len() as u32
}

// ═══════════════════════════════════════════════════════════════════
// FFI — Pin map (pin availability from the board)
// ═══════════════════════════════════════════════════════════════════

/// A pin view appeared (`on`) or went away. While any is on screen a
/// refresh also sweeps every function's availability.
#[no_mangle]
pub extern "C" fn dspi_pin_map_watch(core: *mut FfiCore, on: bool) {
    with_core(core, |c| c.pin_map.watch(on));
}

/// A Control Surfaces slot editor appeared or went away: a refresh fetches
/// every binding type's availability for the slot.
#[no_mangle]
pub extern "C" fn dspi_pin_map_watch_cs(core: *mut FfiCore, slot: u8, on: bool) {
    with_core(core, |c| c.pin_map.watch_cs(slot, on));
}

/// Re-read the pin map if its generation moved (`force`: whatever the
/// generation says). Returns `PINMAP_CHANGED`, `PINMAP_RETRY_SOON` (a BUSY
/// answer: retry in 250 ms) and `PINMAP_RETRY_LATER` (a lock or timeout:
/// retry in 2 s) bits. From any thread, one at a time.
#[no_mangle]
pub extern "C" fn dspi_pin_map_refresh(core: *mut FfiCore, force: bool) -> u32 {
    let Some(read) = with_core(core, |c| c.pin_map_read(force)) else { return 0 };
    let done = read.run();
    with_core(core, |c| c.adopt_pin_map(done))
}

/// The pin map as JSON {support, unavailableReason, generation, swept, gpios,
/// claims [{gpio, fn, index, active, role, csType, owner, group}], avail and
/// cs {key: {status, flags, inUse, startOk, unassigned, stateBlocked, groups,
/// roles}}}. Returns the length needed.
#[no_mangle]
pub extern "C" fn dspi_pin_map_json(core: *mut FfiCore, buf: *mut c_char, len: u32) -> u32 {
    let out = with_core(core, |c| c.pin_map_json());
    copy_text(&out.to_string(), buf, len)
}

/// Rows for a pin picker as JSON [{pin, enabled, note}] (note null for a
/// free pin). `key` is an availability key ("output:0", "pwm:1", "bck:0",
/// "mck", "spdif:2", "i2s:0", "dac", "adatTx", "adatRx", "uart", "i2c",
/// "cs:<slot>:<type>"); `mode` -1 follows the function's in-use flag, 0 claim,
/// 1 store; `group` -1 = every group; `current` 0xFF = none; `shareable` adds
/// a button's shareable pins. Returns the length needed.
#[no_mangle]
pub extern "C" fn dspi_pin_choices(core: *mut FfiCore, key: *const c_char, mode: i8, function: u8, index: u8, role: u8,
                                   group: i8, current: u8, shareable: bool, buf: *mut c_char, len: u32) -> u32 {
    let key = c_str(key).unwrap_or("");
    let mode = match mode {
        0 => Some(pinmap::PickerMode::Claim),
        1 => Some(pinmap::PickerMode::Store),
        _ => None,
    };
    let rows = with_core(core, |c| {
        c.pin_choices(key, mode, function, index, role as usize, (group >= 0).then_some(group as usize),
                      (current != 0xFF).then_some(current), shareable)
    });
    let out: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|r| serde_json::json!({ "pin": r.pin, "enabled": r.enabled, "note": r.note }))
        .collect();
    copy_text(&serde_json::Value::Array(out).to_string(), buf, len)
}

/// Active owners of `pin` other than `function` at `index` (function 0 =
/// exclude nothing), from the cached claims. False when nobody else holds it.
#[no_mangle]
pub extern "C" fn dspi_pin_owner(core: *mut FfiCore, pin: u8, function: u8, index: u8, buf: *mut c_char, len: u32) -> bool {
    let who = with_core(core, |c| c.pin_owner(pin, (function != 0).then_some((function, index))));
    who.is_some_and(|w| copy_out(&w, buf, len))
}

/// For a function that is off: "GPIO n is held by X. Free it before
/// enabling." when switching it on would be refused. False otherwise.
#[no_mangle]
pub extern "C" fn dspi_pin_start_warning(core: *mut FfiCore, key: *const c_char, function: u8, index: u8, pin: u8,
                                         buf: *mut c_char, len: u32) -> bool {
    let key = c_str(key).unwrap_or("");
    let w = with_core(core, |c| c.pin_start_warning(key, function, index, Some(pin)));
    w.is_some_and(|w| copy_out(&w, buf, len))
}

/// ". Held by X; free it before enabling" for a pin stored on a function
/// that is off while another holds it; empty otherwise.
#[no_mangle]
pub extern "C" fn dspi_pin_stored_note(core: *mut FfiCore, pin: u8, function: u8, index: u8, buf: *mut c_char, len: u32) -> bool {
    let note = with_core(core, |c| c.pin_stored_note(pin, function, index));
    copy_out(&note, buf, len)
}

/// Who holds `pins` ("GPIO n is held by X; ..."), from a fresh claim list,
/// leaving out `function` at `index` (function 0 = nobody). For the message
/// of a start refused on pins. False when nobody else holds them.
#[no_mangle]
pub extern "C" fn dspi_pin_conflict(core: *mut FfiCore, function: u8, index: u8, pins: *const u8, count: u32,
                                    buf: *mut c_char, len: u32) -> bool {
    let pins: Vec<u8> = if pins.is_null() { vec![] } else { unsafe { std::slice::from_raw_parts(pins, count as usize) }.to_vec() };
    let text = with_core(core, |c| c.describe_pin_conflict((function != 0).then_some((function, index)), &pins));
    text.is_some_and(|t| copy_out(&t, buf, len))
}

/// "Pins changed on load: <functions>" when the last restore (boot, preset
/// load, bulk apply) replaced stored pins or switched functions off, from a
/// fresh SYS.PIN_STATE. False when it changed nothing.
#[no_mangle]
pub extern "C" fn dspi_pin_substitutions(core: *mut FfiCore, buf: *mut c_char, len: u32) -> bool {
    let text = with_core(core, |c| c.pin_substitutions());
    text.is_some_and(|t| copy_out(&t, buf, len))
}

/// Boards in BOOTSEL (Raspberry Pi's ROM loader, not DSPi) on the USB bus:
/// fills the RP2040 and RP2350 counts.
#[no_mangle]
pub extern "C" fn dspi_bootloader_counts(rp2040: *mut u32, rp2350: *mut u32) {
    let (mut a, mut b) = (0u32, 0u32);
    if let Ok(list) = rusb::devices() {
        for d in list.iter() {
            if let Ok(desc) = d.device_descriptor() {
                if desc.vendor_id() == 0x2E8A {
                    match desc.product_id() {
                        0x0003 => a += 1,
                        0x000F => b += 1,
                        _ => {}
                    }
                }
            }
        }
    }
    unsafe {
        if !rp2040.is_null() { *rp2040 = a; }
        if !rp2350.is_null() { *rp2350 = b; }
    }
}

/// The live state now matches the active preset (after connecting, loading
/// a preset, saving to the active slot or reverting).
#[no_mangle]
pub extern "C" fn dspi_capture_baseline(core: *mut FfiCore) {
    with_core(core, |c| c.capture_baseline());
}

/// Whether the live sound differs from the active preset, by the device's
/// own word where it gives one.
#[no_mangle]
pub extern "C" fn dspi_preset_dirty(core: *mut FfiCore) -> bool {
    let dirty = with_core(core, |c| if c.saving.supported { c.sound_changed() } else { !c.preset_changes().is_empty() });
    clean_bool(dirty)
}

/// rustc 1.99.0 (fixed in 1.99.1) returns a bool that is the tested low bit of
/// a value over the C ABI without clearing the rest: C++ gets the whole byte
/// and takes any bit for true. For the functions where that happens.
#[inline(always)]
pub(crate) fn clean_bool(b: bool) -> bool {
    std::hint::black_box(b)
}

/// What differs from the active preset, as a JSON array of sentences.
#[no_mangle]
pub extern "C" fn dspi_preset_changes(core: *mut FfiCore, buf: *mut c_char, len: u32) -> u32 {
    let lines = with_core(core, |c| c.preset_changes());
    copy_text(&serde_json::Value::from(lines).to_string(), buf, len)
}

// Re-export constants that C consumers need
pub use protocol::{FLASH_ERR_WRITE, FLASH_OK, FW_BETA_EARLY, PIN_CONFIG_SUCCESS, PRESET_OK};
pub use notify::{
    NOTIFY_CS_AUX, NOTIFY_CURVES, NOTIFY_INPUT_FORMAT, NOTIFY_IR_LEARN, NOTIFY_PRESET, NOTIFY_REFRESHED, NOTIFY_SIGGEN,
    NOTIFY_STATE,
};
pub use stats::{
    STAT_CLOCK_HZ, STAT_CORE_MV, STAT_PDM_DMA_OVERRUNS, STAT_PDM_DMA_UNDERRUNS, STAT_PDM_RING_OVERRUNS,
    STAT_PDM_RING_UNDERRUNS, STAT_SAMPLE_RATE, STAT_SPDIF_OVERRUNS, STAT_SPDIF_UNDERRUNS, STAT_STARVATION_FIRST,
    STAT_STARVATION_TOTAL, STAT_TEMPERATURE, STAT_USB_RING_OVERRUNS,
};
pub use siggen::{SIGGEN_CTL_START, SIGGEN_CTL_STOP, SIGGEN_CTL_STOP_NOW, SIGGEN_FLAG_DECORR, SIGGEN_FLAG_RAW, SIGGEN_FLAG_WALK, SIGGEN_TYPE_COUNT};
pub use rta::{RTA_FLOOR_DB, RTA_MAX_BANDS, RTA_MAX_BINS, RTA_MAX_CHANNELS, RTA_TAP_INPUT, RTA_TAP_OUTPUT};

#[cfg(test)]
mod ffi_lock_tests {
    use super::*;
    use crate::transport::mock::MockTransport;
    use crate::transport::{Dir, TransportCaps};
    use std::time::{Duration, Instant};

    /// A board behind a hub or on Wi-Fi is read without the core's lock:
    /// the UI's getters answer at once while its slow reads go on, and the
    /// state read is swapped in at the end (review m8).
    #[test]
    fn a_remote_state_load_leaves_the_core_free() {
        let t = MockTransport::new(|r| {
            if r.dir == Dir::Get && r.id() == crate::registry::vc::SYS::PLATFORM.id {
                return Ok(vec![1, 1, 0x16, 9, 1, 7, 3]);
            }
            // Every read is slow, as over a poor link
            std::thread::sleep(Duration::from_millis(15));
            Ok(vec![0; r.w_length as usize])
        });
        *t.caps.lock().unwrap() = TransportCaps { is_remote: true, ..TransportCaps::default() };
        *t.bulk.lock().unwrap() = crate::protocol::tests::v42_image();
        let core = dspi_core_new();
        with_core(core, |c| c.device_manager.attach_remote(t.clone(), "TESTSERIAL"));
        let addr = core as usize;
        let worker = std::thread::spawn(move || dspi_fetch_all(addr as *mut FfiCore));
        std::thread::sleep(Duration::from_millis(50));
        let mut slowest = Duration::ZERO;
        while !worker.is_finished() {
            let start = Instant::now();
            let _ = dspi_is_connected(core);
            slowest = slowest.max(start.elapsed());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(worker.join().unwrap(), "the load read the board");
        assert!(slowest < Duration::from_millis(50), "a getter waited {slowest:?}");
        assert_eq!(with_core(core, |c| c.state.compat), crate::state::COMPAT_OK);
        dspi_core_free(core);
    }

    /// Picking a board on a hub or over Wi-Fi forgets the last one as picking
    /// one on USB does: its pin map, S/PDIF input limit and unsaved changes
    /// were kept, and passed for the new board's.
    #[test]
    fn a_remote_pick_forgets_the_last_board() {
        let core = dspi_core_new();
        with_core(core, |c| {
            c.pin_map.spdif_limit = Some(1);
            c.pin_map.snapshot.support = pinmap::PinSupport::Supported;
            c.saving.supported = true;
            c.saving.flags = 1;
            c.automatic_groups.push("the volume");
            c.own_load_refreshed = Some(Instant::now());
            let epoch = c.state_epoch;
            link::client_ffi::reset_state(c);
            assert_eq!(c.pin_spdif_limit(), 4);
            assert!(c.pin_map.snapshot == Default::default());
            assert!(!c.sound_changed() && c.automatic_changes_text().is_empty());
            assert!(c.own_load_refreshed.is_none());
            assert_eq!(c.state_epoch, epoch + 1);
        });
        dspi_core_free(core);
    }

    /// A text cut to the caller's buffer ends on a whole character.
    #[test]
    fn a_cut_text_keeps_whole_characters() {
        let mut buf = [0x55 as c_char; 6];
        assert!(copy_out("GPIO\u{2026}", buf.as_mut_ptr(), 6));
        assert_eq!(c_str(buf.as_ptr()), Some("GPIO"));
        assert!(copy_out("ab", buf.as_mut_ptr(), 6));
        assert_eq!(c_str(buf.as_ptr()), Some("ab"));
        assert!(!copy_out("ab", std::ptr::null_mut(), 6) && !copy_out("ab", buf.as_mut_ptr(), 0));
    }

    /// The byte C++ gets: a waiting save (0x0a) is not an unsaved preset.
    #[test]
    fn preset_dirty_is_a_clean_bool_for_cpp() {
        let dirty: extern "C" fn(*mut FfiCore) -> bool = dspi_preset_dirty;
        // As C++ calls it, which looks at the whole byte
        let raw: extern "C" fn(*mut FfiCore) -> u8 = unsafe { std::mem::transmute(std::hint::black_box(dirty)) };
        let core = dspi_core_new();
        for (flags, want) in [(0u16, 0u8), (0x0a, 0), (0x400, 0), (1, 1), (0x0b, 1)] {
            with_core(core, |c| {
                c.saving.supported = true;
                c.saving.flags = flags;
            });
            assert_eq!(raw(core), want, "flags {flags:#x}");
        }
        dspi_core_free(core);
    }
}
