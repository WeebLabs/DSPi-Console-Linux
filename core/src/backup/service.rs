//! Backing up and restoring a device (the Windows Console's
//! `DeviceBackupService.cs`). The Control Surfaces, control interface and
//! radio sections are in `sections.rs`.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use crate::pinio::input_source_title;
use crate::presetfile::{self, ImportReport, IMPORT_HARDWARE, IMPORT_IO_ONLY, IMPORT_VOLUMES};
use crate::protocol::*;
use crate::registry::vc;
use crate::types::{decode_name, sanitize_name, MAX_PRESETS};
use crate::DspiCore;

use super::devio::{lock_refused_message, master_volume_wire_value, Ctx, Lease, Stop, R, SLOT_COUNT};
use super::document::*;
use super::plan::{self, RestoreOptions, RestoreReport, Step, StepKind, Target};
use super::radio_plan::WirelessPart;
use super::sections;
use super::{Cancel, CoreAccess, Progress};

const UNSAVED_CHANGES_NAME: &str = "Unsaved changes";
/// `PresetFileService.IndependentMasterVolumeSkip`, as `presetfile` words it.
pub const INDEPENDENT_MASTER_VOLUME_SKIP: &str = "Master volume (device is in independent master-volume mode)";
const REFUSED_SUFFIX: &str = " (refused by the device)";
const LOCK_REASON_BACKUP: &str = "Backing up the device";
const LOCK_REASON_RESTORE: &str = "Restoring a device backup";

/// What the caller adds to a backup: the app's version and the input pair
/// links (app state the preset documents carry).
#[derive(Clone, Debug)]
pub struct CaptureInput {
    pub app_version: String,
    pub links: u8,
}

/// A backup that did not finish (`DeviceBackupException`, or a cancel).
#[derive(Clone, Debug, Default)]
pub struct CaptureError {
    pub message: String,
    /// Set when the backup is complete but the device could not be put back
    /// as it was: the file can still be saved.
    pub document: Option<BackupDocument>,
    /// Another console holds the device; nothing was read.
    pub lock_refused: bool,
    pub cancelled: bool,
}

impl CaptureError {
    fn new(message: impl Into<String>) -> Self {
        CaptureError { message: message.into(), ..Default::default() }
    }
    fn from_stop(s: Stop) -> Self {
        match s {
            Stop::Cancelled => CaptureError { message: "The backup was cancelled.".into(), cancelled: true, ..Default::default() },
            Stop::Io(m) => CaptureError::new(m),
        }
    }
}

/// The firmware version as the Windows Console writes it ("1.1.7",
/// "1.1.7 beta 3", "1.1.6 early beta"), so a backup's provenance compares
/// alike whichever Console made it.
pub fn firmware_text(s: &crate::state::DspState) -> Option<String> {
    if s.fw_major == 0 && s.fw_minor == 0 && s.fw_patch == 0 {
        return None;
    }
    let base = format!("{}.{}.{}", s.fw_major, s.fw_minor, s.fw_patch);
    Some(match s.fw_beta {
        0 => base,
        FW_BETA_EARLY => format!("{base} early beta"),
        b => format!("{base} beta {b}"),
    })
}

fn name_text(raw: &[u8]) -> String {
    let n = decode_name(raw);
    let len = n.iter().position(|&b| b == 0).unwrap_or(n.len());
    String::from_utf8_lossy(&n[..len]).into_owned()
}

fn serial_of(c: &DspiCore) -> Option<String> {
    c.device_manager
        .remote_serial()
        .or_else(|| c.device_manager.selected_serial())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn dirty(c: &DspiCore) -> bool {
    // No baseline yet: nothing says the live state is the active preset's.
    c.baseline.is_none() || !c.preset_changes().is_empty()
}

fn lower_first(s: &str) -> String {
    let mut ch = s.chars();
    match ch.next() {
        Some(f) => f.to_lowercase().collect::<String>() + ch.as_str(),
        None => String::new(),
    }
}

// ── Backup ──────────────────────────────────────────────────────────

/// Read everything the device stores into a backup document. The device is
/// switched to each stored preset in turn and put back as it was after.
pub fn capture<A: CoreAccess>(a: &A, input: &CaptureInput, cancel: &Cancel, progress: &Progress) -> Result<BackupDocument, CaptureError> {
    let mut ctx = Ctx::new(a, cancel, progress);
    if !ctx.connected() {
        return Err(CaptureError::new("No DSPi is connected."));
    }
    ctx.report(0.0, "Waiting for the device");
    let Some(transport) = a.with(|c| c.device_manager.transport()) else {
        return Err(CaptureError::new("No DSPi is connected."));
    };
    match Lease::acquire(transport, LOCK_REASON_BACKUP, ctx.timing.lock_renew_after) {
        Some(l) => ctx.lease = Some(l),
        None => {
            return Err(CaptureError { message: lock_refused_message("back up"), lock_refused: true, ..Default::default() })
        }
    }

    // Edits still on their way must land on the state they were made to, not
    // on a preset the walk below loads.
    ctx.quiesce(ctx.timing.write_settle.max(Duration::from_millis(700)), true).map_err(CaptureError::from_stop)?;
    // The mute is a session value no preset holds; the put-back sets it as it was.
    let user_mute = ctx.read_user_mute();

    ctx.report(0.02, "Reading device settings");
    let Some(dir) = ctx.directory() else {
        return Err(CaptureError::new(ctx.disconnected_or("The device's preset list could not be read.")));
    };
    let slot_count = SLOT_COUNT;
    let original_active = if (dir.last_active as usize) < slot_count {
        dir.last_active as usize
    } else {
        (a.with(|c| c.state.active_preset_slot) as usize).min(slot_count - 1)
    };
    let occupied: Vec<usize> = (0..slot_count).filter(|&s| dir.occupied_mask & (1 << s) != 0).collect();
    let names: BTreeMap<usize, String> = occupied.iter().map(|&s| (s, ctx.preset_name(s))).collect();
    let saved_master = if ctx.implements(&vc::ROUTE::MASTER_VOLUME_SAVED, true) { ctx.saved_master_volume() } else { None };

    let (meta, device_settings) = a.with(|c| {
        let s = &c.state;
        let meta = BackupMeta {
            saved_utc: Some(utc_now()),
            app_version: Some(input.app_version.clone()),
            firmware_version: firmware_text(s),
            platform: Some(s.platform_name().to_string()),
            serial: serial_of(c),
            device_name: s.device_name_supported.then(|| name_text(&s.device_name)),
            wire_format_version: s.format_version as i64,
            warnings: None,
        };
        (meta, ())
    });
    let _ = device_settings;
    let mut doc = BackupDocument {
        meta,
        directory: Some(BackupDirectory {
            startup_mode: Some(dir.startup_mode as i64),
            default_slot: Some(dir.default_slot as i64),
            active_slot: Some(original_active as i64),
            output_config_mode: Some((dir.output_config_mode == 1) as i64),
            master_volume_mode: Some((dir.master_volume_mode == 1) as i64),
            saved_master_volume_db: saved_master,
            occupied_slots: Some(occupied.iter().map(|&s| s as i64).collect()),
        }),
        presets: Some(Vec::new()),
        device_settings: capture_device_settings(&ctx),
        ..Default::default()
    };

    // The live state: kept in the file when it is not just the active
    // preset, and needed below to put unsaved changes back either way.
    let active_occupied = occupied.contains(&original_active);
    let (live, was_dirty) = a.with(|c| (export_live(c, input), dirty(c)));
    let keep_live = was_dirty || !active_occupied;
    if keep_live {
        doc.live = Some(live.clone());
    }

    let mut warnings = plan::dormant_value_warnings(
        (dir.master_volume_mode == 1) as i64,
        (dir.output_config_mode == 1) as i64,
        occupied.len(),
    );
    if let Err(e) = sections::capture_sections(&mut ctx, &mut doc) {
        return Err(CaptureError::from_stop(e));
    }
    if let Some(added) = doc.meta.warnings.take() {
        warnings.extend(added);
    }

    // The active preset last: when nothing was unsaved, loading it is the
    // whole put-back.
    let mut order: Vec<usize> = occupied.iter().copied().filter(|&s| s != original_active).collect();
    if active_occupied {
        order.push(original_active);
    }
    let mut last_loaded: Option<usize> = None;
    let mut touched = false;
    let mut failure: Option<Stop> = None;
    let presets = doc.presets.get_or_insert_with(Vec::new);
    for (i, &slot) in order.iter().enumerate() {
        let step = (|| -> R<()> {
            ctx.check()?;
            ctx.keep_lock()?;
            let name = names.get(&slot).filter(|n| !n.is_empty()).cloned();
            let display = name.clone().unwrap_or_else(|| format!("Preset {}", slot + 1));
            ctx.report(
                0.05 + 0.85 * i as f64 / order.len() as f64,
                format!("Reading preset {} of {}: {display}", i + 1, order.len()),
            );
            touched = true;
            last_loaded = None;
            let result = ctx.load_settled(slot, ctx.timing.reload, ctx.timing.source_settle, true)?;
            if result != PRESET_OK {
                ctx.ensure_connected()?;
                warnings.push(format!("Preset {} \"{display}\" was not backed up: the device would not load it.", slot + 1));
                return Ok(());
            }
            // A slot whose stored data fails its check leaves the live state
            // as it was; only the active slot tells them apart.
            if !ctx.directory().is_some_and(|d| d.last_active as usize == slot) {
                ctx.ensure_connected()?;
                warnings.push(format!(
                    "Preset {} \"{display}\" was not backed up: the device did not stay on it after loading it (its \
                     stored data may be damaged, or a control on the device switched presets meanwhile).",
                    slot + 1
                ));
                return Ok(());
            }
            last_loaded = Some(slot);
            let document = a.with(|c| export_doc(c, name.as_deref().unwrap_or(""), input));
            presets.push(BackupPreset { slot: slot as i64, name: Some(name.unwrap_or_default()), document: Some(document) });
            Ok(())
        })();
        if let Err(e) = step {
            failure = Some(e);
            break;
        }
    }

    let mut put_back_problem: Option<String> = None;
    if touched {
        ctx.report(0.92, "Putting the device back as it was");
        put_back_problem = put_back(&ctx, original_active, last_loaded, keep_live.then_some(&live));
    }
    if let Some(mute) = ctx.restore_user_mute(user_mute) {
        put_back_problem = Some(match put_back_problem {
            None => mute,
            Some(p) => format!("{p} {mute}"),
        });
    }
    if let Some(p) = doc.presets.as_mut() {
        p.sort_by_key(|p| p.slot);
    }
    doc.meta.warnings = (!warnings.is_empty()).then_some(warnings);

    match failure {
        Some(Stop::Cancelled) => {
            let message = match &put_back_problem {
                None => "The backup was cancelled.".to_string(),
                Some(p) => format!("The backup was cancelled. {p}"),
            };
            return Err(CaptureError { message, cancelled: true, ..Default::default() });
        }
        Some(Stop::Io(m)) => {
            let message = format!("The backup could not be completed: {m}");
            return Err(CaptureError::new(match &put_back_problem {
                None => message,
                Some(p) => format!("{message} {p}"),
            }));
        }
        None => {}
    }
    if let Some(p) = put_back_problem {
        return Err(CaptureError {
            message: format!("The backup is complete, but {}", lower_first(&p)),
            document: Some(doc),
            ..Default::default()
        });
    }
    ctx.report(1.0, "Backup complete");
    Ok(doc)
}

fn export_doc(c: &DspiCore, name: &str, input: &CaptureInput) -> Value {
    let text = presetfile::export(&c.state, name, &input.app_version, input.links);
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

fn export_live(c: &DspiCore, input: &CaptureInput) -> Value {
    export_doc(c, "", input)
}

/// Back to the preset that was active, with the unsaved changes over it.
/// The problem in words, or None.
fn put_back<A: CoreAccess>(ctx: &Ctx<A>, original_active: usize, last_loaded: Option<usize>, live: Option<&Value>) -> Option<String> {
    let r = (|| -> R<Option<String>> {
        if last_loaded != Some(original_active) {
            let result = ctx.load_settled(original_active, ctx.timing.reload, ctx.timing.source_settle, false)?;
            if result != PRESET_OK {
                return Ok(Some(format!(
                    "Preset {} could not be selected again; select it from the preset menu.",
                    original_active + 1
                )));
            }
        }
        if let Some(live) = live {
            // In independent mode no load touched the wiring, so it is left
            // alone rather than rewritten.
            let hardware = ctx.a.with(|c| c.state.output_config_mode == 1);
            let options = IMPORT_VOLUMES | if hardware { IMPORT_HARDWARE } else { 0 };
            ctx.import(live, options)?;
            confirm_input_source(ctx, live);
            ctx.quiesce(ctx.timing.write_settle, false)?;
        }
        Ok(None)
    })();
    match r {
        Ok(p) => p,
        Err(e) => Some(format!(
            "The device could not be put back as it was ({}). Its stored presets are unchanged; unsaved changes may be lost.",
            e.message()
        )),
    }
}

fn capture_device_settings<A: CoreAccess>(ctx: &Ctx<A>) -> Option<BackupDeviceSettings> {
    // Bluetooth's name is read only on radio builds; on others it is unknown
    // rather than empty, so it is left out.
    let bluetooth = ctx.implements(&vc::RADIO::BT_CONFIG, true);
    let settings = ctx.a.with(|c| {
        let s = &c.state;
        let mut settings = BackupDeviceSettings::default();
        if s.device_name_supported {
            settings.device_name = Some(name_text(&s.device_name));
        }
        if s.source_names_supported {
            settings.input_source_names = Some(
                s.source_names
                    .iter()
                    .enumerate()
                    .filter(|(src, _)| *src != INPUT_SOURCE_BLUETOOTH as usize || bluetooth)
                    .map(|(src, n)| BackupSourceName { source: src as i64, name: name_text(n) })
                    .collect(),
            );
        }
        if s.latency_supported && s.latency.requested_id != 0 {
            settings.output_latency_id = Some(s.latency.requested_id as i64);
        }
        settings
    });
    (settings.device_name.is_some() || settings.input_source_names.is_some() || settings.output_latency_id.is_some())
        .then_some(settings)
}

// ── Restore ─────────────────────────────────────────────────────────

/// Write a backup to the connected device, as far as `options` and the
/// device allow; the report says what was done and what was not.
pub fn restore<A: CoreAccess>(a: &A, doc: &BackupDocument, options: RestoreOptions, cancel: &Cancel, progress: &Progress) -> RestoreReport {
    let mut report = RestoreReport::default();
    let mut ctx = Ctx::new(a, cancel, progress);
    if !ctx.connected() {
        report.abort_reason = Some("No DSPi is connected.".into());
        return report;
    }
    ctx.report(0.0, "Waiting for the device");
    let lease = a.with(|c| c.device_manager.transport()).and_then(|t| Lease::acquire(t, LOCK_REASON_RESTORE, ctx.timing.lock_renew_after));
    match lease {
        Some(l) => ctx.lease = Some(l),
        None => {
            report.lock_refused = true;
            report.abort_reason = Some(lock_refused_message("restore"));
            return report;
        }
    }

    let mut live_disturbed = false;
    let mut user_mute: Option<bool> = None;
    let run = (|| -> R<()> {
        ctx.quiesce(ctx.timing.write_settle.max(Duration::from_millis(700)), true)?;
        // The reset before each preset clears the mute; it is set back at the end.
        user_mute = ctx.read_user_mute();
        let Some(dir) = ctx.directory() else {
            return Err(Stop::Io(ctx.disconnected_or("The device's preset list could not be read.")));
        };
        let target = Target {
            slot_count: SLOT_COUNT,
            occupied_mask: dir.occupied_mask,
            active_slot: dir.last_active as i64,
            output_config_mode: (dir.output_config_mode == 1) as u8,
            master_volume_mode: (dir.master_volume_mode == 1) as u8,
            startup_mode: dir.startup_mode,
            default_slot: dir.default_slot,
            can_set_output_config_mode: ctx.implements(&vc::STORE::OUTPUT_CONFIG_MODE, false),
            can_set_master_volume_mode: ctx.implements(&vc::ROUTE::MASTER_VOLUME_MODE, false),
            can_save_master_volume: ctx.implements(&vc::ROUTE::MASTER_VOLUME_SAVE, false)
                && ctx.implements(&vc::ROUTE::MASTER_VOLUME_SAVED, true),
            can_save_output_config: ctx.implements(&vc::STORE::OUTPUT_CONFIG_SAVE, false),
            can_set_startup: ctx.implements(&vc::STORE::STARTUP, false),
            can_factory_reset: ctx.implements(&vc::STORE::FACTORY_RESET, false),
            can_save_presets: ctx.implements(&vc::STORE::PRESET_SAVE, false),
            can_load_presets: ctx.implements(&vc::STORE::PRESET_LOAD, false),
            can_delete_presets: ctx.implements(&vc::STORE::PRESET_DELETE, false),
        };
        note_provenance(&ctx, doc, &mut report);
        // This board's own wiring, for presets restored without the hardware
        // option in with-preset mode: the reset before each one returns the
        // wiring to defaults, and a preset must not be saved so.
        let board_io = a.with(|c| export_doc(c, "", &CaptureInput { app_version: String::new(), links: 0 }));
        let steps = plan::build(doc, &options, &target, &mut report);
        let total_weight = steps.iter().map(Step::weight).sum::<u32>().max(1);
        let mut done_weight = 0;
        let preset_count = steps.iter().filter(|s| s.kind == StepKind::RestorePreset).count();
        let mut preset_index = 0;
        for step in &steps {
            ctx.check()?;
            ctx.keep_lock()?;
            ctx.ensure_connected()?;
            if step.kind == StepKind::RestorePreset {
                preset_index += 1;
            }
            ctx.report(
                0.02 + 0.96 * done_weight as f64 / total_weight as f64,
                describe_step(&ctx, step, preset_index, preset_count),
            );
            live_disturbed |=
                matches!(step.kind, StepKind::RestorePreset | StepKind::ApplyUnsavedChanges | StepKind::RemovePreset);
            report.wrote_anything = true;
            run_step(&mut ctx, step, doc, &options, &mut report, &board_io)?;
            // From here the live state is the one the backup asked for.
            if matches!(step.kind, StepKind::LoadActivePreset | StepKind::ApplyUnsavedChanges) {
                live_disturbed = false;
            }
            done_weight += step.weight();
        }
        Ok(())
    })();
    match run {
        Ok(()) => report.completed = true,
        Err(Stop::Cancelled) => report.cancelled = true,
        Err(Stop::Io(m)) => report.abort_reason = Some(format!("The restore stopped: {m}")),
    }

    // Stopped half way through a preset: select the device's active preset
    // again so what plays is a stored preset rather than a mix.
    if !report.completed && live_disturbed && ctx.connected() {
        reselect_active_preset(&ctx, &mut report);
    }
    if report.wrote_anything {
        if let Some(problem) = ctx.restore_user_mute(user_mute) {
            report.fail(problem);
        }
    }
    ctx.report(1.0, if report.completed { "Restore complete" } else { "Restore stopped" });
    report
}

fn describe_step<A: CoreAccess>(ctx: &Ctx<A>, step: &Step, preset_index: usize, preset_count: usize) -> String {
    match step.kind {
        StepKind::OutputConfigMode => "Setting the output configuration mode".into(),
        StepKind::MasterVolumeMode => "Setting the master volume mode".into(),
        StepKind::WirelessInputs => "Restoring Bluetooth and AirPlay settings".into(),
        StepKind::IndependentOutputConfig => "Restoring the output configuration".into(),
        StepKind::SavedMasterVolume => "Restoring the saved master volume".into(),
        StepKind::RestorePreset => format!(
            "Writing preset {preset_index} of {preset_count}: {}",
            step.preset.as_ref().map(BackupPreset::display_name).unwrap_or_default()
        ),
        StepKind::RemovePreset => format!("Removing preset {}: {}", step.slot + 1, slot_name(ctx, step.slot)),
        StepKind::StartupSlot => "Setting the startup preset".into(),
        StepKind::LoadActivePreset => format!("Selecting preset {}", step.slot + 1),
        StepKind::ApplyUnsavedChanges => "Restoring unsaved changes".into(),
        StepKind::IndependentMasterVolume => "Restoring the master volume".into(),
        StepKind::SaveOutputConfig => "Saving the output configuration".into(),
        StepKind::DeviceSettings => "Restoring device settings".into(),
        StepKind::OtherSections => "Restoring Control Surfaces, control interfaces and wireless settings".into(),
    }
}

/// A slot's name, "Preset N" when it has none (the view model's
/// `GetPresetName`). Read from the device rather than the core's copy, which
/// is only as fresh as the UI last made it.
fn slot_name<A: CoreAccess>(ctx: &Ctx<A>, slot: i64) -> String {
    let name = if (0..MAX_PRESETS as i64).contains(&slot) { ctx.preset_name(slot as usize) } else { String::new() };
    if name.is_empty() { format!("Preset {}", slot + 1) } else { name }
}

fn fail_unless_gone<A: CoreAccess>(ctx: &Ctx<A>, report: &mut RestoreReport, line: impl Into<String>) -> R<()> {
    ctx.ensure_connected()?;
    report.fail(line);
    Ok(())
}

fn run_step<A: CoreAccess>(
    ctx: &mut Ctx<A>, step: &Step, doc: &BackupDocument, options: &RestoreOptions, report: &mut RestoreReport,
    board_io: &Value,
) -> R<()> {
    let t = ctx.timing;
    match step.kind {
        StepKind::WirelessInputs => {
            if let Some(w) = &doc.wireless {
                sections::restore_wireless(ctx, w, report, WirelessPart::Inputs)?;
            }
        }
        StepKind::OutputConfigMode => {
            let mode = step.value as u8;
            let ok = ctx.a.with(|c| c.set_output_config_mode(mode)).is_ok()
                && ctx.wait_directory(|d| (d.output_config_mode == 1) as u8 == mode, t.flash, true)?;
            if !ok {
                fail_unless_gone(ctx, report, "Output configuration mode (the device did not take it)")?;
            }
        }
        StepKind::MasterVolumeMode => {
            let mode = step.value as u8;
            let ok = ctx.a.with(|c| c.set_master_volume_mode(mode)).is_ok()
                && ctx.wait_directory(|d| (d.master_volume_mode == 1) as u8 == mode, t.flash, true)?;
            if !ok {
                fail_unless_gone(ctx, report, "Master volume mode (the device did not take it)")?;
            }
        }
        StepKind::IndependentOutputConfig => {
            if let Some(d) = &step.document {
                let applied = ctx.import(d, IMPORT_HARDWARE | IMPORT_IO_ONLY)?;
                for s in &applied.skipped {
                    match s.strip_suffix(REFUSED_SUFFIX) {
                        Some(w) => report.fail(format!("Output configuration: {w} (the device did not take it)")),
                        None => report.skip(format!("Output configuration: {s}")),
                    }
                }
            }
            ctx.quiesce(t.write_settle, true)?;
        }
        StepKind::SavedMasterVolume => {
            // The saved value is stored from the live one; the live value is
            // put back after, as the presets or the independent step set it anyway.
            let before = ctx.a.with(|c| c.state.master_volume_db);
            let stored = master_volume_wire_value(step.db);
            if !ctx.set_master_volume_now(stored) {
                fail_unless_gone(ctx, report, "Saved master volume (the device did not take it)")?;
            } else if !ctx.save_master_volume_settled(stored, t.flash)? {
                fail_unless_gone(ctx, report, "Saved master volume (the device did not store it)")?;
            }
            if (before - stored).abs() > 0.05 {
                ctx.set_master_volume_now(before);
            }
        }
        StepKind::RestorePreset => {
            if let Some(p) = &step.preset {
                restore_preset(ctx, p, doc, options, report, board_io)?;
            }
        }
        StepKind::RemovePreset => {
            let slot = step.slot as usize;
            let name = slot_name(ctx, step.slot);
            let result = ctx.delete_settled(slot, t.flash, t.source_settle, true)?;
            if result == PRESET_OK {
                report.presets_removed.push(name);
            } else {
                fail_unless_gone(ctx, report, format!("Removing preset {} \"{name}\" (the device refused)", slot + 1))?;
            }
        }
        StepKind::StartupSlot => {
            let (mode, slot) = (step.value as u8, step.slot as u8);
            let ok = ctx.a.with(|c| c.set_preset_startup(mode, slot)).is_ok()
                && ctx.wait_directory(|d| d.startup_mode == mode && d.default_slot == slot, t.flash, true)?;
            if !ok {
                fail_unless_gone(ctx, report, "Startup preset (the device did not take it)")?;
            }
        }
        StepKind::LoadActivePreset => {
            let slot = step.slot as usize;
            let backup_had_it =
                doc.presets.as_ref().is_some_and(|ps| ps.iter().any(|p| p.slot == step.slot && p.document.is_some()));
            let result = ctx.load_settled(slot, t.reload, t.source_settle, true)?;
            let check = ctx.directory();
            if result != PRESET_OK || !check.is_some_and(|d| d.last_active as usize == slot) {
                fail_unless_gone(ctx, report, format!("Selecting preset {} (the device would not load it)", slot + 1))?;
                return Ok(());
            }
            if !backup_had_it && ctx.a.with(|c| c.state.preset_occupied & (1 << slot) != 0) {
                report.note(format!(
                    "The backup's active preset slot {} was empty, but this device has a preset there; it was \
                     selected and the backup's unsaved changes, if any, were applied over it.",
                    slot + 1
                ));
            }
        }
        StepKind::ApplyUnsavedChanges => {
            if let Some(d) = &step.document {
                let hardware = options.hardware_io && ctx.a.with(|c| c.state.output_config_mode == 1);
                let applied =
                    ctx.import(d, IMPORT_VOLUMES | if hardware { IMPORT_HARDWARE } else { 0 })?;
                add_apply_report(report, UNSAVED_CHANGES_NAME, &applied, doc.directory.as_ref().and_then(|d| d.master_volume_mode));
                confirm_input_source(ctx, d);
                ctx.quiesce(t.write_settle, true)?;
            }
        }
        StepKind::IndependentMasterVolume => {
            let (mode, now) = ctx.a.with(|c| (c.state.master_volume_mode, c.state.master_volume_db));
            if mode == 0 && (now - master_volume_wire_value(step.db)).abs() > 0.05 && !ctx.set_master_volume_now(step.db) {
                fail_unless_gone(ctx, report, "Master volume (the device did not take it)")?;
            }
        }
        StepKind::SaveOutputConfig => {
            ctx.quiesce(t.write_settle, true)?;
            let status = ctx.save_output_config();
            if !matches!(status, Ok(PRESET_OK)) {
                fail_unless_gone(
                    ctx,
                    report,
                    "Saving the output configuration (the device refused; it lasts until the device restarts)",
                )?;
            }
        }
        StepKind::DeviceSettings => {
            if let Some(s) = &doc.device_settings {
                restore_device_settings(ctx, s, report)?;
            }
        }
        StepKind::OtherSections => sections::restore_sections(ctx, doc, options, report)?,
    }
    Ok(())
}

fn restore_preset<A: CoreAccess>(
    ctx: &mut Ctx<A>, preset: &BackupPreset, doc: &BackupDocument, options: &RestoreOptions, report: &mut RestoreReport,
    board_io: &Value,
) -> R<()> {
    let t = ctx.timing;
    let slot = preset.slot as usize;
    let name = preset.display_name();
    let bit = 1u16 << slot;
    let Some(document) = &preset.document else { return Ok(()) };
    // A save is confirmed by the slot showing occupied and active, which
    // proves nothing if it already is both; clear it first in that case.
    // Firmware that can't delete a slot is saved over unconfirmed.
    let Some(dir) = ctx.directory() else {
        return Err(Stop::Io(ctx.disconnected_or("The device's preset list could not be read.")));
    };
    let mut unconfirmed = false;
    if dir.occupied_mask & bit != 0 && dir.last_active as usize == slot {
        if !ctx.implements(&vc::STORE::PRESET_DELETE, false) {
            unconfirmed = true;
        } else if ctx.delete_settled(slot, t.flash, t.source_settle, true)? != PRESET_OK {
            fail_unless_gone(ctx, report, format!("Preset \"{name}\" (the device would not clear slot {} first)", slot + 1))?;
            return Ok(());
        }
    }
    if ctx.implements(&vc::STORE::FACTORY_RESET, false) && ctx.factory_reset_settled(t.reload, t.source_settle, true)? != FLASH_OK {
        fail_unless_gone(ctx, report, format!("Preset \"{name}\" (the device refused the reset before it)"))?;
        return Ok(());
    }
    let with_preset_io = ctx.a.with(|c| c.state.output_config_mode == 1);
    if with_preset_io && !options.hardware_io {
        let kept = ctx.import(board_io, IMPORT_HARDWARE | IMPORT_IO_ONLY)?;
        for s in &kept.skipped {
            match s.strip_suffix(REFUSED_SUFFIX) {
                Some(w) => report.fail(format!("{name}: {w} (the device did not take it)")),
                None => report.add_preset_skip(&name, &format!("Keeping this board's wiring: {s}")),
            }
        }
    }
    let hardware = with_preset_io && options.hardware_io;
    let applied = ctx.import(document, IMPORT_VOLUMES | if hardware { IMPORT_HARDWARE } else { 0 })?;
    add_apply_report(report, &name, &applied, doc.directory.as_ref().and_then(|d| d.master_volume_mode));
    confirm_input_source(ctx, document);
    ctx.quiesce(t.write_settle, true)?;
    wait_for_input_source_to_land(ctx, document, &name, report)?;
    ctx.keep_lock()?;
    let (result, name_stored) = ctx.save_settled(slot, preset.name.as_deref(), t.flash)?;
    if result != PRESET_OK {
        fail_unless_gone(ctx, report, format!("Preset \"{name}\" (the device did not save it)"))?;
        return Ok(());
    }
    if !name_stored {
        report.fail(format!("Name of preset {} \"{name}\" (the device did not store it)", slot + 1));
    }
    if unconfirmed {
        report.note(format!(
            "Preset \"{name}\" was saved over the one already in slot {}; this firmware cannot clear a slot first, \
             so the save could not be confirmed.",
            slot + 1
        ));
    }
    report.presets_restored.push(name);
    Ok(())
}

fn doc_source(doc: &Value) -> u8 {
    doc.get("global").and_then(|g| g.get("inputSource")).and_then(Value::as_i64).unwrap_or(0).clamp(0, 255) as u8
}

/// Wait until the device reports the document's input source before its
/// preset is saved: a save stores the source the device is on.
fn wait_for_input_source_to_land<A: CoreAccess>(ctx: &Ctx<A>, doc: &Value, preset: &str, report: &mut RestoreReport) -> R<()> {
    let wanted = doc_source(doc);
    if !ctx.a.with(|c| c.input_source_selectable(wanted)) {
        return Ok(());
    }
    let deadline = std::time::Instant::now() + ctx.timing.source_land;
    let resend_every = Duration::from_secs(if ctx.network { 2 } else { 1 });
    let mut last_sent = std::time::Instant::now();
    loop {
        if ctx.read_input_source() == Some(wanted) {
            return Ok(());
        }
        ctx.ensure_connected()?;
        if std::time::Instant::now() >= deadline {
            break;
        }
        if wanted != INPUT_SOURCE_BLUETOOTH && last_sent.elapsed() >= resend_every {
            let _ = ctx.a.with(|c| c.set_input_source(wanted));
            last_sent = std::time::Instant::now();
        }
        ctx.sleep(Duration::from_millis(if ctx.network { 250 } else { 100 }))?;
    }
    let title = ctx.a.with(|c| input_source_title(wanted, c.state.spdif_rx_count > 1));
    report.fail(format!(
        "{preset}: input source {title} (the device did not switch to it before the preset was saved, so the \
         preset may start on another input)"
    ));
    Ok(())
}

/// Send the document's input source even when the core already shows it:
/// right after a reset or load that can be a switch the device has not made
/// yet, and the device drops a request for the source it is already on. Not
/// Bluetooth, whose selection has side effects on the radio.
fn confirm_input_source<A: CoreAccess>(ctx: &Ctx<A>, doc: &Value) {
    let source = doc_source(doc);
    if source == INPUT_SOURCE_BLUETOOTH {
        return;
    }
    ctx.a.with(|c| {
        if c.state.input_source == source && c.input_source_selectable(source) {
            let _ = c.set_input_source(source);
        }
    });
}

/// One preset's apply, folded into the restore report.
pub fn add_apply_report(report: &mut RestoreReport, preset: &str, applied: &ImportReport, backup_master_volume_mode: Option<i64>) {
    // The document's input-pair links: the last applied one's stand
    // (Windows `PresetFileService` sets them per document)
    if applied.links.is_some() {
        report.input_links = applied.links;
    }
    for s in &applied.skipped {
        if s == INDEPENDENT_MASTER_VOLUME_SKIP {
            if let Some(line) = plan::master_volume_skip(s, backup_master_volume_mode) {
                report.add_preset_skip(preset, &line);
            }
        } else if let Some(w) = s.strip_suffix(REFUSED_SUFFIX) {
            report.fail(format!("{preset}: {w} (the device did not take it)"));
        } else {
            report.add_preset_skip(preset, s);
        }
    }
    for c in &applied.missing {
        report.add_preset_skip(preset, &format!("Channel {c} (not on this device)"));
    }
}

fn restore_device_settings<A: CoreAccess>(ctx: &Ctx<A>, settings: &BackupDeviceSettings, report: &mut RestoreReport) -> R<()> {
    if let Some(device_name) = &settings.device_name {
        let (supported, current) = ctx.a.with(|c| (c.state.device_name_supported, name_text(&c.state.device_name)));
        if !supported {
            if !device_name.is_empty() {
                report.skip("Device name (not supported by this firmware)");
            }
        } else if sanitize_name(device_name) != current && ctx.a.with(|c| c.set_device_name(device_name)).is_err() {
            fail_unless_gone(ctx, report, "Device name (the device did not take it)")?;
        }
    }
    if let Some(names) = &settings.input_source_names {
        if !ctx.a.with(|c| c.state.source_names_supported) {
            if names.iter().any(|s| !s.name.is_empty()) {
                report.skip("Input source names (not supported by this firmware)");
            }
        } else {
            let bluetooth = ctx.implements(&vc::RADIO::BT_CONFIG, true);
            for entry in names {
                let wanted = sanitize_name(&entry.name);
                if !(0..=INPUT_SOURCE_MAX as i64).contains(&entry.source)
                    || (entry.source == INPUT_SOURCE_BLUETOOTH as i64 && !bluetooth)
                {
                    if !wanted.is_empty() {
                        report.skip(format!("Name \"{wanted}\" for input source {} (this device has no such input)", entry.source));
                    }
                    continue;
                }
                let src = entry.source as u8;
                let current = ctx.a.with(|c| name_text(&c.state.source_names[src as usize]));
                if wanted == current {
                    continue;
                }
                if ctx.a.with(|c| c.set_source_name(src, &wanted)).is_err() {
                    let title = ctx.a.with(|c| input_source_title(src, c.state.spdif_rx_count > 1));
                    fail_unless_gone(ctx, report, format!("Name for the {title} input (the device did not take it)"))?;
                }
            }
        }
    }
    if let Some(latency) = settings.output_latency_id {
        let (supported, label, offered, requested) = ctx.a.with(|c| {
            let s = &c.state;
            let options = &s.latency_options[..(s.latency_option_count as usize).min(s.latency_options.len())];
            let offered = options.is_empty() || options.iter().any(|o| o.id as i64 == latency);
            (s.latency_supported, latency_label(options, latency), offered, s.latency.requested_id as i64)
        });
        if !supported {
            report.skip("Output latency (not supported by this firmware)");
        } else if !(1..=255).contains(&latency) || !offered {
            report.skip(format!("Output latency {label} (not offered by this firmware)"));
        } else if latency != requested && ctx.a.with(|c| c.set_output_latency(latency as u8)).is_err() {
            fail_unless_gone(ctx, report, format!("Output latency {label} (the device did not take it)"))?;
        }
    }
    Ok(())
}

/// `OutputLatencyLabel`: the option's nominal target, else the firmware's
/// usual table, else "Option n".
fn latency_label(options: &[crate::types::LatencyOption], id: i64) -> String {
    const FALLBACK: [&str; 7] = ["0.67 ms", "1 ms", "2 ms", "3 ms", "4 ms", "6 ms", "8 ms"];
    if let Some(o) = options.iter().find(|o| o.id as i64 == id) {
        let us = o.latency_us;
        return if us % 1000 == 0 { format!("{} ms", us / 1000) } else { format!("{:.2} ms", us as f64 / 1000.0) };
    }
    match usize::try_from(id - 1).ok().and_then(|i| FALLBACK.get(i)) {
        Some(l) => (*l).into(),
        None => format!("Option {id}"),
    }
}

fn reselect_active_preset<A: CoreAccess>(ctx: &Ctx<A>, report: &mut RestoreReport) {
    let Some(dir) = ctx.directory() else { return };
    if dir.last_active as usize >= SLOT_COUNT {
        return;
    }
    if let Ok(PRESET_OK) = ctx.load_settled(dir.last_active as usize, ctx.timing.reload, Duration::ZERO, false) {
        report.note(format!(
            "Preset {} was selected again, so the device plays a stored preset rather than one half restored.",
            dir.last_active + 1
        ));
    }
}

fn note_provenance<A: CoreAccess>(ctx: &Ctx<A>, doc: &BackupDocument, report: &mut RestoreReport) {
    let meta = &doc.meta;
    let (platform, firmware) = ctx.a.with(|c| (c.state.platform_name().to_string(), firmware_text(&c.state)));
    if let Some(p) = meta.platform.as_deref().filter(|p| !p.is_empty()) {
        if p != platform {
            report.note(format!(
                "The backup is from an {p} board and this one is an {platform}; outputs and inputs it lacks were left out."
            ));
        }
    }
    if let (Some(f), Some(now)) = (meta.firmware_version.as_deref().filter(|f| !f.is_empty()), firmware) {
        if f != now {
            report.note(format!("The backup was taken on firmware {f}; this device runs {now}."));
        }
    }
    for w in meta.warnings.iter().flatten() {
        report.note(format!("When backed up: {w}"));
    }
}
