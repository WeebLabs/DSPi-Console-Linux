//! The parts of a device backup that need no device: options, the report,
//! timing, and the order a restore runs in (the Windows Console's
//! `DeviceBackupPlan.cs`).

use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use super::document::*;

/// What a restore writes. Everything is on by default; a section the backup
/// lacks is left alone whatever its option says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestoreOptions {
    /// The stored presets, the startup slot, the persistence modes, the
    /// active preset and its unsaved changes, and the saved master volume.
    pub presets: bool,
    /// Remove presets the device has in slots the backup leaves empty. Only
    /// with `presets`.
    pub remove_presets_not_in_backup: bool,
    /// Output pins and types, clocking, input wiring, limiters and decode
    /// settings. When off, every restored preset keeps this board's wiring.
    pub hardware_io: bool,
    /// The board name, the input source names and the output latency.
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

/// Lines in first-seen order; a repeated one gains a count.
#[derive(Clone, Debug, Default)]
struct CountedLines {
    order: Vec<String>,
    counts: HashMap<String, usize>,
}

impl CountedLines {
    fn add(&mut self, line: String) {
        if let Some(n) = self.counts.get_mut(&line) {
            *n += 1;
            return;
        }
        self.counts.insert(line.clone(), 1);
        self.order.push(line);
    }
    fn len(&self) -> usize {
        self.order.len()
    }
    fn lines(&self) -> Vec<String> {
        self.order
            .iter()
            .map(|l| match self.counts[l] {
                n if n > 1 => format!("{l} ({n} times)"),
                _ => l.clone(),
            })
            .collect()
    }
}

/// What a restore did, so the user is told rather than left to compare.
/// Lines repeated across presets are folded together.
#[derive(Clone, Debug, Default)]
pub struct RestoreReport {
    /// Nothing was written: another console holds the device.
    pub lock_refused: bool,
    /// Every step ran (some may still have been skipped or refused).
    pub completed: bool,
    /// The user cancelled. Steps already done stay done.
    pub cancelled: bool,
    /// Why the restore stopped early; None when it completed or was cancelled.
    pub abort_reason: Option<String>,
    /// A step that writes to the device had started.
    pub wrote_anything: bool,
    /// Presets written, by display name.
    pub presets_restored: Vec<String>,
    /// Presets removed because the backup left their slots empty.
    pub presets_removed: Vec<String>,
    /// The input-pair links of the last preset document applied (app state
    /// the documents carry; Windows sets them per applied document), for the
    /// GUI to take on. None when no applied document had them.
    pub input_links: Option<u8>,
    skipped: CountedLines,
    failed: CountedLines,
    notes: CountedLines,
    preset_skips: Vec<(String, Vec<String>)>,
}

impl RestoreReport {
    /// Settings the backup has that this device or firmware can't take.
    pub fn skipped(&self) -> Vec<String> {
        self.skipped.lines()
    }
    /// Writes the device refused or never confirmed.
    pub fn failed(&self) -> Vec<String> {
        self.failed.lines()
    }
    /// Anything else the user should know.
    pub fn notes(&self) -> Vec<String> {
        self.notes.lines()
    }
    /// Per-preset skips, one line per distinct reason.
    pub fn preset_skips(&self) -> Vec<String> {
        self.preset_skips.iter().map(|(l, p)| fold_preset_skip(l, p)).collect()
    }
    pub fn has_problems(&self) -> bool {
        self.lock_refused || self.abort_reason.is_some() || self.failed.len() > 0 || self.skipped.len() > 0
            || !self.preset_skips.is_empty()
    }
    pub fn skip(&mut self, line: impl Into<String>) {
        self.skipped.add(line.into());
    }
    pub fn fail(&mut self, line: impl Into<String>) {
        self.failed.add(line.into());
    }
    pub fn note(&mut self, line: impl Into<String>) {
        self.notes.add(line.into());
    }
    /// A skip that belongs to one preset. The same reason from several
    /// presets becomes one line.
    pub fn add_preset_skip(&mut self, preset: &str, line: &str) {
        for (existing, presets) in &mut self.preset_skips {
            if existing != line {
                continue;
            }
            if !presets.iter().any(|p| p == preset) {
                presets.push(preset.to_string());
            }
            return;
        }
        self.preset_skips.push((line.to_string(), vec![preset.to_string()]));
    }

    /// The report as the C ABI hands it to the UI.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(ReportJson {
            lock_refused: self.lock_refused,
            completed: self.completed,
            cancelled: self.cancelled,
            abort_reason: self.abort_reason.clone(),
            wrote_anything: self.wrote_anything,
            presets_restored: self.presets_restored.clone(),
            presets_removed: self.presets_removed.clone(),
            input_links: self.input_links,
            preset_skips: self.preset_skips(),
            skipped: self.skipped(),
            failed: self.failed(),
            notes: self.notes(),
            has_problems: self.has_problems(),
        })
        .unwrap_or(Value::Null)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportJson {
    lock_refused: bool,
    completed: bool,
    cancelled: bool,
    abort_reason: Option<String>,
    wrote_anything: bool,
    presets_restored: Vec<String>,
    presets_removed: Vec<String>,
    input_links: Option<u8>,
    preset_skips: Vec<String>,
    skipped: Vec<String>,
    failed: Vec<String>,
    notes: Vec<String>,
    has_problems: bool,
}

/// "Movies: X" for one preset, "X (in 3 presets: A, B, C)" for several,
/// naming at most three.
pub fn fold_preset_skip(line: &str, presets: &[String]) -> String {
    if presets.len() == 1 {
        return format!("{}: {line}", presets[0]);
    }
    const NAMED: usize = 3;
    let mut names = presets.iter().take(NAMED).cloned().collect::<Vec<_>>().join(", ");
    if presets.len() > NAMED {
        names += &format!(" and {} more", presets.len() - NAMED);
    }
    format!("{line} (in {} presets: {names})", presets.len())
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

/// The device a restore writes to, as read when it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub slot_count: usize,
    pub occupied_mask: u16,
    pub active_slot: i64,
    pub output_config_mode: u8,
    pub master_volume_mode: u8,
    pub startup_mode: u8,
    pub default_slot: u8,
    pub can_set_output_config_mode: bool,
    pub can_set_master_volume_mode: bool,
    pub can_save_master_volume: bool,
    pub can_save_output_config: bool,
    pub can_set_startup: bool,
    pub can_factory_reset: bool,
    pub can_save_presets: bool,
    pub can_load_presets: bool,
    pub can_delete_presets: bool,
}

impl Default for Target {
    fn default() -> Self {
        Target {
            slot_count: 10,
            occupied_mask: 0,
            active_slot: 0,
            output_config_mode: 1,
            master_volume_mode: 0,
            startup_mode: 0,
            default_slot: 0,
            can_set_output_config_mode: true,
            can_set_master_volume_mode: true,
            can_save_master_volume: true,
            can_save_output_config: true,
            can_set_startup: true,
            can_factory_reset: true,
            can_save_presets: true,
            can_load_presets: true,
            can_delete_presets: true,
        }
    }
}

impl Target {
    pub fn is_occupied(&self, slot: i64) -> bool {
        (0..16).contains(&slot) && self.occupied_mask & (1 << slot) != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    /// STORE.OUTPUT_CONFIG_MODE (value).
    OutputConfigMode,
    /// ROUTE.MASTER_VOLUME_MODE (value).
    MasterVolumeMode,
    /// The radio settings inputs depend on (Bluetooth, AirPlay).
    WirelessInputs,
    /// Independent output-config mode: the device-wide IO, applied once from
    /// `document` before the presets.
    IndependentOutputConfig,
    /// The independent-mode startup master volume (db).
    SavedMasterVolume,
    /// Reset, apply the preset's document, save it to its slot.
    RestorePreset,
    /// Delete `slot`.
    RemovePreset,
    /// STORE.STARTUP (value = mode, slot = default slot).
    StartupSlot,
    /// Load `slot`, the backup's active preset.
    LoadActivePreset,
    /// Apply `document` (the backup's unsaved state) and leave it unsaved.
    ApplyUnsavedChanges,
    /// The live master volume in independent mode (db).
    IndependentMasterVolume,
    /// STORE.OUTPUT_CONFIG_SAVE of the live IO.
    SaveOutputConfig,
    /// Board name, input source names, output latency.
    DeviceSettings,
    /// Control Surfaces, control interfaces and the network part of wireless.
    OtherSections,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub kind: StepKind,
    pub slot: i64,
    pub value: i64,
    pub db: f32,
    pub preset: Option<BackupPreset>,
    pub document: Option<Value>,
}

impl Step {
    pub fn new(kind: StepKind) -> Self {
        Step { kind, slot: -1, value: 0, db: 0.0, preset: None, document: None }
    }
    /// Share of the progress bar: a preset is a reset, a full apply and a
    /// flash save; most other steps are one write.
    pub fn weight(&self) -> u32 {
        match self.kind {
            StepKind::RestorePreset => 8,
            StepKind::LoadActivePreset | StepKind::ApplyUnsavedChanges | StepKind::IndependentOutputConfig => 3,
            _ => 1,
        }
    }
}

/// A preset document's channel list is not empty.
pub fn has_channels(doc: &Value) -> bool {
    doc.get("channels").and_then(Value::as_array).is_some_and(|a| !a.is_empty())
}

/// A preset document's `global.masterVolumeDb` (0 when absent).
pub fn master_volume_of(doc: &Value) -> f32 {
    doc.get("global").and_then(|g| g.get("masterVolumeDb")).and_then(Value::as_f64).unwrap_or(0.0) as f32
}

/// The order a restore runs in, and what it leaves out. Pure: it reads the
/// backup, the options and what the target reported, and notes in the report
/// every part it can't restore.
///
/// The modes come first, since they decide what a preset save stores and what
/// a load or reset touches; then the radio settings inputs depend on. In
/// independent output-config mode the device-wide IO is applied before the
/// presets. The saved master volume goes early too. Then each preset,
/// removals, the startup slot, the active preset and its unsaved changes,
/// and the independent values that a preset load must not clobber.
pub fn build(doc: &BackupDocument, options: &RestoreOptions, target: &Target, report: &mut RestoreReport) -> Vec<Step> {
    let mut steps = Vec::new();
    let dir = doc.directory.as_ref();
    let presets = options.presets;
    let slots = target.slot_count as i64;

    // ── Persistence modes ──
    let mut io_mode = target.output_config_mode;
    let mut volume_mode = target.master_volume_mode;
    if let (true, Some(om)) = (presets, dir.and_then(|d| d.output_config_mode)) {
        let want = (om == 1) as u8; // the firmware stores anything else as independent
        if want != io_mode {
            if target.can_set_output_config_mode {
                steps.push(Step { value: want as i64, ..Step::new(StepKind::OutputConfigMode) });
                io_mode = want;
            } else {
                report.skip("Output configuration mode (not supported by this firmware)");
            }
        }
    }
    if let (true, Some(mm)) = (presets, dir.and_then(|d| d.master_volume_mode)) {
        let want = (mm == 1) as u8;
        if want != volume_mode {
            if target.can_set_master_volume_mode {
                steps.push(Step { value: want as i64, ..Step::new(StepKind::MasterVolumeMode) });
                volume_mode = want;
            } else {
                report.skip("Master volume mode (not supported by this firmware)");
            }
        }
    }

    // Bluetooth and AirPlay before anything selects an input.
    if options.wireless && doc.wireless.is_some() {
        steps.push(Step::new(StepKind::WirelessInputs));
    }

    // The state the device-wide values come from: what was live when the
    // backup was taken, else the active preset, else the first one.
    let mut restorable = if presets { restorable_presets(doc, target, report) } else { Vec::new() };
    let active_preset = dir
        .and_then(|d| d.active_slot)
        .and_then(|a| doc.presets.as_ref()?.iter().rev().find(|p| p.slot == a && p.document.is_some()));
    let live_source: Option<&Value> = doc
        .live
        .as_ref()
        .or_else(|| active_preset.and_then(|p| p.document.as_ref()))
        .or_else(|| doc.presets.as_ref()?.iter().find(|p| p.document.is_some())?.document.as_ref());

    // In with-preset mode the wiring lives in each preset, so without the
    // presets there is nothing to put it in.
    if options.hardware_io && !presets && io_mode == 1 && live_source.is_some() {
        report.skip(
            "Hardware configuration (this device stores it with each preset, so it is restored with \
             the presets; tick Presets as well to restore it)",
        );
    }
    let independent_io = options.hardware_io && io_mode == 0 && live_source.is_some();
    if independent_io {
        steps.push(Step { document: live_source.cloned(), ..Step::new(StepKind::IndependentOutputConfig) });
    }
    if let (true, Some(saved)) = (presets, dir.and_then(|d| d.saved_master_volume_db)) {
        if target.can_save_master_volume {
            steps.push(Step { db: saved, ..Step::new(StepKind::SavedMasterVolume) });
        } else {
            report.skip("Saved master volume (not supported by this firmware)");
        }
    }

    // ── Presets ──
    if !restorable.is_empty() {
        if !target.can_save_presets {
            report.skip("Presets (saving presets is not supported by this firmware)");
            restorable.clear();
        } else {
            if !target.can_factory_reset {
                report.note(
                    "This firmware cannot reset its live settings, so each preset was written over the one \
                     before it; a setting the backup does not carry may have carried over.",
                );
            }
            for p in order_for_saving(&restorable, target.active_slot) {
                steps.push(Step { slot: p.slot, preset: Some(p.clone()), ..Step::new(StepKind::RestorePreset) });
            }
        }
    }
    if presets && options.remove_presets_not_in_backup && doc.presets.is_some() && target.can_save_presets {
        for slot in slots_to_remove(doc, target) {
            if target.can_delete_presets {
                steps.push(Step { slot, ..Step::new(StepKind::RemovePreset) });
            } else {
                report.skip(format!("Removing preset {} (not supported by this firmware)", slot + 1));
            }
        }
    }

    // ── Directory ──
    if let (true, Some(d)) = (presets, dir) {
        if d.startup_mode.is_some() || d.default_slot.is_some() {
            let mode = d.startup_mode.unwrap_or(target.startup_mode as i64);
            let def = d.default_slot.unwrap_or(target.default_slot as i64);
            if !(mode == 0 || mode == 1) {
                report.skip(format!("Startup preset (startup mode {mode} is not known to this firmware)"));
            } else if def < 0 || def >= slots {
                report.skip(format!("Startup preset (slot {} is beyond this device's {slots} preset slots)", def + 1));
            } else if mode != target.startup_mode as i64 || def != target.default_slot as i64 {
                if target.can_set_startup {
                    steps.push(Step { slot: def, value: mode, ..Step::new(StepKind::StartupSlot) });
                } else {
                    report.skip("Startup preset (not supported by this firmware)");
                }
            }
        }
    }
    let mut active_loaded = false;
    if let (true, Some(active)) = (presets, dir.and_then(|d| d.active_slot)) {
        if active < 0 || active >= slots {
            report.skip(format!("Active preset (slot {} is beyond this device's {slots} preset slots)", active + 1));
        } else if !target.can_load_presets {
            report.skip("Active preset (loading presets is not supported by this firmware)");
        } else {
            steps.push(Step { slot: active, ..Step::new(StepKind::LoadActivePreset) });
            active_loaded = true;
        }
    }
    if let (true, Some(live)) = (presets, &doc.live) {
        if active_loaded {
            steps.push(Step { document: Some(live.clone()), ..Step::new(StepKind::ApplyUnsavedChanges) });
        } else {
            report.skip("Unsaved changes (the preset they belong to could not be selected)");
        }
    }

    // ── Device-wide values a load must not clobber ──
    if let (true, 0, Some(src)) = (presets, volume_mode, live_source) {
        steps.push(Step { db: master_volume_of(src), ..Step::new(StepKind::IndependentMasterVolume) });
    }
    if independent_io {
        if target.can_save_output_config {
            steps.push(Step::new(StepKind::SaveOutputConfig));
        } else {
            report.skip(
                "Saving the output configuration (not supported by this firmware); \
                 it was applied but lasts only until the device restarts",
            );
        }
    }
    if options.device_settings && doc.device_settings.is_some() {
        steps.push(Step::new(StepKind::DeviceSettings));
    }
    if options.control_surfaces || options.control_interfaces || options.wireless {
        steps.push(Step::new(StepKind::OtherSections));
    }
    steps
}

/// The backup's presets this device can take, one per slot (the last wins if
/// a hand-edited file repeats one). The rest are reported.
pub fn restorable_presets(doc: &BackupDocument, target: &Target, report: &mut RestoreReport) -> Vec<BackupPreset> {
    let mut by_slot: BTreeMap<i64, BackupPreset> = BTreeMap::new();
    for p in doc.presets.iter().flatten() {
        if p.slot < 0 || p.slot >= target.slot_count as i64 {
            report.skip(format!(
                "Preset \"{}\" (slot {} is beyond this device's {} preset slots)",
                p.display_name(),
                p.slot + 1,
                target.slot_count
            ));
            continue;
        }
        if !p.document.as_ref().is_some_and(has_channels) {
            report.skip(format!("Preset \"{}\" (the backup holds no settings for it)", p.display_name()));
            continue;
        }
        if by_slot.contains_key(&p.slot) {
            report.note(format!("The backup lists preset slot {} more than once; the last one was used.", p.slot + 1));
        }
        by_slot.insert(p.slot, p.clone());
    }
    by_slot.into_values().collect()
}

/// Slot order for saving. A save is confirmed by the directory showing its
/// slot occupied and active, which says nothing if the slot already was both:
/// so the device's active slot is not saved first when another can go first.
pub fn order_for_saving(presets: &[BackupPreset], device_active_slot: i64) -> Vec<BackupPreset> {
    let mut ordered = presets.to_vec();
    ordered.sort_by_key(|p| p.slot);
    if ordered.len() >= 2 && ordered[0].slot == device_active_slot {
        let first = ordered.remove(0);
        ordered.push(first);
    }
    ordered
}

/// What a restored preset's "independent master volume" skip becomes.
pub fn master_volume_skip(line: &str, backup_master_volume_mode: Option<i64>) -> Option<String> {
    match backup_master_volume_mode {
        Some(0) => None,
        Some(1) => Some(
            "Master volume (this device keeps one master volume for every preset, so the presets' own master \
             volumes could not be restored)"
                .into(),
        ),
        _ => Some(line.to_string()),
    }
}

/// The backup's own warnings about values a preset stores but a load does
/// not bring back while the device runs in independent mode.
pub fn dormant_value_warnings(master_volume_mode: i64, output_config_mode: i64, preset_count: usize) -> Vec<String> {
    let mut w = Vec::new();
    if preset_count == 0 {
        return w;
    }
    if master_volume_mode == 0 {
        w.push(
            "This device uses one master volume for all presets, so the master volume each preset keeps \
             for per-preset mode could not be read; every preset here holds the device's master volume."
                .into(),
        );
    }
    if output_config_mode == 0 {
        w.push(
            "This device uses one hardware configuration for all presets, so the wiring each preset keeps \
             for per-preset mode could not be read; every preset here holds the device's hardware configuration."
                .into(),
        );
    }
    w
}

/// Occupied slots on the device that the backup leaves empty. A slot the
/// backup had but could not read, or lists without settings, is kept.
pub fn slots_to_remove(doc: &BackupDocument, target: &Target) -> Vec<i64> {
    let mut keep: HashSet<i64> = HashSet::new();
    for p in doc.presets.iter().flatten() {
        keep.insert(p.slot);
    }
    for &s in doc.directory.as_ref().and_then(|d| d.occupied_slots.as_ref()).into_iter().flatten() {
        keep.insert(s);
    }
    (0..target.slot_count as i64).filter(|&s| target.is_occupied(s) && !keep.contains(&s)).collect()
}
