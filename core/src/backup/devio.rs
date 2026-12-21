//! What the backup asks of the device, with the waits the Windows Console's
//! view model does for it (`MainViewModel.Backup.cs`): preset operations that
//! return once the device and the core state agree, the directory polls,
//! the link lock lease, cancellation and progress.
//!
//! Windows waits on notifications (BULK_INVALIDATED, the input source
//! switch). Here the GUI drains the notification queue, so the waits read
//! the notification monitor log instead, which records every packet as it
//! arrives whoever drains the queue.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::link::client::lock::{self, DeviceLockGuard};
use crate::link::client::notices::lock_text;
use crate::protocol::*;
use crate::registry::{vc, VendorCommand};
use crate::transport::{Device, DeviceError, LegacyStatusFamily, LinkKind, Transport, VcStatus};
use crate::types::{PresetDirectory, CHANNEL_NAME_LEN};

use super::plan::Timing;
use super::radio_plan::Link;
use super::{Cancel, CoreAccess, Progress};

pub const SLOT_COUNT: usize = 10;

/// Why a run stopped early.
#[derive(Debug, Clone, PartialEq)]
pub enum Stop {
    Cancelled,
    /// A message already worded for the user (Windows `Describe` passes these
    /// through).
    Io(String),
}

pub type R<T> = Result<T, Stop>;

pub fn describe(e: &DeviceError) -> String {
    match e {
        DeviceError::NotConnected => "The device disconnected.".into(),
        other => format!("an unexpected error occurred ({other})"),
    }
}

impl From<DeviceError> for Stop {
    fn from(e: DeviceError) -> Self {
        Stop::Io(describe(&e))
    }
}

impl Stop {
    pub fn message(&self) -> String {
        match self {
            Stop::Cancelled => "The operation was cancelled.".into(),
            Stop::Io(m) => m.clone(),
        }
    }
}

/// The link lock, renewed before a hub's 60 s limit (Windows `LockLease`).
pub struct Lease {
    transport: Arc<dyn Transport>,
    reason: &'static str,
    guard: Option<DeviceLockGuard>,
    since: Instant,
    renew_after: Duration,
}

pub const LOCK_TIMEOUT: Duration = Duration::from_secs(60);

impl Lease {
    pub fn acquire(transport: Arc<dyn Transport>, reason: &'static str, renew_after: Duration) -> Option<Lease> {
        let guard = lock::acquire(&transport, reason, LOCK_TIMEOUT)?;
        Some(Lease { transport, reason, guard: Some(guard), since: Instant::now(), renew_after })
    }

    pub fn renew_if_due(&mut self) -> R<()> {
        if self.guard.is_none() || self.since.elapsed() < self.renew_after {
            return Ok(());
        }
        // The holder's own acquire only extends the lock, and one release
        // clears it: take it again first, then forget the old guard without
        // releasing, so no other console gets in between (Windows releases
        // first; this closes that gap).
        let again = lock::acquire(&self.transport, self.reason, LOCK_TIMEOUT);
        self.since = Instant::now();
        match again {
            Some(g) => std::mem::forget(self.guard.replace(g)),
            None => self.guard = None,
        }
        if self.guard.is_none() {
            return Err(Stop::Io(format!("{}; another console took the device part way through.", lock::refusal_message())));
        }
        Ok(())
    }
}

/// `LinkLockNotice.RetryHint`: nothing to retry when this console only views the device.
pub fn retry_hint() -> &'static str {
    if lock::refusal_message() == lock_text::DENIED { "" } else { "; try again in a moment" }
}

pub fn lock_refused_message(action: &str) -> String {
    format!("Could not {action} the device: {}{}.", lock::refusal_message(), retry_hint())
}

/// One run: the core, its timing, the cancel flag, progress and the lock.
pub struct Ctx<'a, A: CoreAccess> {
    pub a: &'a A,
    pub timing: Timing,
    pub network: bool,
    /// USB, a hub or Wi-Fi: which radio and control-interface writes may go.
    pub link: Link,
    pub cancel: &'a Cancel,
    pub progress: &'a Progress,
    pub lease: Option<Lease>,
}

impl<'a, A: CoreAccess> Ctx<'a, A> {
    pub fn new(a: &'a A, cancel: &'a Cancel, progress: &'a Progress) -> Self {
        let caps = a.with(|c| c.device_manager.transport().map(|t| t.caps())).unwrap_or_default();
        let network = caps.is_remote;
        let link = match caps.link {
            LinkKind::Usb if network => Link::Hub,
            LinkKind::Usb => Link::Usb,
            LinkKind::Hub => Link::Hub,
            LinkKind::Wifi => Link::Wifi,
        };
        Ctx { a, timing: if network { Timing::NETWORK } else { Timing::USB }, network, link, cancel, progress, lease: None }
    }

    pub fn report(&self, fraction: f64, status: impl Into<String>) {
        self.progress.report(fraction, status);
    }

    pub fn check(&self) -> R<()> {
        if self.cancel.is_cancelled() { Err(Stop::Cancelled) } else { Ok(()) }
    }

    /// A pause the user can cut short.
    pub fn sleep(&self, d: Duration) -> R<()> {
        let end = Instant::now() + d;
        loop {
            self.check()?;
            let now = Instant::now();
            if now >= end {
                return Ok(());
            }
            thread::sleep((end - now).min(Duration::from_millis(20)));
        }
    }

    /// A pause that runs to its end (the put-back, which a cancel must not cut).
    pub fn sleep_or_cancel(&self, d: Duration, cancellable: bool) -> R<()> {
        if cancellable {
            self.sleep(d)
        } else {
            thread::sleep(d);
            Ok(())
        }
    }

    pub fn poll_interval(&self) -> Duration {
        Duration::from_millis(if self.network { 100 } else { 25 })
    }

    /// Apply a preset document within the run's lock (Windows
    /// `PresetFileService.ApplyLockedAsync`): `import_preset` would take the
    /// lock again and release it at its end, letting another console in
    /// between this run's writes. Refused (no lease and the lock taken
    /// elsewhere) is a failure, not an empty report.
    pub fn import(&self, doc: &serde_json::Value, options: u32) -> R<crate::presetfile::ImportReport> {
        let held = self.lease.is_some();
        let r = self.a.with(|c| if held { c.import_preset_unlocked(doc, options) } else { c.import_preset(doc, options) })?;
        if r.locked_out {
            return Err(Stop::Io(lock_refused_message("apply a configuration to")));
        }
        Ok(r)
    }

    /// STORE.OUTPUT_CONFIG_SAVE within the run's lock.
    pub fn save_output_config(&self) -> crate::transport::Result<u8> {
        let held = self.lease.is_some();
        self.a.with(|c| if held { c.save_output_config_unlocked() } else { c.save_output_config() })
    }

    pub fn keep_lock(&mut self) -> R<()> {
        match &mut self.lease {
            Some(l) => l.renew_if_due(),
            None => Ok(()),
        }
    }

    pub fn connected(&self) -> bool {
        self.a.with(|c| c.device_manager.device().is_some())
    }

    pub fn ensure_connected(&self) -> R<()> {
        if self.connected() { Ok(()) } else { Err(Stop::Io("The device disconnected.".into())) }
    }

    pub fn disconnected_or(&self, message: &str) -> String {
        if self.connected() { message.into() } else { "The device disconnected.".into() }
    }

    /// The command handle, for device I/O done without the core lock.
    pub fn dev(&self) -> R<Device> {
        self.a.with(|c| c.dev()).map_err(|_| Stop::Io("The device disconnected.".into()))
    }

    /// The board has the command in that direction (the registry's answer
    /// when the board sent no command bitmap), as Windows `Implements`.
    pub fn implements(&self, cmd: &VendorCommand, get: bool) -> bool {
        let Ok(dev) = self.dev() else { return false };
        let known = if get { dev.implements(cmd) } else { dev.implements_set(cmd) };
        known.unwrap_or(if get { cmd.get } else { cmd.set })
    }

    pub fn read(&self, cmd: &VendorCommand, value: u16, len: u16) -> Option<Vec<u8>> {
        self.dev().ok()?.get_len(cmd, value, len).ok()
    }

    /// A SET that waits for the device's verdict (Windows `SetAndWait`).
    pub fn set(&self, cmd: &VendorCommand, value: u16, data: &[u8]) -> VcStatus {
        match self.dev() {
            Ok(d) => d.set(cmd, value, data, true),
            Err(_) => VcStatus::NoDevice,
        }
    }

    pub fn directory(&self) -> Option<PresetDirectory> {
        self.a.with(|c| c.get_preset_directory().ok())
    }

    /// Poll the preset directory until `done` holds. Flash writes are
    /// deferred to the device's main loop; the directory is where they show.
    pub fn wait_directory(&self, done: impl Fn(&PresetDirectory) -> bool, timeout: Duration, cancellable: bool) -> R<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            self.ensure_connected()?;
            if self.directory().is_some_and(|d| done(&d)) {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            self.sleep_or_cancel(self.poll_interval(), cancellable)?;
        }
    }

    // ── Notifications, as the monitor log saw them ──

    /// The newest notification so far; later ones are looked for after it.
    pub fn notify_mark(&self) -> u64 {
        let hub = self.a.with(|c| c.device_manager.notify_hub());
        hub.monitor.read_after(u64::MAX, |_| {})
    }

    /// Whether a notification after `mark` matches; moves `mark` on.
    fn notified(&self, mark: &mut u64, matches: &dyn Fn(&str) -> bool) -> bool {
        let hub = self.a.with(|c| c.device_manager.notify_hub());
        let mut seen = false;
        *mark = hub.monitor.read_after(*mark, |e| seen |= matches(&e.text));
        seen
    }

    /// Wait for a notification after `mark`; false when the time ran out.
    pub fn wait_notified(&self, mark: &mut u64, matches: &dyn Fn(&str) -> bool, timeout: Duration, cancellable: bool) -> R<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.notified(mark, matches) {
                return Ok(true);
            }
            self.ensure_connected()?;
            if Instant::now() >= deadline {
                return Ok(false);
            }
            self.sleep_or_cancel(Duration::from_millis(10), cancellable)?;
        }
    }

    /// Re-read the bulk state until the device lets it be read (it answers
    /// BULK_LOCKED while it applies one).
    fn refresh_until(&self, deadline: Instant, what: &str, cancellable: bool) -> R<()> {
        loop {
            let r = self.a.with(|c| c.refresh_params());
            match r {
                Ok(()) => return Ok(()),
                Err(DeviceError::NotConnected) => return Err(Stop::Io("The device disconnected.".into())),
                Err(_) if Instant::now() < deadline => self.sleep_or_cancel(Duration::from_millis(50), cancellable)?,
                Err(_) => return Err(Stop::Io(format!("The device's settings could not be read back after {what}."))),
            }
        }
    }

    /// The live input source as the device reports it, into the state.
    pub fn read_input_source(&self) -> Option<u8> {
        let s = self.read(&vc::INPUT::SOURCE, 0, 1)?.first().copied()?;
        self.a.with(|c| c.state.input_source = s);
        Some(s)
    }

    fn wait_for_source(&self, source: u8, timeout: Duration, cancellable: bool) -> R<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.read_input_source() == Some(source) {
                return Ok(true);
            }
            self.ensure_connected()?;
            if Instant::now() >= deadline {
                return Ok(false);
            }
            self.sleep_or_cancel(Duration::from_millis(if self.network { 250 } else { 100 }), cancellable)?;
        }
    }

    // ── Preset operations that wait ──

    fn preset_action(&self, cmd: &VendorCommand, slot: u8, family: LegacyStatusFamily) -> R<u8> {
        // The action waits on the device (a deferred load or save): with the
        // core's lock released, so the UI's getters are not held up
        let dev = self.a.with(|c| {
            c.flush_band_writes();
            c.dev()
        });
        let r = dev.map(|d| d.legacy_action(cmd, slot as u16, &[], family, &[]));
        match r {
            Err(_) => Err(Stop::Io("The device is not connected.".into())),
            Ok(Ok(status)) => Ok(status),
            Ok(Err(DeviceError::NotConnected)) => Err(Stop::Io("The device disconnected.".into())),
            Ok(Err(_)) => Ok(0xFF),
        }
    }

    /// Load a slot and return once the core shows it in full: the device's
    /// BULK_INVALIDATED(PRESET), the re-read, then up to `source_settle` for
    /// the input source switch a load may make after it
    /// (`LoadPresetSettledAsync`). Returns the device's PRESET_* status.
    pub fn load_settled(&self, slot: usize, timeout: Duration, source_settle: Duration, cancellable: bool) -> R<u8> {
        if !self.connected() {
            return Err(Stop::Io("The device is not connected.".into()));
        }
        let what = format!("loading preset {}", slot + 1);
        let mut mark = self.notify_mark();
        let started = Instant::now();
        let status = self.preset_action(&vc::STORE::PRESET_LOAD, slot as u8, LegacyStatusFamily::Preset)?;
        if status != PRESET_OK {
            return Ok(status);
        }
        self.a.with(|c| c.state.active_preset_slot = slot as u8);
        let bulk = |t: &str| t.contains("v2.BulkInvalidated") && t.contains("source=PRESET");
        // Once the device took the load, the wait and re-read run to their end
        // even when cancelled, so the core never shows a half-loaded preset;
        // a cancel cuts only the source settle after.
        if !self.wait_notified(&mut mark, &bulk, timeout, false)? {
            // No notification seen (the reader may be down): the directory's
            // active slot moves in the same main-loop pass as the apply.
            let landed = self.directory().is_some_and(|d| d.last_active as usize == slot);
            if !landed {
                return Err(Stop::Io(format!(
                    "The device did not confirm {what} within {} seconds.",
                    timeout.as_secs_f64().round()
                )));
            }
            log::warn!("Preset {} load: no BULK_INVALIDATED seen; the directory shows it active", slot + 1);
        }
        self.refresh_until(started + timeout, &what, false)?;
        self.a.with(|c| {
            c.state.active_preset_slot = slot as u8;
            c.capture_baseline();
        });
        if source_settle > Duration::ZERO {
            let switched = |t: &str| t.contains("input_config.input_source");
            self.wait_notified(&mut mark, &switched, source_settle, cancellable)?;
            self.read_input_source();
        }
        Ok(status)
    }

    /// STORE.FACTORY_RESET (no flash write, stored presets kept), returning
    /// once the core shows the defaults; then up to `source_settle` for the
    /// switch to USB it queues (`FactoryResetSettledAsync`). A FLASH_* status.
    pub fn factory_reset_settled(&self, timeout: Duration, source_settle: Duration, cancellable: bool) -> R<u8> {
        if !self.connected() {
            return Err(Stop::Io("The device is not connected.".into()));
        }
        let what = "the reset to factory settings";
        let mut mark = self.notify_mark();
        let started = Instant::now();
        let status = self.preset_action(&vc::STORE::FACTORY_RESET, 0, LegacyStatusFamily::Flash)?;
        if status != FLASH_OK {
            return Ok(status);
        }
        let bulk = |t: &str| t.contains("v2.BulkInvalidated") && t.contains("source=FACTORY");
        if !self.wait_notified(&mut mark, &bulk, timeout, cancellable)? {
            return Err(Stop::Io(format!(
                "The device did not confirm {what} within {} seconds.",
                timeout.as_secs_f64().round()
            )));
        }
        self.refresh_until(started + timeout, what, cancellable)?;
        self.a.with(|c| {
            // Outside the bulk image; the reset may have changed them.
            let _ = c.fetch_dac_mute();
            let _ = c.fetch_decode_config();
            c.capture_baseline();
        });
        if self.a.with(|c| c.state.input_source) != INPUT_SOURCE_USB {
            self.wait_for_source(INPUT_SOURCE_USB, source_settle, cancellable)?;
        }
        Ok(status)
    }

    /// Delete a slot and return once the directory shows it empty; when it
    /// was the active slot the device also resets its live state, which is
    /// read back then (`DeletePresetSettledAsync`).
    pub fn delete_settled(&self, slot: usize, timeout: Duration, source_settle: Duration, cancellable: bool) -> R<u8> {
        if !self.connected() {
            return Err(Stop::Io("The device is not connected.".into()));
        }
        let was_active = self.directory().is_some_and(|d| d.last_active as usize == slot);
        let status = self.preset_action(&vc::STORE::PRESET_DELETE, slot as u8, LegacyStatusFamily::Preset)?;
        if status != PRESET_OK {
            return Ok(status);
        }
        let bit = 1u16 << slot;
        if !self.wait_directory(|d| d.occupied_mask & bit == 0, timeout, cancellable)? {
            return Err(Stop::Io(format!("The device did not confirm removing preset {}.", slot + 1)));
        }
        self.a.with(|c| {
            c.state.preset_occupied &= !bit;
            c.state.preset_names[slot] = [0u8; CHANNEL_NAME_LEN];
        });
        if was_active {
            let fetched = self.a.with(|c| {
                let r = c.refresh_params();
                c.capture_baseline();
                r
            });
            if let Err(e) = fetched {
                return Err(match e {
                    DeviceError::NotConnected => Stop::Io("The device disconnected.".into()),
                    _ => Stop::Io(format!("The device's settings could not be read back after removing preset {}.", slot + 1)),
                });
            }
            if self.a.with(|c| c.state.input_source) != INPUT_SOURCE_USB {
                self.wait_for_source(INPUT_SOURCE_USB, source_settle, cancellable)?;
            }
        }
        Ok(status)
    }

    /// Name a slot and save the live state to it, returning once the
    /// directory shows the save (the slot occupied and active), then the name
    /// read back (`SavePresetSettledAsync`). (status, name stored).
    pub fn save_settled(&self, slot: usize, name: Option<&str>, timeout: Duration) -> R<(u8, bool)> {
        if !self.connected() {
            return Err(Stop::Io("The device is not connected.".into()));
        }
        let stored = super::cs_wire::fit_name(name.unwrap_or(""));
        let name_sent = self.a.with(|c| c.set_preset_name(slot as u8, &stored).is_ok());
        let status = self.preset_action(&vc::STORE::PRESET_SAVE, slot as u8, LegacyStatusFamily::Preset)?;
        if status != PRESET_OK {
            return Ok((status, false));
        }
        let bit = 1u16 << slot;
        if !self.wait_directory(|d| d.occupied_mask & bit != 0 && d.last_active as usize == slot, timeout, true)? {
            return Err(Stop::Io(format!("The device did not confirm saving preset {}.", slot + 1)));
        }
        let name_stored = name_sent && self.wait_preset_name(slot, &stored, timeout)?;
        self.a.with(|c| {
            c.state.preset_occupied |= bit;
            c.state.active_preset_slot = slot as u8;
            if !name_stored {
                c.fetch_preset_name_internal(slot as u8);
            }
            c.capture_baseline();
        });
        Ok((status, name_stored))
    }

    fn wait_preset_name(&self, slot: usize, name: &str, timeout: Duration) -> R<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.a.with(|c| c.get_preset_name(slot as u8)).ok().as_deref() == Some(name) {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            self.sleep(self.poll_interval())?;
        }
    }

    /// The names of occupied slots ("" for an unnamed one or a failed read).
    pub fn preset_name(&self, slot: usize) -> String {
        self.a.with(|c| c.get_preset_name(slot as u8)).unwrap_or_default()
    }

    // ── Device-global values ──

    /// The live master volume, written and waited for, so a save right after
    /// stores it (`SetMasterVolumeNowAsync`; 0.1 dB, −128 mutes).
    pub fn set_master_volume_now(&self, db: f32) -> bool {
        let send = master_volume_wire_value(db);
        let ok = self.set(&vc::ROUTE::MASTER_VOLUME, 0, &send.to_le_bytes()) == VcStatus::Ok;
        if ok {
            self.a.with(|c| c.state.master_volume_db = send);
        }
        ok
    }

    pub fn saved_master_volume(&self) -> Option<f32> {
        let d = self.read(&vc::ROUTE::MASTER_VOLUME_SAVED, 0, 4)?;
        (d.len() >= 4).then(|| f32::from_le_bytes([d[0], d[1], d[2], d[3]]))
    }

    /// MASTER_VOLUME_SAVE, confirmed by reading the saved value back.
    pub fn save_master_volume_settled(&self, expected: f32, timeout: Duration) -> R<bool> {
        let status = self.a.with(|c| c.save_master_volume());
        if !matches!(status, Ok(PRESET_OK)) {
            return Ok(false);
        }
        let deadline = Instant::now() + timeout;
        loop {
            if self.saved_master_volume().is_some_and(|s| (s - expected).abs() < 0.06) {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            self.sleep(self.poll_interval())?;
        }
    }

    pub fn read_user_mute(&self) -> Option<bool> {
        if !self.implements(&vc::ROUTE::USER_MUTE, true) {
            return None;
        }
        self.read(&vc::ROUTE::USER_MUTE, 0, 1)?.first().map(|&b| b != 0)
    }

    /// Put the user mute back as it was; the problem in words, or None.
    pub fn restore_user_mute(&self, wanted: Option<bool>) -> Option<String> {
        let mute = wanted?;
        if !self.connected() {
            return None;
        }
        if self.read_user_mute() == Some(mute) {
            return None;
        }
        if self.set(&vc::ROUTE::USER_MUTE, 0, &[mute as u8]) == VcStatus::Ok {
            self.a.with(|c| c.state.user_mute = mute);
            return None;
        }
        Some(if mute {
            "The device was muted before this ran, and could not be muted again.".into()
        } else {
            "The device was not muted before this ran, and could not be unmuted again.".into()
        })
    }

    /// Let the writes already made reach the device before the next step
    /// depends on them (`QuiesceAsync`).
    pub fn quiesce(&self, settle: Duration, cancellable: bool) -> R<()> {
        self.a.with(|c| c.flush_band_writes());
        self.sleep_or_cancel(settle, cancellable)?;
        self.a.with(|c| c.flush_band_writes());
        let _ = self.directory();
        Ok(())
    }
}

/// The value the device stores for a master volume (−128 mutes; 0.1 dB).
pub fn master_volume_wire_value(db: f32) -> f32 {
    if db <= -127.5 { -128.0 } else { (db * 10.0).round_ties_even() / 10.0 }
}
