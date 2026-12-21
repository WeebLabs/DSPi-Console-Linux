//! The backup and restore engine against a fake firmware (`fake.rs`): what a
//! backup reads and how it puts the device back, what a restore writes, and
//! the round trip (back up, restore, back up again: the same file).

use serde_json::Value;

use super::document::{deserialize, serialize, BackupDocument};
use super::fake::{self, Fake};
use super::plan::RestoreOptions;
use super::{capture, restore, Cancel, CaptureInput, CoreAccess, Progress};
use crate::monitor;
use crate::protocol::*;
use crate::registry::vc;

fn input() -> CaptureInput {
    CaptureInput { app_version: "test".into(), links: 0 }
}

fn backup_of(c: &std::sync::Mutex<crate::DspiCore>) -> BackupDocument {
    capture(c, &input(), &Cancel::default(), &Progress::default()).unwrap_or_else(|e| panic!("{}", e.message))
}

/// The file's JSON with every `savedUtc` (the backup's and each preset's)
/// taken out: the one field two backups of the same device differ in.
pub(crate) fn without_times(doc: &BackupDocument) -> Value {
    fn strip(v: &mut Value) {
        match v {
            Value::Object(m) => {
                m.remove("savedUtc");
                m.values_mut().for_each(strip);
            }
            Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut v: Value = serde_json::from_str(&serialize(doc)).unwrap();
    strip(&mut v);
    v
}

/// Where two JSON values differ, as paths with both values.
pub(crate) fn differences(a: &Value, b: &Value, path: &str, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                differences(x.get(k).unwrap_or(&Value::Null), y.get(k).unwrap_or(&Value::Null), &format!("{path}.{k}"), out);
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                differences(p, q, &format!("{path}[{i}]"), out);
            }
        }
        _ if a != b => out.push(format!("{path}: {a} / {b}")),
        _ => {}
    }
}

fn assert_same(a: &BackupDocument, b: &BackupDocument) {
    let mut out = Vec::new();
    differences(&without_times(a), &without_times(b), "", &mut out);
    assert!(out.is_empty(), "the backups differ:\n{}", out.join("\n"));
}

#[test]
fn the_monitor_texts_the_waits_look_for_are_what_it_writes() {
    // devio waits on these lines of the notification monitor.
    assert!(monitor::decode(&[0x02, 0x03, 0, 1, 3]).contains("v2.BulkInvalidated"));
    assert!(monitor::decode(&[0x02, 0x03, 0, 1, 3]).contains("source=PRESET"));
    assert!(monitor::decode(&[0x02, 0x03, 0, 1, 4]).contains("source=FACTORY"));
    let off = (OFF_INPUT_CONFIG as u16).to_le_bytes();
    let changed = monitor::decode(&[0x02, 0x02, 0, 1, off[0], off[1], 1, 0, 3, 0, 0, 0, 2]);
    assert!(changed.contains("input_config.input_source"), "{changed}");
}

#[test]
fn a_backup_reads_every_preset_and_puts_the_device_back() {
    let (f, c) = Fake::new(fake::three_presets());
    let before = f.live();

    let doc = backup_of(&c);

    let dir = doc.directory.as_ref().unwrap();
    assert_eq!(dir.occupied_slots, Some(vec![0, 2, 5]));
    assert_eq!((dir.active_slot, dir.startup_mode, dir.default_slot), (Some(2), Some(1), Some(0)));
    assert_eq!((dir.output_config_mode, dir.master_volume_mode), (Some(1), Some(1)));
    assert_eq!(dir.saved_master_volume_db, Some(-40.0));
    let presets = doc.presets.as_ref().unwrap();
    assert_eq!(presets.iter().map(|p| p.slot).collect::<Vec<_>>(), vec![0, 2, 5]);
    assert_eq!(presets.iter().map(|p| p.display_name()).collect::<Vec<_>>(), vec!["Music", "Movies", "Preset 6"]);
    assert_eq!(presets[0].document.as_ref().unwrap()["global"]["masterVolumeDb"].as_f64(), Some(-20.0));
    assert_eq!(presets[2].document.as_ref().unwrap()["global"]["masterVolumeDb"].as_f64(), Some(-35.0));
    // Nothing was unsaved, so there is no live section.
    assert!(doc.live.is_none());
    assert!(doc.meta.warnings.is_none(), "{:?}", doc.meta.warnings);
    let settings = doc.device_settings.as_ref().unwrap();
    assert_eq!(settings.device_name.as_deref(), Some("Lounge"));
    assert_eq!(settings.input_source_names.as_ref().unwrap()[3].name, "TV");
    // No Control Surfaces on this firmware.
    assert!(doc.control_surfaces.is_none());

    // The active preset was loaded last, so the device is back on it.
    assert_eq!(f.fw.lock().unwrap().last_active, 2);
    assert_eq!(f.live(), before);
    let loads: Vec<u16> = f.sets(vc::STORE::PRESET_LOAD.id).into_iter().map(|(s, _)| s).collect();
    assert_eq!(loads, vec![0, 5, 2]);
    // And it is a file this build reads back.
    assert_eq!(deserialize(&serialize(&doc)).unwrap(), doc);
}

#[test]
fn unsaved_changes_are_kept_in_the_backup_and_put_back() {
    let (f, c) = Fake::new(fake::three_presets());
    // An edit since the load (the fake keeps single SETs in its register
    // file; the core's state and baseline tell it is unsaved).
    c.with(|c| c.set_channel_name(c.state.num_input_channels + 1, "Tweeter")).unwrap();

    let doc = backup_of(&c);

    let live = doc.live.as_ref().expect("the unsaved state is in the backup");
    let out1 = c.with(|c| c.state.num_input_channels as usize + 1);
    let channels = live["channels"].as_array().unwrap();
    assert!(channels.iter().any(|ch| ch["name"] == "Tweeter"), "{channels:?}");
    // The put-back applied it over the reloaded active preset.
    assert_eq!(name_from_bytes(&f.live_state().channel_names[out1]), "Tweeter");
    assert_eq!(c.with(|c| name_from_bytes(&c.state.channel_names[out1])), "Tweeter");
    // And the presets hold their own names, not the edit.
    for p in doc.presets.as_ref().unwrap() {
        let chs = p.document.as_ref().unwrap()["channels"].as_array().unwrap();
        assert!(!chs.iter().any(|ch| ch["name"] == "Tweeter"));
    }
}

#[test]
fn a_slot_the_device_will_not_stay_on_is_named_and_left_out() {
    let mut fw = fake::three_presets();
    fw.stuck_loads.insert(5);
    let (_f, c) = Fake::new(fw);

    let doc = backup_of(&c);

    assert_eq!(doc.presets.as_ref().unwrap().iter().map(|p| p.slot).collect::<Vec<_>>(), vec![0, 2]);
    let warnings = doc.meta.warnings.unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].starts_with("Preset 6 \"Preset 6\" was not backed up: the device did not stay on it"), "{warnings:?}");
    // The directory still lists it, so a restore will not remove it.
    assert_eq!(doc.directory.unwrap().occupied_slots, Some(vec![0, 2, 5]));
}

#[test]
fn a_cancelled_backup_saves_nothing_and_puts_the_device_back() {
    let (f, c) = Fake::new(fake::three_presets());
    let before = f.live();
    let cancel = Cancel::default();
    cancel.cancel();

    let e = capture(&c, &input(), &cancel, &Progress::default()).unwrap_err();

    assert!(e.cancelled);
    assert!(e.document.is_none());
    assert_eq!(f.live(), before);
    assert_eq!(f.fw.lock().unwrap().last_active, 2);
}

#[test]
fn a_restore_onto_a_changed_device_brings_back_the_backup() {
    let (f, c) = Fake::new(fake::three_presets());
    let first = backup_of(&c);

    // The device changes after the backup: a preset deleted, one added, one
    // renamed, another active, the modes and startup changed, the names too.
    {
        let mut fw = f.fw.lock().unwrap();
        fw.slots[0] = None;
        fw.names[0].clear();
        fw.slots[7] = Some(fake::preset_image(-1.0, -1.0, 9.0, "Extra"));
        fw.names[7] = "Extra".into();
        fw.names[2] = "Renamed".into();
        fw.slots[2] = Some(fake::preset_image(-50.0, -9.0, 6.0, "Other"));
        fw.startup_mode = 0;
        fw.default_slot = 7;
        fw.master_volume_mode = 0;
        fw.saved_master_volume = -60.0;
        fw.user_mute = true;
    }
    c.with(|c| {
        c.set_device_name("Bedroom").unwrap();
        c.set_source_name(3, "Console").unwrap();
    });
    c.with(|c| c.get_preset_directory()).unwrap();

    let report = restore(&c, &first, RestoreOptions::default(), &Cancel::default(), &Progress::default());

    assert!(report.completed, "{:?}", report.to_json());
    assert!(report.failed().is_empty(), "{:?}", report.failed());
    assert_eq!(report.presets_restored, vec!["Music", "Movies", "Preset 6"]);
    assert_eq!(report.presets_removed, vec!["Extra"]);
    {
        let fw = f.fw.lock().unwrap();
        let occupied: Vec<usize> = (0..fake::SLOTS).filter(|&s| fw.slots[s].is_some()).collect();
        assert_eq!(occupied, vec![0, 2, 5]);
        assert_eq!((fw.names[0].as_str(), fw.names[2].as_str(), fw.names[5].as_str()), ("Music", "Movies", ""));
        assert_eq!((fw.startup_mode, fw.default_slot, fw.last_active), (1, 0, 2));
        assert_eq!(fw.master_volume_mode, 1);
        assert_eq!(fw.saved_master_volume, -40.0);
        // The mute is a session value: left as it was before the restore.
        assert!(fw.user_mute);
    }
    assert_eq!(c.with(|c| name_from_bytes(&c.state.device_name)), "Lounge");

    // Backing up again gives the same file.
    let second = backup_of(&c);
    assert_same(&second, &first);
}

#[test]
fn a_restore_with_presets_off_touches_no_preset() {
    let (f, c) = Fake::new(fake::three_presets());
    let doc = backup_of(&c);
    f.fw.lock().unwrap().names[2] = "Renamed".into();
    let loads_before = f.sets(vc::STORE::PRESET_LOAD.id).len();

    let options = RestoreOptions { presets: false, hardware_io: false, ..Default::default() };
    let report = restore(&c, &doc, options, &Cancel::default(), &Progress::default());

    assert!(report.completed, "{:?}", report.to_json());
    assert!(report.presets_restored.is_empty());
    assert_eq!(f.fw.lock().unwrap().names[2], "Renamed");
    assert_eq!(f.sets(vc::STORE::PRESET_LOAD.id).len(), loads_before);
    assert!(f.sets(vc::STORE::PRESET_SAVE.id).is_empty());
    assert!(f.sets(vc::STORE::FACTORY_RESET.id).is_empty());
}

#[test]
fn a_cancelled_restore_writes_nothing() {
    let (f, c) = Fake::new(fake::three_presets());
    let doc = backup_of(&c);
    let cancel = Cancel::default();
    cancel.cancel();

    let report = restore(&c, &doc, RestoreOptions::default(), &cancel, &Progress::default());

    assert!(report.cancelled && !report.completed);
    assert!(!report.wrote_anything);
    assert!(f.sets(vc::STORE::PRESET_SAVE.id).is_empty());
}

#[test]
fn a_refused_save_is_reported_and_the_restore_goes_on() {
    let (f, c) = Fake::new(fake::three_presets());
    let doc = backup_of(&c);
    f.fw.lock().unwrap().refuse.insert(vc::STORE::PRESET_SAVE.id);

    let report = restore(&c, &doc, RestoreOptions::default(), &Cancel::default(), &Progress::default());

    assert!(report.completed);
    assert!(report.presets_restored.is_empty());
    let failed = report.failed();
    assert_eq!(
        failed,
        vec![
            "Preset \"Music\" (the device did not save it)",
            "Preset \"Movies\" (the device did not save it)",
            "Preset \"Preset 6\" (the device did not save it)",
            // Slot 3 was cleared before its save (so the save could be
            // confirmed), so the active preset is not there to select.
            "Selecting preset 3 (the device would not load it)",
        ]
    );
}

#[test]
fn a_windows_backup_restores_onto_this_device() {
    let windows = deserialize(include_str!("testdata/windows.dspibackup")).unwrap();
    let (f, c) = Fake::new(fake::three_presets());

    // Presets and device settings only: the fixture's Control Surfaces need
    // a firmware that has them, its interfaces a register file that applies
    // them, and the fake's radio does not take writes.
    let options = RestoreOptions { control_surfaces: false, control_interfaces: false, wireless: false, ..Default::default() };
    let report = restore(&c, &windows, options, &Cancel::default(), &Progress::default());

    assert!(report.completed, "{:?}", report.to_json());
    assert_eq!(report.presets_restored, vec!["Music", "Movies"]);
    assert_eq!(report.presets_removed, vec!["Preset 6"]);
    let fw = f.fw.lock().unwrap();
    assert_eq!((fw.names[0].as_str(), fw.names[2].as_str()), ("Music", "Movies"));
    assert!(fw.slots[5].is_none());
    assert_eq!((fw.startup_mode, fw.default_slot, fw.last_active), (1, 0, 2));
    assert_eq!(fw.master_volume_mode, 0);
    assert_eq!(fw.saved_master_volume, -20.0);
    drop(fw);
    assert_eq!(c.with(|c| name_from_bytes(&c.state.source_names[7])), "Phone");
}

/// The IO-only apply (independent output config, and a board's own wiring
/// kept under a preset): the hardware SETs go out, the audio bulk does not.
#[test]
fn an_io_only_apply_writes_the_hardware_and_leaves_the_audio() {
    use crate::presetfile::{self, IMPORT_HARDWARE, IMPORT_IO_ONLY};
    let (f, c) = Fake::new(fake::three_presets());
    let before = f.live_state();
    let doc = presetfile::parse(include_str!("../testdata/macos_1.1.7.dspipreset")).unwrap();

    c.with(|c| c.import_preset(&doc, IMPORT_HARDWARE | IMPORT_IO_ONLY)).unwrap();

    // The hardware went out in its own SETs.
    assert_eq!(f.sets(vc::INPUT::SPDIF_RX_COUNT.id), vec![(0, vec![2])]);
    assert!(!f.sets(vc::INPUT::DECODE_CONFIG.id).is_empty());
    // The audio on the device, and in the core, is what it was, not the file's.
    let after = f.live_state();
    let out = before.num_input_channels as usize;
    assert_eq!(after.filters, before.filters);
    assert_eq!(after.channel_names, before.channel_names);
    assert_eq!(after.master_volume_db, before.master_volume_db);
    assert_eq!(after.user_volume_db, before.user_volume_db);
    assert_eq!(c.with(|c| c.state.filters), before.filters);
    assert_eq!(c.with(|c| name_from_bytes(&c.state.channel_names[out])), "Sub");
}

/// The link a restore gates its wired-only writes on: USB, a DSPi Link hub
/// or the board's Wi-Fi (Windows `LinkOf`), not every remote link a hub.
#[test]
fn the_link_kind_follows_the_transport() {
    use crate::transport::{LinkKind, TransportCaps};
    use super::devio::Ctx;
    use super::radio_plan::Link;
    let (f, c) = Fake::new(fake::three_presets());
    let (cancel, progress) = (Cancel::default(), Progress::default());
    for (caps, want) in [
        (TransportCaps::default(), Link::Usb),
        (TransportCaps { is_remote: true, retries_timed_out_reads: true, link: LinkKind::Hub }, Link::Hub),
        (TransportCaps { is_remote: true, retries_timed_out_reads: true, link: LinkKind::Wifi }, Link::Wifi),
    ] {
        *f.t.caps.lock().unwrap() = caps;
        let ctx = Ctx::new(&c, &cancel, &progress);
        assert_eq!((ctx.link, ctx.network), (want, caps.is_remote));
    }
}

/// The run's lock is taken once and released once: applying a document or
/// saving the output configuration inside the run must not take it again,
/// since the hub's lock is not counted and that inner release would let
/// another console in between the run's writes (Windows `ApplyLockedAsync`;
/// review M4).
#[test]
fn a_run_holds_its_lock_from_start_to_end() {
    let (f, c) = Fake::new(fake::three_presets());
    c.with(|c| c.set_channel_name(c.state.num_input_channels + 1, "Tweeter")).unwrap();
    let doc = backup_of(&c);
    assert!(doc.live.is_some(), "the put-back applied a document");
    let (_, taken, released) = *f.t.lock.lock().unwrap();
    assert_eq!((taken, released), (1, 1), "backup");

    *f.t.lock.lock().unwrap() = (true, 0, 0);
    let report = restore(&c, &doc, RestoreOptions::default(), &Cancel::default(), &Progress::default());
    assert!(report.completed, "{:?}", report.to_json());
    assert!(!report.presets_restored.is_empty());
    let (_, taken, released) = *f.t.lock.lock().unwrap();
    assert_eq!((taken, released), (1, 1), "restore");
}

/// The input-pair links the restored documents carry come back in the
/// report for the GUI to take on (Windows sets them per applied document;
/// review m22).
#[test]
fn a_restore_reports_the_documents_input_pair_links() {
    let (_f, c) = Fake::new(fake::three_presets());
    let linked = CaptureInput { app_version: "test".into(), links: 0b0101 };
    let doc = capture(&c, &linked, &Cancel::default(), &Progress::default()).unwrap_or_else(|e| panic!("{}", e.message));
    let report = restore(&c, &doc, RestoreOptions::default(), &Cancel::default(), &Progress::default());
    assert!(report.completed, "{:?}", report.to_json());
    assert_eq!(report.input_links, Some(0b0101));
    assert_eq!(report.to_json()["inputLinks"], 5);
}
