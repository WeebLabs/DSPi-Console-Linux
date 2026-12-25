//! Undo for the Settings window (macOS `SettingsHistory.swift`). Every edit
//! there takes effect at once and the device stores it by itself, so going
//! back means writing the earlier values again. An edit records what the
//! device holds just before it lands.

use std::time::{Duration, Instant};

use crate::cs::config::ControlsConfig;
use crate::pinio::PinIoConfig;
use crate::types::{NAME_LEN, SOURCE_NAME_SLOTS};
use crate::DspiCore;

/// The step kinds, for `dspi_history_record`.
pub const HISTORY_WIRING: u8 = 0;
pub const HISTORY_CONTROLS: u8 = 1;
pub const HISTORY_DEVICE: u8 = 2;

const LIMIT: usize = 50;
/// Edits closer together than this are one step, such as a slider's.
const STEP_GAP: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DeviceSettings {
    /// Startup mode and default slot.
    startup: (u8, u8),
    save_policy: Option<(u8, u8)>,
    startup_volume: (u8, f32),
    /// Enabled, active low, pin, hold, release.
    dac_mute: Option<(bool, bool, u8, u16, u16)>,
    latency: Option<u8>,
    lg_sound_sync: bool,
    name: Option<[u8; NAME_LEN]>,
    source_names: Option<[[u8; NAME_LEN]; SOURCE_NAME_SLOTS]>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Entry {
    /// Pins, clocks, outputs, inputs; and enable, DRC, dialnorm of the decoder.
    Wiring(Box<PinIoConfig>, [u8; 3]),
    Controls(ControlsConfig),
    Device(Box<DeviceSettings>),
}

impl Entry {
    fn kind(&self) -> u8 {
        match self {
            Entry::Wiring(..) => HISTORY_WIRING,
            Entry::Controls(_) => HISTORY_CONTROLS,
            Entry::Device(_) => HISTORY_DEVICE,
        }
    }
}

#[derive(Default)]
pub(crate) struct SettingsHistory {
    entries: Vec<Entry>,
    last_edit: Option<Instant>,
    undoing: bool,
}

impl SettingsHistory {
    fn record(&mut self, entry: Entry, now: Instant) {
        if self.undoing {
            return;
        }
        let continues = self.entries.last().is_some_and(|e| e.kind() == entry.kind())
            && self.last_edit.is_some_and(|t| now.duration_since(t) < STEP_GAP);
        self.last_edit = Some(now);
        if !continues && self.entries.last() != Some(&entry) {
            self.entries.push(entry);
            if self.entries.len() > LIMIT {
                self.entries.remove(0);
            }
        }
    }
}

impl DspiCore {
    fn device_settings(&self) -> DeviceSettings {
        let s = &self.state;
        DeviceSettings {
            startup: (s.preset_startup_mode, s.preset_default_slot),
            save_policy: self.saving.supported.then_some((self.saving.policy_mode, self.saving.policy_seconds)),
            startup_volume: (s.startup_volume_mode, s.startup_volume_db),
            dac_mute: s.dac_mute_supported.then_some((
                s.dac_mute_enabled, s.dac_mute_active_low, s.dac_mute_pin, s.dac_mute_hold_ms, s.dac_mute_release_ms)),
            latency: s.latency_supported.then_some(s.latency.requested_id),
            lg_sound_sync: s.lg_sound_sync_enabled,
            name: s.device_name_supported.then_some(s.device_name),
            source_names: s.source_names_supported.then_some(s.source_names),
        }
    }

    /// What the device holds now of `kind`.
    fn history_now(&self, kind: u8) -> Option<Entry> {
        match kind {
            // Four S/PDIF inputs whatever the build has: one that is not there never differs
            HISTORY_WIRING => Some(Entry::Wiring(Box::new(self.current_pin_io_config(4)), self.state.decode_config)),
            HISTORY_CONTROLS => ControlsConfig::from_state(&self.cs).map(Entry::Controls),
            HISTORY_DEVICE => Some(Entry::Device(Box::new(self.device_settings()))),
            _ => None,
        }
    }

    /// An edit of `kind` is about to land.
    pub fn history_record(&mut self, kind: u8) {
        if self.dev().is_err() {
            return;
        }
        if let Some(e) = self.history_now(kind) {
            self.history.record(e, Instant::now());
        }
    }

    /// An edit the device refused leaves nothing to go back to.
    pub fn history_drop_unchanged(&mut self) {
        while let Some(last) = self.history.entries.last() {
            if self.history.undoing || self.history_now(last.kind()).as_ref() != Some(last) {
                break;
            }
            self.history.entries.pop();
        }
    }

    /// The kind the next undo puts back.
    pub fn history_last(&self) -> Option<u8> {
        self.history.entries.last().map(Entry::kind)
    }

    /// The entries describe a device, or a wiring owner, that is no longer the
    /// one in use, or everything they describe was replaced.
    pub fn history_forget(&mut self, wiring_only: bool) {
        self.history.entries.retain(|e| wiring_only && e.kind() != HISTORY_WIRING);
    }

    /// Take the step to undo off the history; until `history_end` nothing is
    /// recorded.
    pub(crate) fn history_begin(&mut self) -> Option<Entry> {
        self.dev().ok()?;
        self.history_drop_unchanged();
        let e = self.history.entries.pop()?;
        self.history.last_edit = None;
        self.history.undoing = true;
        Some(e)
    }

    pub(crate) fn history_end(&mut self) {
        self.history.undoing = false;
    }

    /// Put `old` back. Returns what could not be.
    pub(crate) fn restore_wiring(&mut self, old: PinIoConfig, decode: [u8; 3]) -> Vec<String> {
        // The input source is chosen in the main window, not in Settings
        let (mut problems, _) = self.apply_pin_io(PinIoConfig { input_source: None, ..old });
        if self.state.decode_config != decode && self.set_decode_config(decode[0] != 0, decode[1], decode[2]).is_err() {
            problems.push("AC-3 and DTS decoding was refused".into());
        }
        problems
    }

    pub(crate) fn restore_device_settings(&mut self, old: &DeviceSettings) -> Vec<String> {
        let now = self.device_settings();
        let generation = self.dev().map(|d| d.generation()).ok();
        let mut problems = Vec::new();
        // Checked before every write: the next device would store what is left
        let mut write = |c: &mut DspiCore, differs: bool, what: &str, set: &mut dyn FnMut(&mut DspiCore) -> bool| {
            if differs && c.dev().map(|d| d.generation()).ok() == generation && !set(c) {
                problems.push(format!("{what} was refused"));
            }
        };
        write(self, old.startup != now.startup, "Startup preset", &mut |c| c.set_preset_startup(old.startup.0, old.startup.1).is_ok());
        if let Some((mode, seconds)) = old.save_policy {
            write(self, old.save_policy != now.save_policy, "When settings are saved", &mut |c| c.set_save_policy(mode, seconds).is_ok());
        }
        write(self, old.startup_volume != now.startup_volume, "Startup volume",
              &mut |c| c.set_startup_volume(old.startup_volume.0, old.startup_volume.1).is_ok());
        if let Some((enabled, low, pin, hold, release)) = old.dac_mute {
            write(self, old.dac_mute != now.dac_mute, "DAC mute", &mut |c| {
                // Checked on the device's main loop, so read back
                c.set_dac_mute(enabled, low, pin, hold, release).is_ok() && {
                    std::thread::sleep(Duration::from_millis(150));
                    c.fetch_dac_mute().is_ok() && c.device_settings().dac_mute == old.dac_mute
                }
            });
        }
        if let Some(id) = old.latency {
            write(self, old.latency != now.latency, "Output latency", &mut |c| c.set_output_latency(id).is_ok());
        }
        write(self, old.lg_sound_sync != now.lg_sound_sync, "LG Sound Sync", &mut |c| c.set_lg_sound_sync(old.lg_sound_sync).is_ok());
        if let Some(name) = &old.name {
            write(self, old.name != now.name, "Device name", &mut |c| c.set_device_name(text(name)).is_ok());
        }
        if let (Some(old), Some(now)) = (&old.source_names, &now.source_names) {
            for (i, name) in old.iter().enumerate() {
                write(self, *name != now[i], "Input name", &mut |c| c.set_source_name(i as u8, text(name)).is_ok());
            }
        }
        problems
    }
}

fn text(name: &[u8; NAME_LEN]) -> &str {
    let end = name.iter().position(|&b| b == 0).unwrap_or(NAME_LEN);
    std::str::from_utf8(&name[..end]).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::vc;
    use crate::transport::mock::MockTransport;
    use crate::transport::{Dir, VcStatus};
    use std::sync::Arc;

    fn core() -> (DspiCore, Arc<MockTransport>) {
        let t = MockTransport::new(|r| Ok(if r.dir == Dir::Get { vec![0; r.w_length as usize] } else { vec![] }));
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        c.state.platform_id = 1;
        c.state.num_pin_outputs = 4;
        c.saving.supported = true;
        c.saving.policy_seconds = 3;
        c.state.device_name_supported = true;
        c.state.source_names_supported = true;
        (c, t)
    }

    fn sets(t: &MockTransport) -> Vec<(u16, u16, Vec<u8>)> {
        t.requests().into_iter().filter(|r| r.dir == Dir::Set).map(|r| (r.id(), r.w_value, r.payload)).collect()
    }

    fn undo_device(c: &mut DspiCore) -> Vec<String> {
        let Some(Entry::Device(old)) = c.history_begin() else { panic!("no device step") };
        let problems = c.restore_device_settings(&old);
        c.history_end();
        problems
    }

    /// macOS testQuickEditsAreOneUndoStepAndKindsStayApart.
    #[test]
    fn quick_edits_are_one_step_and_kinds_stay_apart() {
        let (mut c, _t) = core();
        let t0 = Instant::now();
        let step = |c: &mut DspiCore, kind: u8, at: u64| {
            c.state.startup_volume_db -= 1.0;
            c.state.output_pins[0] += 1;
            let e = c.history_now(kind).unwrap();
            c.history.record(e, t0 + Duration::from_millis(at));
            c.history.entries.len()
        };
        assert_eq!(step(&mut c, HISTORY_DEVICE, 0), 1);
        assert_eq!(step(&mut c, HISTORY_DEVICE, 500), 1);
        assert_eq!(step(&mut c, HISTORY_DEVICE, 1400), 1, "each edit starts the gap again");
        assert_eq!(step(&mut c, HISTORY_WIRING, 1500), 2);
        assert_eq!(step(&mut c, HISTORY_WIRING, 3000), 3);
        for i in 0..60 {
            step(&mut c, HISTORY_DEVICE, 5000 + 2000 * i);
        }
        assert_eq!(c.history.entries.len(), LIMIT);
        c.history_forget(true);
        assert!(!c.history.entries.is_empty() && c.history.entries.iter().all(|e| e.kind() == HISTORY_DEVICE));
        c.history_forget(false);
        assert_eq!(c.history_last(), None);
    }

    /// A refused edit, or one put back by hand, leaves no step.
    #[test]
    fn an_edit_that_changed_nothing_leaves_no_step() {
        let (mut c, t) = core();
        c.history_record(HISTORY_DEVICE);
        assert_eq!(c.history_last(), Some(HISTORY_DEVICE));
        c.history_drop_unchanged();
        assert_eq!(c.history_last(), None);
        assert!(sets(&t).is_empty() && c.history_begin().is_none());
        // Controls that were never read cannot be gone back to
        c.history_record(HISTORY_CONTROLS);
        assert_eq!(c.history_last(), None);
    }

    #[test]
    fn undo_writes_only_what_differs() {
        let (mut c, t) = core();
        c.history_record(HISTORY_DEVICE);
        c.set_save_policy(1, 9).unwrap();
        c.set_startup_volume(1, -30.0).unwrap();
        c.set_source_name(2, "Télé").unwrap();
        let before = sets(&t).len();
        assert_eq!(undo_device(&mut c), Vec::<String>::new());
        assert_eq!(sets(&t)[before..], [
            (vc::STORE::SAVE_POLICY.id, 0, vec![0, 3]),
            (vc::ROUTE::STARTUP_VOLUME.id, 0, [&[0u8][..], &(-20.0f32).to_le_bytes()].concat()),
            (vc::INPUT::SOURCE_NAME.id, 2, vec![0; 32]),
        ]);
        assert_eq!(c.history_last(), None);
    }

    /// What the device refuses is named, and nothing is recorded meanwhile.
    #[test]
    fn a_refused_undo_is_named() {
        let (mut c, t) = core();
        c.history_record(HISTORY_DEVICE);
        c.set_save_policy(1, 9).unwrap();
        *t.answer.lock().unwrap() = Box::new(|_| Err(VcStatus::VcState));
        assert_eq!(undo_device(&mut c), ["When settings are saved was refused"]);
        assert_eq!((c.saving.policy_mode, c.saving.policy_seconds), (1, 9), "still what the device holds");
        c.history.undoing = true;
        c.history_record(HISTORY_DEVICE);
        assert_eq!(c.history_last(), None);
    }

    /// Undo leaves the input source alone.
    #[test]
    fn wiring_goes_back_without_the_input_source() {
        let (mut c, t) = core();
        c.state.mck_multiplier = 0;
        c.history_record(HISTORY_WIRING);
        c.state.mck_multiplier = 1;
        c.state.input_source = crate::protocol::INPUT_SOURCE_SPDIF;
        c.state.decode_config = [1, 2, 0];
        let Some(Entry::Wiring(io, decode)) = c.history_begin() else { panic!() };
        c.restore_wiring(*io, decode);
        let ids: Vec<u16> = sets(&t).into_iter().map(|s| s.0).collect();
        assert!(ids.contains(&vc::INPUT::DECODE_CONFIG.id) && !ids.contains(&vc::INPUT::SOURCE.id), "{ids:x?}");
        assert_eq!((c.state.mck_multiplier, c.state.input_source), (0, crate::protocol::INPUT_SOURCE_SPDIF));
    }
}
