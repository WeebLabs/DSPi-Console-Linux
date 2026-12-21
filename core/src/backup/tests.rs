//! The device backup file and the restore plan: the parts that need no
//! device. A port of the Windows Console's `DeviceBackupTests.cs`, test for
//! test. Restoring onto older firmware depends on both: the file must load
//! whatever a newer build added, and the plan must leave out and report what
//! the target can't take rather than send it.

use serde_json::{json, Value};

use super::document::*;
use super::plan::{self, RestoreOptions, RestoreReport, Step, StepKind, Target, Timing};
use crate::presetfile;

fn preset(master_db: f32, source: u8) -> Value {
    json!({
        "schemaVersion": 1,
        "global": { "masterVolumeDb": master_db, "inputSource": source },
        "channels": [ { "channelId": 0, "name": "Left" } ],
    })
}

fn preset_default() -> Value {
    preset(-10.0, 0)
}

fn backup(slots: &[i64]) -> BackupDocument {
    BackupDocument {
        meta: BackupMeta {
            platform: Some("RP2350".into()),
            firmware_version: Some("1.1.7".into()),
            serial: Some("ABC".into()),
            ..Default::default()
        },
        directory: Some(BackupDirectory {
            startup_mode: Some(1),
            default_slot: Some(2),
            active_slot: Some(slots.first().copied().unwrap_or(0)),
            output_config_mode: Some(1),
            master_volume_mode: Some(0),
            saved_master_volume_db: Some(-12.5),
            occupied_slots: Some(slots.to_vec()),
        }),
        presets: Some(
            slots
                .iter()
                .map(|&s| BackupPreset { slot: s, name: Some(format!("P{s}")), document: Some(preset_default()) })
                .collect(),
        ),
        ..Default::default()
    }
}

fn kinds(steps: &[Step]) -> Vec<StepKind> {
    steps.iter().map(|s| s.kind).collect()
}

fn index_of(kinds: &[StepKind], k: StepKind) -> Option<usize> {
    kinds.iter().position(|&x| x == k)
}

fn build(doc: &BackupDocument, options: &RestoreOptions, target: &Target) -> (Vec<Step>, RestoreReport) {
    let mut report = RestoreReport::default();
    let steps = plan::build(doc, options, target, &mut report);
    (steps, report)
}

// ── File ────────────────────────────────────────────────────────────

#[test]
fn round_trip_keeps_every_section() {
    let mut doc = backup(&[0, 3]);
    doc.live = Some(preset(-3.0, 1));
    doc.device_settings = Some(BackupDeviceSettings {
        device_name: Some("Lounge".into()),
        input_source_names: Some(vec![
            BackupSourceName { source: 0, name: "PC".into() },
            BackupSourceName { source: 1, name: "".into() },
        ]),
        output_latency_id: Some(2),
    });
    doc.control_surfaces = Some(BackupControlSurfaces::default());
    doc.meta.warnings = Some(vec!["Preset 5 was not backed up.".into()]);

    let back = deserialize(&serialize(&doc)).unwrap();

    assert_eq!(back.meta.platform.as_deref(), Some("RP2350"));
    assert_eq!(back.meta.serial.as_deref(), Some("ABC"));
    assert_eq!(back.meta.warnings, Some(vec!["Preset 5 was not backed up.".to_string()]));
    let dir = back.directory.as_ref().unwrap();
    assert_eq!(dir.default_slot, Some(2));
    assert_eq!(dir.saved_master_volume_db, Some(-12.5));
    assert_eq!(dir.occupied_slots, Some(vec![0, 3]));
    let presets = back.presets.as_ref().unwrap();
    assert_eq!(presets.iter().map(|p| p.slot).collect::<Vec<_>>(), vec![0, 3]);
    assert_eq!(presets[1].name.as_deref(), Some("P3"));
    assert_eq!(presets[1].document.as_ref().unwrap()["channels"][0]["name"], "Left");
    let live = back.live.as_ref().unwrap();
    assert_eq!(live["global"]["masterVolumeDb"].as_f64(), Some(-3.0));
    assert_eq!(live["global"]["inputSource"].as_i64(), Some(1));
    let settings = back.device_settings.as_ref().unwrap();
    assert_eq!(settings.device_name.as_deref(), Some("Lounge"));
    assert_eq!(settings.input_source_names.as_ref().unwrap().len(), 2);
    assert_eq!(settings.output_latency_id, Some(2));
    assert!(back.control_surfaces.is_some());
    assert!(back.control_interfaces.is_none());
    assert!(back.wireless.is_none());
    assert_eq!(back, doc);
}

#[test]
fn display_name_is_not_written() {
    let json = serialize(&backup(&[0]));
    assert!(!json.to_lowercase().contains("displayname"));
}

#[test]
fn unknown_properties_are_ignored() {
    let mut node: Value = serde_json::from_str(&serialize(&backup(&[1]))).unwrap();
    node["futureSection"] = json!({ "anything": 5 });
    node["directory"]["futureFlag"] = json!(true);
    node["presets"][0]["futureField"] = json!("x");
    node["controlSurfaces"] = json!({ "bindings": [1, 2, 3] });

    let back = deserialize(&node.to_string()).unwrap();

    assert_eq!(back.presets.as_ref().unwrap().len(), 1);
    assert_eq!(back.presets.as_ref().unwrap()[0].slot, 1);
    assert!(back.control_surfaces.is_some());
}

/// A leading UTF-8 byte-order mark is skipped (Windows strips it).
#[test]
fn a_byte_order_mark_is_skipped() {
    let back = deserialize("\u{feff}{ \"schemaVersion\": 1, \"deviceSettings\": { \"deviceName\": \"Den\" } }").unwrap();
    assert_eq!(back.device_settings.as_ref().unwrap().device_name.as_deref(), Some("Den"));
}

#[test]
fn missing_sections_stay_null() {
    let back = deserialize(r#"{ "schemaVersion": 1, "deviceSettings": { "deviceName": "Den" } }"#).unwrap();

    assert_eq!(back.meta, BackupMeta::default());
    assert!(back.directory.is_none());
    assert!(back.presets.is_none());
    assert!(back.live.is_none());
    let s = back.device_settings.as_ref().unwrap();
    assert!(s.input_source_names.is_none());
    assert!(s.output_latency_id.is_none());
    assert_eq!(s.device_name.as_deref(), Some("Den"));
}

#[test]
fn newer_schema_is_rejected() {
    let e = deserialize(r#"{ "schemaVersion": 99, "directory": {} }"#).unwrap_err();
    assert!(e.contains("newer version"), "{e}");
}

#[test]
fn preset_from_newer_schema_is_rejected() {
    let mut node: Value = serde_json::from_str(&serialize(&backup(&[0]))).unwrap();
    node["presets"][0]["document"]["schemaVersion"] = json!(presetfile::SCHEMA_VERSION + 1);

    let e = deserialize(&node.to_string()).unwrap_err();
    assert!(e.contains("newer version"), "{e}");
}

#[test]
fn preset_file_and_other_json_are_rejected() {
    assert!(deserialize(&preset_default().to_string()).is_err());
    assert!(deserialize("{}").is_err());
    assert!(deserialize("null").is_err());
    assert!(deserialize("not json").is_err());
}

#[test]
fn null_preset_entries_are_dropped() {
    let back = deserialize(r#"{ "presets": [ null, { "slot": 2 } ] }"#).unwrap();
    let presets = back.presets.unwrap();
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].slot, 2);
}

#[test]
fn null_entries_in_inner_lists_are_dropped() {
    let back = deserialize(
        r#"{ "deviceSettings": { "inputSourceNames": [ null, { "source": 1, "name": "TV" } ] },
             "controlSurfaces": { "slots": [ null, { "slot": 3, "name": "A" } ], "macros": [ { "slot": 0, "steps": [ null ] } ] } }"#,
    )
    .unwrap();
    assert_eq!(back.device_settings.unwrap().input_source_names.unwrap().len(), 1);
    let cs = back.control_surfaces.unwrap();
    assert_eq!(cs.slots.unwrap()[0].slot, 3);
    assert!(cs.macros.unwrap()[0].steps.as_ref().unwrap().is_empty());
}

// ── Plan ────────────────────────────────────────────────────────────

#[test]
fn plan_runs_modes_first_then_presets_then_directory_then_live_then_device_wide() {
    let mut doc = backup(&[0, 3]);
    doc.live = Some(preset_default());
    doc.device_settings = Some(BackupDeviceSettings { device_name: Some("x".into()), ..Default::default() });
    let target = Target { output_config_mode: 0, master_volume_mode: 1, occupied_mask: 0b10_0000, active_slot: 5, ..Default::default() };

    let (steps, report) = build(&doc, &RestoreOptions::default(), &target);

    use StepKind::*;
    assert_eq!(
        kinds(&steps),
        vec![
            OutputConfigMode,
            MasterVolumeMode,
            SavedMasterVolume,
            RestorePreset,
            RestorePreset,
            RemovePreset,
            StartupSlot,
            LoadActivePreset,
            ApplyUnsavedChanges,
            IndependentMasterVolume,
            DeviceSettings,
            OtherSections,
        ]
    );
    assert_eq!(steps[0].value, 1); // with-preset output config
    assert_eq!(steps[1].value, 0); // independent master volume
    assert_eq!(steps.iter().find(|s| s.kind == RemovePreset).unwrap().slot, 5);
    assert_eq!(steps.iter().find(|s| s.kind == IndependentMasterVolume).unwrap().db, -10.0);
    assert!(!report.has_problems());
}

#[test]
fn independent_output_config_is_applied_before_presets_and_saved_at_the_end() {
    let mut doc = backup(&[0, 1]);
    doc.directory.as_mut().unwrap().output_config_mode = Some(0);
    doc.live = Some(preset_default());
    let target = Target { output_config_mode: 0, master_volume_mode: 0, ..Default::default() };

    let k = kinds(&build(&doc, &RestoreOptions::default(), &target).0);

    let io = index_of(&k, StepKind::IndependentOutputConfig).unwrap();
    let first_preset = index_of(&k, StepKind::RestorePreset).unwrap();
    let save = index_of(&k, StepKind::SaveOutputConfig).unwrap();
    assert!(io < first_preset);
    assert!(save > k.iter().rposition(|&x| x == StepKind::ApplyUnsavedChanges).unwrap());
}

#[test]
fn hardware_io_off_leaves_independent_output_config_alone() {
    let mut doc = backup(&[0]);
    doc.directory.as_mut().unwrap().output_config_mode = Some(0);
    let target = Target { output_config_mode: 0, ..Default::default() };

    let k = kinds(&build(&doc, &RestoreOptions { hardware_io: false, ..Default::default() }, &target).0);

    assert!(!k.contains(&StepKind::IndependentOutputConfig));
    assert!(!k.contains(&StepKind::SaveOutputConfig));
}

#[test]
fn modes_already_matching_are_not_written() {
    let doc = backup(&[0]);
    let target = Target { output_config_mode: 1, master_volume_mode: 0, startup_mode: 1, default_slot: 2, ..Default::default() };

    let k = kinds(&build(&doc, &RestoreOptions::default(), &target).0);

    assert!(!k.contains(&StepKind::OutputConfigMode));
    assert!(!k.contains(&StepKind::MasterVolumeMode));
    assert!(!k.contains(&StepKind::StartupSlot));
}

#[test]
fn unsupported_features_are_skipped_and_reported() {
    let doc = backup(&[0]);
    let target = Target {
        output_config_mode: 0,
        master_volume_mode: 1,
        can_set_output_config_mode: false,
        can_set_master_volume_mode: false,
        can_save_master_volume: false,
        can_set_startup: false,
        ..Default::default()
    };

    let (steps, report) = build(&doc, &RestoreOptions::default(), &target);
    let k = kinds(&steps);

    assert!(!k.contains(&StepKind::OutputConfigMode));
    assert!(!k.contains(&StepKind::MasterVolumeMode));
    assert!(!k.contains(&StepKind::SavedMasterVolume));
    assert!(!k.contains(&StepKind::StartupSlot));
    assert!(k.contains(&StepKind::RestorePreset));
    assert_eq!(report.skipped().len(), 4, "{:?}", report.skipped());
    // The target stays in independent output config, so the IO is applied
    // device-wide rather than per preset.
    assert!(k.contains(&StepKind::IndependentOutputConfig));
}

#[test]
fn slots_beyond_the_device_are_skipped_and_reported() {
    let mut doc = backup(&[1, 12]);
    doc.directory.as_mut().unwrap().active_slot = Some(12);
    doc.directory.as_mut().unwrap().default_slot = Some(11);

    let (steps, report) = build(&doc, &RestoreOptions::default(), &Target { slot_count: 10, ..Default::default() });

    let restored: Vec<i64> = steps.iter().filter(|s| s.kind == StepKind::RestorePreset).map(|s| s.slot).collect();
    assert_eq!(restored, vec![1]);
    assert!(!kinds(&steps).contains(&StepKind::LoadActivePreset));
    assert!(!kinds(&steps).contains(&StepKind::StartupSlot));
    let skipped = report.skipped();
    assert!(skipped.iter().any(|s| s.contains("slot 13 is beyond")), "{skipped:?}");
    assert!(skipped.iter().any(|s| s.starts_with("Active preset")), "{skipped:?}");
    assert!(skipped.iter().any(|s| s.starts_with("Startup preset")), "{skipped:?}");
}

#[test]
fn repeated_slot_uses_the_last_entry() {
    let mut doc = backup(&[2]);
    doc.presets.as_mut().unwrap().push(BackupPreset { slot: 2, name: Some("Second".into()), document: Some(preset_default()) });

    let (steps, report) = build(&doc, &RestoreOptions::default(), &Target::default());

    let restored: Vec<&Step> = steps.iter().filter(|s| s.kind == StepKind::RestorePreset).collect();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].preset.as_ref().unwrap().name.as_deref(), Some("Second"));
    assert_eq!(report.notes().len(), 1);
}

#[test]
fn preset_without_settings_is_skipped_and_its_slot_kept() {
    let mut doc = backup(&[0, 4]);
    doc.presets.as_mut().unwrap()[1].document = None;
    let target = Target { occupied_mask: 0b1_0001, ..Default::default() };

    let (steps, report) = build(&doc, &RestoreOptions::default(), &target);

    let restored: Vec<i64> = steps.iter().filter(|s| s.kind == StepKind::RestorePreset).map(|s| s.slot).collect();
    assert_eq!(restored, vec![0]);
    assert!(!kinds(&steps).contains(&StepKind::RemovePreset));
    assert_eq!(report.skipped().len(), 1);
}

#[test]
fn unreadable_slot_listed_as_occupied_is_not_removed() {
    let mut doc = backup(&[0]);
    doc.directory.as_mut().unwrap().occupied_slots = Some(vec![0, 6]); // slot 6 failed to read when backed up
    let target = Target { occupied_mask: (1 << 6) | (1 << 7), ..Default::default() };

    assert_eq!(plan::slots_to_remove(&doc, &target), vec![7]);
}

#[test]
fn removal_is_optional() {
    let doc = backup(&[0]);
    let target = Target { occupied_mask: 0b110, ..Default::default() };

    let keep = build(&doc, &RestoreOptions { remove_presets_not_in_backup: false, ..Default::default() }, &target).0;
    let remove = build(&doc, &RestoreOptions::default(), &target).0;

    assert!(!kinds(&keep).contains(&StepKind::RemovePreset));
    let removed: Vec<i64> = remove.iter().filter(|s| s.kind == StepKind::RemovePreset).map(|s| s.slot).collect();
    assert_eq!(removed, vec![1, 2]);
}

#[test]
fn backup_without_preset_section_removes_nothing() {
    let doc = BackupDocument {
        device_settings: Some(BackupDeviceSettings { device_name: Some("x".into()), ..Default::default() }),
        ..Default::default()
    };
    let target = Target { occupied_mask: 0b111, ..Default::default() };

    let k = kinds(&build(&doc, &RestoreOptions::default(), &target).0);

    assert!(!k.contains(&StepKind::RemovePreset));
    assert!(!k.contains(&StepKind::RestorePreset));
    assert!(k.contains(&StepKind::DeviceSettings));
}

#[test]
fn presets_option_off_leaves_presets_and_directory_alone() {
    let mut doc = backup(&[0, 1]);
    doc.live = Some(preset_default());
    doc.device_settings = Some(BackupDeviceSettings { device_name: Some("x".into()), ..Default::default() });
    let target = Target { output_config_mode: 0, master_volume_mode: 1, occupied_mask: 0b100, ..Default::default() };
    let options = RestoreOptions { presets: false, hardware_io: false, ..Default::default() };

    let k = kinds(&build(&doc, &options, &target).0);

    assert_eq!(k, vec![StepKind::DeviceSettings, StepKind::OtherSections]);
}

#[test]
fn device_active_slot_is_not_saved_first() {
    let doc = backup(&[0, 2, 5]);

    let steps =
        build(&doc, &RestoreOptions::default(), &Target { active_slot: 0, occupied_mask: 0b1, ..Default::default() }).0;

    let order: Vec<i64> = steps.iter().filter(|s| s.kind == StepKind::RestorePreset).map(|s| s.slot).collect();
    assert_eq!(order, vec![2, 5, 0]);
}

#[test]
fn single_preset_on_the_active_slot_stays_put() {
    let ordered =
        plan::order_for_saving(&[BackupPreset { slot: 3, name: None, document: Some(preset_default()) }], 3);
    assert_eq!(ordered.len(), 1);
    assert_eq!(ordered[0].slot, 3);
}

#[test]
fn unsaved_changes_without_an_active_preset_are_reported() {
    let mut doc = backup(&[0]);
    doc.directory.as_mut().unwrap().active_slot = None;
    doc.live = Some(preset_default());

    let (steps, report) = build(&doc, &RestoreOptions::default(), &Target::default());

    assert!(!kinds(&steps).contains(&StepKind::ApplyUnsavedChanges));
    assert!(report.skipped().iter().any(|s| s.starts_with("Unsaved changes")));
}

#[test]
fn saving_unsupported_skips_every_preset() {
    let (steps, report) = build(
        &backup(&[0, 1]),
        &RestoreOptions::default(),
        &Target { can_save_presets: false, occupied_mask: 0b100, ..Default::default() },
    );
    let k = kinds(&steps);

    assert!(!k.contains(&StepKind::RestorePreset));
    assert!(!k.contains(&StepKind::RemovePreset));
    assert!(report.skipped().iter().any(|s| s.starts_with("Presets")));
}

#[test]
fn bluetooth_and_air_play_go_before_any_preset_and_the_rest_of_the_radio_last() {
    let mut doc = backup(&[0, 1]);
    doc.wireless = Some(BackupWireless { air_play_enabled: Some(true), ..Default::default() });
    let target = Target { output_config_mode: 1, master_volume_mode: 0, ..Default::default() };

    let k = kinds(&build(&doc, &RestoreOptions::default(), &target).0);

    let inputs = index_of(&k, StepKind::WirelessInputs).unwrap();
    assert!(inputs < index_of(&k, StepKind::RestorePreset).unwrap());
    assert_eq!(*k.last().unwrap(), StepKind::OtherSections);

    // Not without the option, nor without the section.
    assert!(!kinds(&build(&doc, &RestoreOptions { wireless: false, ..Default::default() }, &target).0)
        .contains(&StepKind::WirelessInputs));
    assert!(!kinds(&build(&backup(&[0]), &RestoreOptions::default(), &target).0).contains(&StepKind::WirelessInputs));
}

#[test]
fn hardware_without_presets_in_with_preset_mode_is_skipped_with_the_reason() {
    let doc = backup(&[0, 1]);
    let options = RestoreOptions { presets: false, hardware_io: true, ..Default::default() };

    let (steps, report) = build(&doc, &options, &Target { output_config_mode: 1, ..Default::default() });

    assert!(!kinds(&steps).contains(&StepKind::IndependentOutputConfig));
    assert!(report
        .skipped()
        .iter()
        .any(|s| s.starts_with("Hardware configuration (") && s.contains("tick Presets")));

    // In independent mode it has its own step, and nothing is skipped.
    let (steps, independent) = build(&doc, &options, &Target { output_config_mode: 0, ..Default::default() });
    assert!(kinds(&steps).contains(&StepKind::IndependentOutputConfig));
    assert!(!independent.skipped().iter().any(|s| s.starts_with("Hardware configuration")));
}

#[test]
fn the_independent_master_volume_skip_depends_on_the_backups_mode() {
    let line = "Master volume (independent)";
    for (backup_mode, kept, says) in
        [(Some(0), false, None), (Some(1), true, Some("could not be restored")), (None, true, Some("independent"))]
    {
        let result = plan::master_volume_skip(line, backup_mode);
        assert_eq!(result.is_some(), kept, "{backup_mode:?}");
        if let Some(says) = says {
            assert!(result.unwrap().contains(says));
        }
    }
}

#[test]
fn dormant_per_preset_values_are_warned_about_in_independent_mode_only() {
    assert_eq!(plan::dormant_value_warnings(0, 0, 3).len(), 2);
    let mv = plan::dormant_value_warnings(0, 1, 3);
    assert_eq!(mv.len(), 1);
    assert!(mv[0].contains("master volume"));
    let hw = plan::dormant_value_warnings(1, 0, 3);
    assert_eq!(hw.len(), 1);
    assert!(hw[0].contains("hardware configuration"));
    assert!(plan::dormant_value_warnings(1, 1, 3).is_empty());
    assert!(plan::dormant_value_warnings(0, 0, 0).is_empty());
    assert!(plan::dormant_value_warnings(0, 0, 3).iter().all(|w| !w.contains('\u{2014}')));
}

#[test]
fn lock_renewal_leaves_a_wide_margin_under_the_hub_cap() {
    for timing in [Timing::USB, Timing::NETWORK] {
        assert!(timing.lock_renew_after <= std::time::Duration::from_secs(20));
        assert!(timing.source_land > timing.source_settle);
    }
}

// ── Report ──────────────────────────────────────────────────────────

#[test]
fn preset_skips_fold_across_presets() {
    let mut report = RestoreReport::default();
    report.add_preset_skip("Movies", "Upmixer (not supported by this firmware)");
    report.add_preset_skip("Music", "Upmixer (not supported by this firmware)");
    report.add_preset_skip("Music", "Upmixer (not supported by this firmware)");
    report.add_preset_skip("Night", "Upmixer (not supported by this firmware)");
    report.add_preset_skip("Games", "Upmixer (not supported by this firmware)");
    report.add_preset_skip("Night", "Tube (not supported by this firmware)");

    assert_eq!(
        report.preset_skips(),
        vec![
            "Upmixer (not supported by this firmware) (in 4 presets: Movies, Music, Night and 1 more)".to_string(),
            "Night: Tube (not supported by this firmware)".to_string(),
        ]
    );
    assert!(report.has_problems());
}

#[test]
fn repeated_lines_are_counted() {
    let mut report = RestoreReport::default();
    report.fail("Refused by the device: band");
    report.fail("Refused by the device: band");
    report.fail("Other");

    assert_eq!(report.failed(), vec!["Refused by the device: band (2 times)".to_string(), "Other".to_string()]);
}

#[test]
fn step_weights_favour_presets() {
    assert!(Step::new(StepKind::RestorePreset).weight() > Step::new(StepKind::StartupSlot).weight());
}

// ── Cross-Console format ────────────────────────────────────────────

/// A backup as the Windows Console 1.1.7-beta3 writes it (System.Text.Json,
/// camelCase, indented, nulls written; a preset in the Windows preset layout).
const WINDOWS_BACKUP: &str = include_str!("testdata/windows.dspibackup");

#[test]
fn a_windows_backup_loads_with_every_section() {
    let doc = deserialize(WINDOWS_BACKUP).unwrap();
    assert_eq!(doc.schema_version, 1);
    assert_eq!(doc.meta.firmware_version.as_deref(), Some("1.1.7 beta 3"));
    assert_eq!(doc.meta.platform.as_deref(), Some("RP2350"));
    assert_eq!(doc.meta.wire_format_version, 38);
    let dir = doc.directory.as_ref().unwrap();
    assert_eq!(dir.occupied_slots, Some(vec![0, 2]));
    assert_eq!(dir.saved_master_volume_db, Some(-20.0));
    let presets = doc.presets.as_ref().unwrap();
    assert_eq!(presets.len(), 2);
    assert_eq!(presets[1].display_name(), "Movies");
    assert!(plan::has_channels(presets[0].document.as_ref().unwrap()));
    assert!(doc.live.is_none());
    let names = doc.device_settings.as_ref().unwrap().input_source_names.as_ref().unwrap();
    assert_eq!(names[0].name, "PC");
    let cs = doc.control_surfaces.as_ref().unwrap();
    assert_eq!(cs.caps_version, 24);
    assert!(!cs.had_unsaved_changes);
    let slot = &cs.slots.as_ref().unwrap()[0];
    assert_eq!(slot.name.as_deref(), Some("Volume"));
    let control = slot.control.as_ref().unwrap();
    assert_eq!((control.ty, control.pin, control.pin2), (3, 26, None));
    assert_eq!(control.act.noun, 1);
    assert_eq!(control.act.value, 0.0);
    assert_eq!(cs.groups.as_ref().unwrap()[0].channels, Some(vec![2, 3]));
    assert_eq!(cs.macros.as_ref().unwrap()[0].steps.as_ref().unwrap()[0].delay_seconds, 0.5);
    let display = cs.display.as_ref().unwrap();
    assert_eq!(display.pages.as_ref().unwrap()[0].bar, true);
    let ci = doc.control_interfaces.as_ref().unwrap();
    assert_eq!(ci.uart.as_ref().unwrap().baud, Some(115200));
    assert!(ci.i2c.is_none());
    let w = doc.wireless.as_ref().unwrap();
    assert_eq!(w.country.as_deref(), Some("GB"));
    assert_eq!(w.control.as_ref().unwrap().port, Some(0));
    assert_eq!(w.bluetooth.as_ref().unwrap().auto_switch, Some(true));
}

/// What this build writes reads back the same, field for field, and uses the
/// Windows property names: every property of the Windows fixture is written,
/// and nothing else.
#[test]
fn this_build_writes_the_windows_layout() {
    let doc = deserialize(WINDOWS_BACKUP).unwrap();
    let ours: Value = serde_json::from_str(&serialize(&doc)).unwrap();
    let theirs: Value = serde_json::from_str(WINDOWS_BACKUP).unwrap();

    fn keys(v: &Value, path: &str, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    let p = format!("{path}.{k}");
                    out.push(p.clone());
                    keys(x, &p, out);
                }
            }
            Value::Array(a) => {
                for x in a {
                    keys(x, &format!("{path}[]"), out);
                }
            }
            _ => {}
        }
    }
    let (mut a, mut b) = (Vec::new(), Vec::new());
    keys(&ours, "", &mut a);
    keys(&theirs, "", &mut b);
    a.sort();
    a.dedup();
    b.sort();
    b.dedup();
    assert_eq!(a, b);
    // And the values: numbers compare as numbers (1 and 1.0 are one value).
    fn norm(v: &Value) -> Value {
        match v {
            Value::Number(n) => json!(n.as_f64()),
            Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
            Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), norm(x))).collect()),
            x => x.clone(),
        }
    }
    assert_eq!(norm(&ours), norm(&theirs));
    assert_eq!(deserialize(&serialize(&doc)).unwrap(), doc);
}

/// The Windows preset layout inside a backup is a preset file this build
/// imports (the restore applies each preset through `presetfile`).
#[test]
fn a_windows_backups_presets_are_preset_files_this_build_reads() {
    let doc = deserialize(WINDOWS_BACKUP).unwrap();
    for p in doc.presets.as_ref().unwrap() {
        let text = p.document.as_ref().unwrap().to_string();
        assert!(presetfile::parse(&text).is_ok(), "preset {} does not parse", p.slot);
    }
}
