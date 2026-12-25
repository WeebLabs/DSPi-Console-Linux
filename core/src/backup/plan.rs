//! The parts of a device restore that need no device: options, the report,
//! timing, and the order it runs in (macOS `DeviceRestorePlanner`,
//! `DeviceRestoreReport`).

use serde_json::{json, Value};
use std::time::Duration;

use super::document::*;

pub const SLOT_COUNT: i64 = 10;

/// What a restore writes. Everything is on by default; a section the backup
/// lacks is left alone whatever its option says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestoreOptions {
    /// The stored presets and the startup preset.
    pub presets: bool,
    /// Remove presets the device has in slots the backup leaves empty. Only
    /// with `presets`.
    pub remove_presets_not_in_backup: bool,
    /// Pins, clocks, inputs and outputs, limiters, decoding and the DAC mute,
    /// and the wiring of presets with their own.
    pub hardware_io: bool,
    /// The board and input names, LG Sound Sync, when settings are saved, the
    /// master volume and the output latency.
    pub device_settings: bool,
    pub control_surfaces: bool,
    pub control_interfaces: bool,
    pub wireless: bool,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        RestoreOptions {
            presets: true,
            remove_presets_not_in_backup: true,
            hardware_io: true,
            device_settings: true,
            control_surfaces: true,
            control_interfaces: true,
            wireless: true,
        }
    }
}

/// What a restore did, so the user is told rather than left to compare.
#[derive(Clone, Debug, Default)]
pub struct RestoreReport {
    /// Nothing was written: another console holds the device.
    pub lock_refused: bool,
    /// Why it stopped early; None when it ran to its end.
    pub aborted: Option<String>,
    /// The user stopped it.
    pub cancelled: bool,
    /// The device was muted meanwhile; false on firmware that has no such mute.
    pub muted: bool,
    /// A step that writes to the device had started.
    pub wrote_anything: bool,
    /// `"Movies" (slot 3)`, in the order they were written.
    pub presets_restored: Vec<String>,
    /// The same for those removed because the backup left their slots empty.
    pub presets_removed: Vec<String>,
    pub settings_restored: Vec<String>,
    /// It stopped: what became of the device's own settings, as a sentence.
    pub settings_put_back: Option<&'static str>,
    /// Everything left out, refused or not confirmed.
    pub skipped: Vec<String>,
}

fn add(list: &mut Vec<String>, line: String) {
    if !list.contains(&line) {
        list.push(line);
    }
}

impl RestoreReport {
    pub fn completed(&self) -> bool {
        !self.lock_refused && !self.cancelled && self.aborted.is_none()
    }
    pub fn skip(&mut self, line: impl Into<String>) {
        add(&mut self.skipped, line.into());
    }
    pub fn restored(&mut self, what: impl Into<String>) {
        add(&mut self.settings_restored, what.into());
    }

    /// The report as the C ABI hands it to the UI.
    pub fn to_json(&self) -> Value {
        json!({
            "lockRefused": self.lock_refused, "completed": self.completed(), "cancelled": self.cancelled,
            "aborted": self.aborted, "muted": self.muted, "wroteAnything": self.wrote_anything, "presetsRestored": self.presets_restored,
            "presetsRemoved": self.presets_removed, "settingsRestored": self.settings_restored, "settingsPutBack": self.settings_put_back, "skipped": self.skipped,
        })
    }
}

/// How long each wait may take. A board behind a DSPi Link hub gets more
/// time for every round trip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// A preset load or reset, until its re-read has landed.
    pub reload: Duration,
    /// A load's input source switch, which follows its re-read.
    pub source_settle: Duration,
    /// Writes in flight before a save snapshots the state.
    pub write_settle: Duration,
    /// A deferred flash write showing in the directory.
    pub flash: Duration,
    /// Hubs drop a lock after 60 s (spec 7.7).
    pub lock_renew_after: Duration,
    /// A restored preset's input source reading back active before its save.
    pub source_land: Duration,
}

impl Timing {
    pub const USB: Timing = Timing {
        reload: Duration::from_secs(8),
        source_settle: Duration::from_millis(1500),
        write_settle: Duration::from_millis(150),
        flash: Duration::from_secs(5),
        lock_renew_after: Duration::from_secs(20),
        source_land: Duration::from_secs(4),
    };
    pub const NETWORK: Timing = Timing {
        reload: Duration::from_secs(20),
        source_settle: Duration::from_millis(2500),
        write_settle: Duration::from_millis(600),
        flash: Duration::from_secs(12),
        lock_renew_after: Duration::from_secs(20),
        source_land: Duration::from_secs(8),
    };
}

/// One phase of a restore, in the order they run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Clear the controls and turn off the UART / I2C control interfaces and
    /// the DAC mute, so the pin writes are not refused for a pin one of them
    /// still holds. Each comes back from the backup later.
    ReleasePins,
    /// Names, LG Sound Sync and when settings are saved.
    DeviceSettings,
    /// The inputs before the presets, so a preset finds the one it plays from
    /// switched on.
    Wireless,
    Wiring,
    MasterVolume,
    /// The slot.
    Preset(i64),
    RemovePreset(i64),
    /// The unsaved changes of a file of the older format.
    UnsavedChanges,
    Startup,
    DacMute,
    ControlSurfaces,
    ControlInterfaces,
    /// Last: options the device refuses while an output slot is PWM depend on
    /// the slot types.
    OutputLatency,
}

impl Step {
    /// Share of the progress bar: a preset is a reset, a full import and a
    /// flash save; most other steps are one write.
    pub fn weight(&self) -> u32 {
        match self {
            Step::Preset(_) => 8,
            Step::Wiring | Step::ControlSurfaces | Step::UnsavedChanges => 3,
            _ => 1,
        }
    }
}

/// The backed-up presets to restore, in order: valid slots only, the first
/// entry for a repeated slot, ascending, and the active slot last so it is the
/// one left loaded (a save makes its slot active).
pub fn preset_order(doc: &BackupDocument) -> Vec<&BackupPreset> {
    let mut out: Vec<&BackupPreset> = Vec::new();
    for p in &doc.presets {
        if (0..SLOT_COUNT).contains(&p.slot) && !out.iter().any(|o| o.slot == p.slot) {
            out.push(p);
        }
    }
    out.sort_by_key(|p| (Some(p.slot) == doc.device.active_slot, p.slot));
    out
}

/// Slots the device has a preset in and the backup leaves empty. None for a
/// backup without presets: that says nothing about the device's.
pub fn slots_to_remove(doc: &BackupDocument, occupied: u16) -> Vec<i64> {
    if preset_order(doc).is_empty() {
        return vec![];
    }
    let kept = |s: &i64| doc.kept_slots.contains(s) || doc.presets.iter().any(|p| p.slot == *s);
    (0..SLOT_COUNT).filter(|s| occupied & 1 << s != 0 && !kept(s)).collect()
}

/// Every phase the backup has something for and `options` ask for. `occupied`
/// has a bit per slot with a preset on the device.
pub fn steps(doc: &BackupDocument, options: &RestoreOptions, occupied: u16) -> Vec<Step> {
    let d = &doc.device;
    let mut steps = Vec::new();
    let mut add = |on: bool, step: Step| if on { steps.push(step) };
    let controls = options.control_surfaces && doc.control_surfaces.is_some();
    let interfaces = options.control_interfaces && doc.control_interfaces.is_some();
    let dac_mute = options.hardware_io && d.dac_mute.is_some();
    let wireless = doc.wireless.as_ref().is_some_and(|w| !w.restore_settings().is_empty() || w.vban_stream_name.is_some());
    let volume = doc.master_volume_db().is_some() || doc.startup_volume().is_some();

    add(controls || interfaces || dac_mute, Step::ReleasePins);
    add(options.device_settings, Step::DeviceSettings);
    add(options.wireless && wireless, Step::Wireless);
    add(options.hardware_io && doc.wiring().is_some(), Step::Wiring);
    add(options.device_settings && volume, Step::MasterVolume);
    if options.presets {
        for p in preset_order(doc) {
            add(true, Step::Preset(p.slot));
        }
        if options.remove_presets_not_in_backup {
            for slot in slots_to_remove(doc, occupied) {
                add(true, Step::RemovePreset(slot));
            }
        }
        add(doc.unsaved.is_some(), Step::UnsavedChanges);
        add(d.startup_mode.is_some() || d.default_slot.is_some(), Step::Startup);
    }
    add(dac_mute, Step::DacMute);
    add(controls, Step::ControlSurfaces);
    add(interfaces, Step::ControlInterfaces);
    add(options.device_settings && d.output_latency_id.is_some(), Step::OutputLatency);
    steps
}
