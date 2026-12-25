//! How the device stores its settings (STORE.SAVE_* and friends). The device
//! saves by itself; this shows what it is doing and holds the few settings
//! that belong to saving. Wire layouts: the firmware's save_policy.h and
//! NOTIFY_EVT_SAVE_STATE in notify.h; behaviour: the macOS Console's
//! `DeviceSaving.swift`.
//!
//! The snapshot is kept apart from `DspState`: a countdown changes twice a
//! second and must not make the app re-evaluate everything.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::protocol::read_u16_le;
use crate::registry::{vc, VendorCommand};
use crate::transport::{Device, DeviceError, Result, VcStatus};
use crate::DspiCore;

// STORE.SAVE_STATE flags
/// The live sound differs from the active preset.
pub const SAVE_SOUND_CHANGED: u16 = 0x0001;
pub const SAVE_DEVICE_PENDING: u16 = 0x0002;
/// A remembered value such as the volume waits to be stored.
pub const SAVE_VALUE_PENDING: u16 = 0x0004;
pub const SAVE_WAITS_FOR_SILENCE: u16 = 0x0008;
pub const SAVE_HELD: u16 = 0x0010;
pub const SAVE_WRITE_FAILED: u16 = 0x0020;
pub const SAVE_ROLLED_BACK: u16 = 0x0040;
pub const SAVE_LIST_REBUILT: u16 = 0x0080;
pub const SAVE_TEMPORARY: u16 = 0x0100;
/// An automation changed the sound since it was last saved.
pub const SAVE_SOUND_AUTOMATIC: u16 = 0x0200;
/// The active preset has wiring of its own, and it is in use.
pub const SAVE_PRESET_WIRING: u16 = 0x0400;
/// `SavingState.seconds` while the device waits for the audio to stop.
pub const SAVE_AT_SILENCE: u8 = 0xFF;

// `SavingState.status`
/// No device, or one that does not report it.
pub const SAVE_STATUS_NONE: u8 = 0;
pub const SAVE_STATUS_SAVED: u8 = 1;
/// Saving in `seconds`.
pub const SAVE_STATUS_SAVING: u8 = 2;
pub const SAVE_STATUS_AT_SILENCE: u8 = 3;
/// Only a volume waits for silence.
pub const SAVE_STATUS_VOLUME_AT_SILENCE: u8 = 4;
pub const SAVE_STATUS_HELD: u8 = 5;
pub const SAVE_STATUS_FAILED: u8 = 6;

// `SavingState.temporary_other`
pub const TEMPORARY_LATENCY: u8 = 1;
pub const TEMPORARY_LG_SOUND_SYNC: u8 = 2;
pub const TEMPORARY_AUTOMATIC_RUNS: u8 = 4;

// `SavingState.undo_kind`
pub const PRESET_UNDO_NONE: u8 = 0;
pub const PRESET_UNDO_SAVE: u8 = 1;
pub const PRESET_UNDO_CLEAR: u8 = 2;

// `DspiCore::undo_preset`
pub const UNDO_DONE: u8 = 0;
/// Another preset was saved or cleared meanwhile; nothing was undone.
pub const UNDO_SUPERSEDED: u8 = 1;
pub const UNDO_FAILED: u8 = 2;

// STORE.ERASE parts
pub const ERASE_PRESETS: u8 = 1;
pub const ERASE_SETTINGS: u8 = 2;
pub const ERASE_WIRELESS: u8 = 4;
const ERASE_KEY: [u8; 4] = [0x53, 0x41, 0x52, 0x45];

pub const SAVE_POLICY_DELAY: u8 = 0;
pub const SAVE_POLICY_AT_SILENCE: u8 = 1;

const SAVE_STATE_LEN: usize = 16;

/// What the device is doing with its settings, read with `dspi_saving_get`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SavingState {
    /// STORE.SAVE_STATE answered.
    pub supported: bool,
    /// `SAVE_*` bits.
    pub flags: u16,
    /// `PRESET_*` code of the last write, 0 when it worked.
    pub last_result: u8,
    /// Until the save, or `SAVE_AT_SILENCE`.
    pub seconds: u8,
    /// `SAVE_STATUS_*`.
    pub status: u8,
    /// `SAVE_POLICY_*` and its delay, 1..60 s.
    pub policy_mode: u8,
    pub policy_seconds: u8,
    /// Device settings a control or an automation changed until the next
    /// restart: limiters of these outputs, and `TEMPORARY_*`.
    pub temporary_limiters: u16,
    pub temporary_other: u8,
    pub temporary_by_automation: bool,
    /// `PRESET_UNDO_*`: the last save or clear the device can take back.
    pub undo_kind: u8,
    pub undo_slot: u8,
    /// The unsaved changes include some from before this app connected, which
    /// `preset_changes` cannot list.
    pub changes_predate: bool,
    /// SYS.LED: 0 blink, 1 solid, 2 off; 0xFF not supported.
    pub led_mode: u8,
}

/// One STORE.SAVE_STATE reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SaveReading {
    pub flags: u16,
    pub last_result: u8,
    pub seconds: u8,
    /// Saves since the device started.
    pub saves: u32,
    /// An accepted preset request has not run yet.
    pub list_pending: bool,
}

impl SaveReading {
    pub(crate) fn from_reply(d: &[u8]) -> Option<Self> {
        (d.len() >= SAVE_STATE_LEN).then(|| SaveReading {
            flags: read_u16_le(d, 0),
            last_result: d[2],
            seconds: d[3],
            saves: u32::from_le_bytes([d[4], d[5], d[6], d[7]]),
            list_pending: d[8] & 0x02 != 0,
        })
    }

    /// NOTIFY_EVT_SAVE_STATE: flags at 4, seconds at 6, last result at 7.
    pub(crate) fn from_notification(p: &[u8]) -> Option<Self> {
        (p.len() >= 8 && p[0] == 2 && p[1] == crate::notify::EVT_SAVE_STATE)
            .then(|| SaveReading { flags: read_u16_le(p, 4), last_result: p[7], seconds: p[6], saves: 0, list_pending: false })
    }

    pub(crate) fn has(&self, flags: u16) -> bool {
        self.flags & flags != 0
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.has(SAVE_DEVICE_PENDING | SAVE_VALUE_PENDING)
    }

    /// The most important thing to say.
    pub(crate) fn status(&self) -> u8 {
        if self.has(SAVE_WRITE_FAILED) {
            SAVE_STATUS_FAILED
        } else if self.has(SAVE_HELD) {
            SAVE_STATUS_HELD
        } else if !self.is_pending() {
            SAVE_STATUS_SAVED
        } else if self.seconds != SAVE_AT_SILENCE {
            SAVE_STATUS_SAVING
        } else if self.has(SAVE_DEVICE_PENDING) {
            SAVE_STATUS_AT_SILENCE
        } else {
            SAVE_STATUS_VOLUME_AT_SILENCE
        }
    }
}

pub(crate) fn read_save_state(dev: &Device) -> Option<SaveReading> {
    if dev.implements(&vc::STORE::SAVE_STATE) == Some(false) {
        return None;
    }
    SaveReading::from_reply(&dev.get(&vc::STORE::SAVE_STATE, 0).ok()?)
}

/// Polls every 20 ms until `done`; None after `timeout`.
pub(crate) fn wait_for_save_state(dev: &Device, timeout: Duration, done: impl Fn(&SaveReading) -> bool) -> Option<SaveReading> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
        if let Some(now) = read_save_state(dev).filter(&done) {
            return Some(now);
        }
    }
    None
}

/// Groups of bulk offsets for "An automation changed ...".
const GROUPS: [(usize, &str); 18] = {
    use crate::protocol::*;
    [
        (OFF_BYPASS, "EQ bypass"), (OFF_LOUDNESS, "loudness"), (OFF_CROSSFEED, "crossfeed"), (OFF_CROSSPOINTS, "the mixer"),
        (OFF_OUTPUTS, "output levels"), (OFF_DELAYS, "delays"), (OFF_PREAMP, "input levels"), (OFF_EQ, "filters"),
        (OFF_CROSSOVER, "crossovers"), (OFF_CHANNEL_NAMES, "channel names"), (OFF_LEVELLER, "the volume leveller"),
        (OFF_PSYBASS, "psychoacoustic bass"), (OFF_SUBHARM, "the subharmonic synthesizer"), (OFF_TUBE, "the tube preamp"),
        (OFF_SPATIAL, "the spatializer"), (OFF_UPMIX, "the upmixer"), (OFF_LINKS, "channel links"), (OFF_TONE, "tone"),
    ]
};

fn joined(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

impl DspiCore {
    pub fn saving(&self) -> &SavingState {
        &self.saving
    }

    /// Everything about saving, at connect. A board that does not answer
    /// leaves the snapshot empty.
    pub(crate) fn fetch_saving(&mut self) {
        self.saving = SavingState { led_mode: 0xFF, ..Default::default() };
        self.automatic_groups.clear();
        let Ok(dev) = self.dev() else { return };
        if let Ok(v) = dev.get_u8(&vc::SYS::LED, 0) {
            self.saving.led_mode = v;
        }
        let Some(now) = read_save_state(&dev) else { return };
        if let Ok(p) = dev.get_min(&vc::STORE::SAVE_POLICY, 0, 2) {
            (self.saving.policy_mode, self.saving.policy_seconds) = (p[0], p[1]);
        }
        if let Ok(v) = dev.get_min(&vc::ROUTE::STARTUP_VOLUME, 0, 5) {
            self.state.startup_volume_mode = v[0];
            self.state.startup_volume_db = f32::from_le_bytes([v[1], v[2], v[3], v[4]]);
        }
        self.fetch_preset_undo();
        self.apply_save_state(&now);
        self.read_temporary(&dev);
    }

    /// Follow the device's own answer to what is unsaved. Returns whether the
    /// snapshot changed; the caller reads STORE.TEMPORARY when the flag for it
    /// is set (`read_temporary`).
    pub(crate) fn apply_save_state(&mut self, new: &SaveReading) -> bool {
        let old = self.saving;
        let was_unsaved = old.supported && old.flags & SAVE_SOUND_CHANGED != 0;
        let unsaved = new.has(SAVE_SOUND_CHANGED);
        let s = &mut self.saving;
        (s.supported, s.flags, s.last_result, s.seconds, s.status) = (true, new.flags, new.last_result, new.seconds, new.status());
        if !new.has(SAVE_TEMPORARY) {
            (s.temporary_limiters, s.temporary_other, s.temporary_by_automation) = (0, 0, false);
        }
        if was_unsaved && !unsaved {
            // What is live now is what the preset holds.
            s.changes_predate = false;
            self.capture_baseline();
        } else if !old.supported && unsaved {
            s.changes_predate = true;
        }
        if !new.has(SAVE_SOUND_AUTOMATIC) && old.flags & SAVE_SOUND_AUTOMATIC != 0 {
            self.automatic_groups.clear();
        }
        self.saving != old
    }

    pub(crate) fn read_temporary(&mut self, dev: &Device) {
        if self.saving.flags & SAVE_TEMPORARY == 0 {
            return;
        }
        if let Ok(d) = dev.get_min(&vc::STORE::TEMPORARY, 0, 4) {
            self.saving.temporary_limiters = read_u16_le(&d, 0);
            self.saving.temporary_other = d[2] & 0x07;
            self.saving.temporary_by_automation = d[3] & 1 != 0;
        }
    }

    /// Read STORE.SAVE_STATE again. The countdown is not announced, so the GUI
    /// calls this every 0.5 s, and only while `saving_counts_down`. Returns
    /// whether anything changed.
    pub fn poll_save_state(&mut self) -> bool {
        let Ok(dev) = self.dev() else { return false };
        let Some(now) = read_save_state(&dev) else { return false };
        let old = self.saving;
        self.apply_save_state(&now);
        self.read_temporary(&dev);
        self.saving != old
    }

    /// A save is due in a known time: `poll_save_state` follows it.
    pub fn saving_counts_down(&self) -> bool {
        let s = &self.saving;
        s.supported && s.flags & (SAVE_DEVICE_PENDING | SAVE_VALUE_PENDING) != 0 && s.seconds != SAVE_AT_SILENCE
    }

    /// The live sound differs from the active preset, by the device's own word.
    pub fn sound_changed(&self) -> bool {
        self.saving.flags & SAVE_SOUND_CHANGED != 0
    }

    /// Everything was read back. With unsaved changes a current baseline still
    /// says what they are.
    pub(crate) fn adopt_fetched_baseline(&mut self) {
        if self.baseline.is_some() && !self.baseline_stale && self.sound_changed() {
            return;
        }
        self.capture_baseline();
        self.saving.changes_predate = self.sound_changed();
    }

    /// An automation (PARAM_CHANGED source 12) changed the value at `off`.
    pub(crate) fn note_automatic_change(&mut self, off: usize) {
        if off >= crate::protocol::OFF_PRESET_OPTIONS {
            return;
        }
        if let Some(&(_, g)) = GROUPS.iter().rev().find(|(start, _)| *start <= off) {
            if !self.automatic_groups.contains(&g) {
                self.automatic_groups.push(g);
            }
        }
    }

    /// "An automation changed X. ..." while one did, else empty.
    pub fn automatic_changes_text(&self) -> String {
        if self.saving.flags & SAVE_SOUND_AUTOMATIC == 0 {
            return String::new();
        }
        let groups: Vec<String> = self.automatic_groups.iter().map(|g| g.to_string()).collect();
        let what = if groups.is_empty() { "the sound".to_string() } else { joined(&groups) };
        format!("An automation changed {what}. Saving keeps that in the preset too.")
    }

    /// "Limiter of Woofer L and output latency", for "... changed by a
    /// control". Empty when nothing is temporary.
    pub fn temporary_subject(&self) -> String {
        let s = &self.saving;
        let outputs: Vec<u8> = (0..16).filter(|o| s.temporary_limiters & (1 << o) != 0).collect();
        let name = |o: &u8| crate::presetdiff::channel_label(&self.state, self.state.output_channel(*o) as usize);
        let mut parts = Vec::new();
        match outputs.len() {
            0 => {}
            1 => parts.push(format!("limiter of {}", name(&outputs[0]))),
            n if n > 3 => parts.push(format!("{n} limiters")),
            _ => parts.push(format!("limiters of {}", joined(&outputs.iter().map(name).collect::<Vec<_>>()))),
        }
        for (bit, text) in [(TEMPORARY_LATENCY, "output latency"), (TEMPORARY_LG_SOUND_SYNC, "LG Sound Sync"),
                            (TEMPORARY_AUTOMATIC_RUNS, "Automatic Runs")] {
            if s.temporary_other & bit != 0 {
                parts.push(text.into());
            }
        }
        let text = joined(&parts);
        let mut c = text.chars();
        c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
    }

    // ── Writes ──────────────────────────────────────────────────────

    /// A SET that waits for the verdict: neither value is in the bulk image, so
    /// a refused one would stay on screen.
    fn confirmed(&self, cmd: &VendorCommand, data: &[u8]) -> Result<()> {
        let dev = self.dev()?;
        match dev.set(cmd, 0, data, true) {
            VcStatus::Ok => Ok(()),
            refused => {
                dev.report(cmd, 0, refused);
                Err(refused.into())
            }
        }
    }

    /// Save without waiting; the audio mutes for a moment.
    pub fn save_now(&mut self) -> Result<()> {
        self.send(&vc::STORE::SAVE_NOW, 0, &[])
    }

    /// When the device stores a change: after `seconds` (1..60), or at silence.
    pub fn set_save_policy(&mut self, mode: u8, seconds: u8) -> Result<()> {
        let (mode, seconds) = (mode.min(SAVE_POLICY_AT_SILENCE), seconds.clamp(1, 60));
        self.confirmed(&vc::STORE::SAVE_POLICY, &[mode, seconds])?;
        (self.saving.policy_mode, self.saving.policy_seconds) = (mode, seconds);
        Ok(())
    }

    /// The master volume the device starts with: 0 the last used, 1 `db`
    /// (-128..0, rounded as the master volume).
    pub fn set_startup_volume(&mut self, mode: u8, db: f32) -> Result<()> {
        if !db.is_finite() {
            return Err(DeviceError::InvalidArgument);
        }
        let (mode, db) = (mode.min(1), crate::commands::round_master_volume(db));
        let mut d = [mode, 0, 0, 0, 0];
        d[1..].copy_from_slice(&db.to_le_bytes());
        self.confirmed(&vc::ROUTE::STARTUP_VOLUME, &d)?;
        (self.state.startup_volume_mode, self.state.startup_volume_db) = (mode, db);
        Ok(())
    }

    /// Store the temporary changes, or go back to the stored settings (the
    /// device then announces each value it puts back).
    pub fn resolve_temporary(&mut self, keep: bool) -> Result<()> {
        self.send(&vc::STORE::TEMPORARY, 0, &[if keep { 1 } else { 2 }])
    }

    /// SYS.LED: 0 blink, 1 solid, 2 off.
    pub fn set_led_mode(&mut self, mode: u8) -> Result<()> {
        if mode > 2 {
            return Err(DeviceError::InvalidArgument);
        }
        self.saving.led_mode = mode;
        self.send(&vc::SYS::LED, 0, &[mode])
    }

    /// What the active preset brings back besides its sound
    /// (`PRESET_RECALL_*`). Without its own wiring it goes back to the
    /// device's at once, so the state is read again when that bit moves.
    pub fn set_preset_recall(&mut self, recall: u8) -> Result<()> {
        use crate::protocol::{PRESET_RECALL_ALL, PRESET_RECALL_WIRING};
        let new = recall & PRESET_RECALL_ALL;
        let old = self.state.preset_recall;
        let dev = self.dev()?;
        let status = dev.set(&vc::STORE::PRESET_RECALL, 0, &[new], true);
        if status != VcStatus::Ok {
            dev.report(&vc::STORE::PRESET_RECALL, 0, status);
            return Err(status.into());
        }
        self.state.preset_recall = new;
        if (old ^ new) & PRESET_RECALL_WIRING != 0 {
            thread::sleep(Duration::from_millis(600));
            self.refresh_params()?;
        }
        Ok(())
    }

    /// Filters, mixer and effects to their defaults, in RAM only: the presets
    /// and the device settings stay (STORE.RESET_SOUND). A FLASH_* code.
    pub fn reset_sound(&mut self) -> Result<u8> {
        self.flush_band_writes();
        let dev = self.dev()?;
        let status = dev.set(&vc::STORE::RESET_SOUND, 0, &[], true);
        if status != VcStatus::Ok {
            dev.report(&vc::STORE::RESET_SOUND, 0, status);
            return Ok(crate::protocol::FLASH_ERR_WRITE);
        }
        // It runs on the main loop: the request leaves the list, then the
        // sound is replaced under a fade.
        thread::sleep(Duration::from_millis(100));
        let done = wait_for_save_state(&dev, Duration::from_millis(1500), |s| !s.list_pending);
        thread::sleep(Duration::from_millis(150));
        self.refresh_params()?;
        self.own_load_refreshed = Some(Instant::now());
        if let Some(s) = done.and_then(|_| read_save_state(&dev)) {
            self.apply_save_state(&s);
        }
        Ok(crate::protocol::FLASH_OK)
    }

    /// Empty `parts` (`ERASE_*`) of the device, which then restarts. The
    /// device takes it over USB only (VC_ERR_BLOCKED otherwise).
    pub fn erase_device(&mut self, parts: u8) -> Result<()> {
        if parts == 0 || parts & !(ERASE_PRESETS | ERASE_SETTINGS | ERASE_WIRELESS) != 0 {
            return Err(DeviceError::InvalidArgument);
        }
        let mut d = [parts, 0, 0, 0, 0];
        d[1..].copy_from_slice(&ERASE_KEY);
        match self.dev()?.set(&vc::STORE::ERASE, 0, &d, false) {
            VcStatus::Ok => Ok(()),
            s => Err(s.into()),
        }
    }

    // ── Preset undo ─────────────────────────────────────────────────

    /// STORE.PRESET_UNDO into the snapshot.
    pub(crate) fn fetch_preset_undo(&mut self) {
        let d = self.dev().ok().filter(|d| d.implements(&vc::STORE::PRESET_UNDO) != Some(false))
            .and_then(|d| d.get_min(&vc::STORE::PRESET_UNDO, 0, 2).ok());
        (self.saving.undo_kind, self.saving.undo_slot) = d.map_or((PRESET_UNDO_NONE, 0), |d| parse_preset_undo(&d));
    }

    /// Put back what the last save or clear replaced (`UNDO_*`), unless
    /// something else was saved since the caller read `kind` and `slot`.
    pub fn undo_preset(&mut self, kind: u8, slot: u8) -> u8 {
        self.with_device_lock("Undoing a preset change", Duration::from_secs(5), |c| c.undo_preset_unlocked(kind, slot))
            .unwrap_or(UNDO_FAILED)
    }

    fn undo_preset_unlocked(&mut self, kind: u8, slot: u8) -> u8 {
        let Ok(dev) = self.dev() else { return UNDO_FAILED };
        let read = || dev.get_min(&vc::STORE::PRESET_UNDO, 0, 2).map(|d| parse_preset_undo(&d));
        match read() {
            Ok(now) if now == (kind, slot) && kind != PRESET_UNDO_NONE => {}
            Ok(now) => {
                (self.saving.undo_kind, self.saving.undo_slot) = now;
                return UNDO_SUPERSEDED;
            }
            Err(_) => return UNDO_FAILED,
        }
        self.flush_band_writes();
        if dev.set(&vc::STORE::PRESET_UNDO, 0, &[], true) != VcStatus::Ok {
            return UNDO_FAILED;
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
            if !matches!(read(), Ok((PRESET_UNDO_NONE, _))) {
                continue;
            }
            // An active slot is loaded again, which the device announces.
            self.fetch_preset_directory_internal();
            if self.state.preset_occupied & (1 << slot) != 0 {
                self.fetch_preset_name_internal(slot);
            } else if let Some(n) = self.state.preset_names.get_mut(slot as usize) {
                *n = Default::default();
            }
            return UNDO_DONE;
        }
        UNDO_FAILED
    }
}

/// (kind, slot); a kind this app does not know counts as nothing to undo.
fn parse_preset_undo(d: &[u8]) -> (u8, u8) {
    match (d[0], d[1]) {
        (k @ (PRESET_UNDO_SAVE | PRESET_UNDO_CLEAR), slot) if (slot as usize) < crate::types::MAX_PRESETS => (k, slot),
        _ => (PRESET_UNDO_NONE, 0),
    }
}

// ═══════════════════════════════════════════════════════════════════
// Hold
// ═══════════════════════════════════════════════════════════════════

const HOLD_SAVE: u8 = 0;
const HOLD_BEGIN: u8 = 1;
const HOLD_DISCARD: u8 = 2;

/// STORE.SAVE_HOLD around a flow of many writes: the device stores them in one
/// go at the end, or puts back what it had if this app stops in between. The
/// device gives up after 10 s without a repeat, so a worker repeats it.
pub struct SaveHold {
    dev: Device,
    stop: Arc<(Mutex<bool>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl SaveHold {
    /// Err carries the text for the user.
    pub fn begin(dev: &Device) -> std::result::Result<Self, String> {
        Self::begin_every(dev, Duration::from_secs(3))
    }

    fn begin_every(dev: &Device, repeat: Duration) -> std::result::Result<Self, String> {
        match dev.set(&vc::STORE::SAVE_HOLD, 0, &[HOLD_BEGIN], true) {
            VcStatus::Ok => {}
            VcStatus::Unsupported | VcStatus::VcUnknown => {
                return Err("This version of DSPi Console needs newer firmware on the device. Update the firmware first.".into())
            }
            s => return Err(format!("The device could not be prepared ({}). Nothing was changed.", s.reason())),
        }
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let (s, d) = (Arc::clone(&stop), dev.clone());
        let worker = thread::spawn(move || {
            let (lock, cond) = &*s;
            let mut stopped = lock.lock().unwrap();
            while !*stopped {
                let (g, timeout) = cond.wait_timeout(stopped, repeat).unwrap();
                stopped = g;
                // Sent under the lock: a repeat can never follow the end.
                if !*stopped && timeout.timed_out() {
                    let _ = d.set(&vc::STORE::SAVE_HOLD, 0, &[HOLD_BEGIN], true);
                }
            }
        });
        Ok(SaveHold { dev: dev.clone(), stop, worker: Some(worker) })
    }

    fn end(&mut self, op: u8) -> bool {
        self.stop_worker();
        self.dev.set(&vc::STORE::SAVE_HOLD, 0, &[op], true) == VcStatus::Ok
    }

    fn stop_worker(&mut self) {
        *self.stop.0.lock().unwrap() = true;
        self.stop.1.notify_all();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }

    /// Ends the hold and waits for the save. True when everything is stored.
    pub fn save(mut self) -> bool {
        // The device reports an earlier failure until a save works.
        let failed_before = read_save_state(&self.dev).is_some_and(|s| s.has(SAVE_WRITE_FAILED));
        self.end(HOLD_SAVE) && self.wait(!failed_before, |s| !s.is_pending())
    }

    /// Ends the hold and waits until the stored settings are back.
    pub fn discard(mut self) -> bool {
        self.end(HOLD_DISCARD) && self.wait(false, |s| !s.has(SAVE_HELD))
    }

    fn wait(&self, give_up_on_failure: bool, done: impl Fn(&SaveReading) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
            let Some(s) = read_save_state(&self.dev) else { continue };
            if done(&s) {
                return true;
            }
            if give_up_on_failure && s.has(SAVE_WRITE_FAILED) {
                return false;
            }
        }
        false
    }
}

impl Drop for SaveHold {
    /// Left without an end (an error on the way): the device discards by
    /// itself once the repeats stop.
    fn drop(&mut self) {
        self.stop_worker();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::MockTransport;
    use crate::transport::{CmdRequest, Dir};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn reading(flags: u16, seconds: u8) -> SaveReading {
        SaveReading { flags, seconds, last_result: 0, saves: 0, list_pending: false }
    }

    fn core_with(answer: impl FnMut(&CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> + Send + 'static) -> (DspiCore, Arc<MockTransport>) {
        let t = MockTransport::new(answer);
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        (c, t)
    }

    fn zeros(r: &CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> {
        Ok(if r.dir == Dir::Get { vec![0; r.w_length as usize] } else { vec![] })
    }

    #[test]
    fn save_state_decodes_reply_and_notification() {
        let mut d = [0u8; 16];
        d[..4].copy_from_slice(&[0x03, 0x04, 4, 7]);
        d[4] = 9;
        d[8] = 0x02;
        let r = SaveReading::from_reply(&d).unwrap();
        assert_eq!((r.flags, r.last_result, r.seconds, r.saves, r.list_pending), (0x0403, 4, 7, 9, true));
        assert!(SaveReading::from_reply(&d[..15]).is_none());
        let p = [2, 0x18, 0, 1, 0x03, 0x04, 7, 4];
        let n = SaveReading::from_notification(&p).unwrap();
        assert_eq!((n.flags, n.last_result, n.seconds), (0x0403, 4, 7));
        assert!(SaveReading::from_notification(&p[..7]).is_none());
    }

    #[test]
    fn status_shows_the_most_important_thing_first() {
        let all = SAVE_WRITE_FAILED | SAVE_HELD | SAVE_DEVICE_PENDING;
        assert_eq!(reading(all, 3).status(), SAVE_STATUS_FAILED);
        assert_eq!(reading(all & !SAVE_WRITE_FAILED, 3).status(), SAVE_STATUS_HELD);
        assert_eq!(reading(SAVE_DEVICE_PENDING, 3).status(), SAVE_STATUS_SAVING);
        assert_eq!(reading(SAVE_DEVICE_PENDING | SAVE_VALUE_PENDING, SAVE_AT_SILENCE).status(), SAVE_STATUS_AT_SILENCE);
        assert_eq!(reading(SAVE_VALUE_PENDING, SAVE_AT_SILENCE).status(), SAVE_STATUS_VOLUME_AT_SILENCE);
        assert_eq!(reading(SAVE_SOUND_CHANGED, 0).status(), SAVE_STATUS_SAVED);
    }

    /// macOS testTheDeviceDecidesWhatIsUnsaved and
    /// testChangesFromBeforeTheAppConnectedAreSaidToBeUnlisted.
    #[test]
    fn the_device_decides_what_is_unsaved() {
        let mut c = DspiCore::new();
        // Unsaved when first seen: from before this app connected
        c.apply_save_state(&reading(SAVE_SOUND_CHANGED, 0));
        assert!(c.sound_changed() && c.saving.changes_predate);
        c.adopt_fetched_baseline();
        c.state.bypass = true;
        assert_eq!(c.preset_changes().len(), 1);
        // A full read with unsaved changes keeps the baseline that lists them
        c.adopt_fetched_baseline();
        assert_eq!(c.preset_changes().len(), 1);
        // Saved: what is live is the preset
        c.apply_save_state(&reading(0, 0));
        assert!(!c.sound_changed() && !c.saving.changes_predate && c.preset_changes().is_empty());
        c.apply_save_state(&reading(SAVE_SOUND_CHANGED, 0));
        assert!(!c.saving.changes_predate, "this app saw it begin");
    }

    /// macOS testAChangeRightAfterAnUnseenLoadStartsFromTheNewPreset: a macro
    /// loads a preset and turns a knob before the block is read back.
    #[test]
    fn a_change_right_after_an_unseen_load_starts_from_the_new_preset() {
        let mut c = DspiCore::new();
        c.apply_save_state(&reading(0, 0));
        c.adopt_fetched_baseline();
        c.baseline_stale = true;
        c.apply_save_state(&reading(SAVE_SOUND_CHANGED, 0));
        c.state.filters[0][0].gain = 6.0;
        c.adopt_fetched_baseline();
        assert!(c.preset_changes().is_empty(), "the other preset's filters are not changes");
        assert!(c.saving.changes_predate);
    }

    #[test]
    fn changes_are_put_into_words() {
        let mut c = DspiCore::new();
        c.apply_save_state(&reading(SAVE_SOUND_AUTOMATIC | SAVE_SOUND_CHANGED, 0));
        assert!(c.automatic_changes_text().starts_with("An automation changed the sound."));
        for off in [crate::protocol::OFF_TONE + 4, crate::protocol::OFF_OUTPUTS + 12, crate::protocol::OFF_TONE, crate::protocol::OFF_LIMITER] {
            c.note_automatic_change(off);
        }
        assert!(c.automatic_changes_text().starts_with("An automation changed tone and output levels."));
        c.apply_save_state(&reading(0, 0));
        assert_eq!(c.automatic_changes_text(), "");

        c.saving.temporary_limiters = 0b1;
        c.saving.temporary_other = TEMPORARY_LATENCY;
        assert_eq!(c.temporary_subject(), "Limiter of Output 1 and output latency");
        c.saving.temporary_limiters = 0x0F;
        c.saving.temporary_other = TEMPORARY_LG_SOUND_SYNC | TEMPORARY_AUTOMATIC_RUNS;
        assert_eq!(c.temporary_subject(), "4 limiters, LG Sound Sync, and Automatic Runs");
    }

    #[test]
    fn settings_round_trip_the_wire() {
        let (mut c, t) = core_with(|r| Ok(match (r.dir, r.id()) {
            (Dir::Set, _) => vec![],
            (_, id) if id == vc::STORE::SAVE_STATE.id => { let mut d = vec![0; 16]; d[1] = 1; d }
            (_, id) if id == vc::STORE::SAVE_POLICY.id => vec![1, 12],
            (_, id) if id == vc::ROUTE::STARTUP_VOLUME.id => [&[1u8][..], &(-30.0f32).to_le_bytes()].concat(),
            (_, id) if id == vc::STORE::TEMPORARY.id => vec![0x05, 0, 1, 1],
            (_, id) if id == vc::STORE::PRESET_UNDO.id => vec![2, 4],
            (_, id) if id == vc::SYS::LED.id => vec![2],
            (_, _) => vec![0; r.w_length as usize],
        }));
        c.fetch_saving();
        let s = c.saving;
        assert_eq!((s.policy_mode, s.policy_seconds, s.temporary_limiters, s.temporary_other), (1, 12, 5, 1));
        assert!(s.temporary_by_automation && s.supported);
        assert_eq!((s.undo_kind, s.undo_slot, s.led_mode), (PRESET_UNDO_CLEAR, 4, 2));
        assert_eq!((c.state.startup_volume_mode, c.state.startup_volume_db), (1, -30.0));

        c.set_save_policy(7, 0).unwrap();
        c.set_startup_volume(1, -20.04).unwrap();
        c.resolve_temporary(false).unwrap();
        c.save_now().unwrap();
        c.erase_device(ERASE_PRESETS | ERASE_SETTINGS).unwrap();
        assert!(c.erase_device(0).is_err() && c.erase_device(8).is_err() && c.set_led_mode(3).is_err());
        let sets: Vec<_> = t.requests().into_iter().filter(|r| r.dir == Dir::Set).map(|r| (r.id(), r.payload)).collect();
        assert_eq!(sets, vec![
            (vc::STORE::SAVE_POLICY.id, vec![1, 1]),
            (vc::ROUTE::STARTUP_VOLUME.id, [&[1u8][..], &(-20.0f32).to_le_bytes()].concat()),
            (vc::STORE::TEMPORARY.id, vec![2]),
            (vc::STORE::SAVE_NOW.id, vec![]),
            (vc::STORE::ERASE.id, vec![3, 0x53, 0x41, 0x52, 0x45]),
        ]);
    }

    /// macOS testUndoRunsOnlyWhileTheDeviceStillOffersTheSameOne.
    #[test]
    fn undo_runs_only_while_the_device_still_offers_the_same_one() {
        let undone = Arc::new(AtomicU32::new(0));
        let u = Arc::clone(&undone);
        let (mut c, _t) = core_with(move |r| {
            if r.id() == vc::STORE::PRESET_UNDO.id {
                if r.dir == Dir::Set {
                    u.fetch_add(1, Ordering::SeqCst);
                    return Ok(vec![]);
                }
                return Ok(if u.load(Ordering::SeqCst) == 0 { vec![1, 3] } else { vec![0, 0] });
            }
            zeros(r)
        });
        assert_eq!(c.undo_preset(PRESET_UNDO_CLEAR, 3), UNDO_SUPERSEDED);
        assert_eq!((c.saving.undo_kind, c.saving.undo_slot, undone.load(Ordering::SeqCst)), (PRESET_UNDO_SAVE, 3, 0));
        assert_eq!(c.undo_preset(PRESET_UNDO_SAVE, 3), UNDO_DONE);
        assert_eq!((c.saving.undo_kind, undone.load(Ordering::SeqCst)), (PRESET_UNDO_NONE, 1));
    }

    /// macOS testSaveHoldTakesSavesAndReportsStored, ...RefusedByTheDevice...
    #[test]
    fn a_hold_repeats_until_it_ends_and_reports_the_save() {
        let ops = |t: &MockTransport| -> Vec<u8> {
            t.requests().into_iter().filter(|r| r.dir == Dir::Set && r.id() == vc::STORE::SAVE_HOLD.id).map(|r| r.payload[0]).collect()
        };
        let (c, t) = core_with(zeros);
        let hold = SaveHold::begin_every(&c.dev().unwrap(), Duration::from_millis(20)).unwrap();
        thread::sleep(Duration::from_millis(70));
        assert!(hold.save());
        let sent = ops(&t);
        assert!(sent.len() >= 4, "{sent:?}");
        assert_eq!((sent[0], *sent.last().unwrap()), (HOLD_BEGIN, HOLD_SAVE));
        thread::sleep(Duration::from_millis(50));
        assert_eq!(ops(&t).len(), sent.len(), "no repeat after the end");

        // The write fails: not stored
        let (c, _t) = core_with(|r| {
            let mut d = zeros(r)?;
            if r.id() == vc::STORE::SAVE_STATE.id { d[0] = (SAVE_WRITE_FAILED | SAVE_DEVICE_PENDING) as u8; }
            Ok(d)
        });
        let hold = SaveHold::begin(&c.dev().unwrap()).unwrap();
        assert!(hold.discard(), "nothing held any more");

        // Fails while this hold is being saved: reported at once
        let mut reads = 0;
        let (c, _t) = core_with(move |r| {
            let mut d = zeros(r)?;
            if r.id() == vc::STORE::SAVE_STATE.id {
                reads += 1;
                d[0] = if reads == 1 { SAVE_HELD as u8 } else { (SAVE_WRITE_FAILED | SAVE_DEVICE_PENDING) as u8 };
            }
            Ok(d)
        });
        let started = Instant::now();
        assert!(!SaveHold::begin(&c.dev().unwrap()).unwrap().save());
        assert!(started.elapsed() < Duration::from_secs(2));

        let (c, _t) = core_with(|r| if r.dir == Dir::Set { Err(VcStatus::VcState) } else { zeros(r) });
        assert!(SaveHold::begin(&c.dev().unwrap()).err().unwrap().contains("could not be prepared (not allowed in the current state)"));
        let (c, _t) = core_with(|r| if r.dir == Dir::Set { Err(VcStatus::VcUnknown) } else { zeros(r) });
        assert!(SaveHold::begin(&c.dev().unwrap()).err().unwrap().contains("needs newer firmware"));
    }
}
