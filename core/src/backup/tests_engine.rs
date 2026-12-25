//! The backup and restore engine against a fake firmware (`fake.rs`): what a
//! backup reads and how it puts the device back, what a restore writes, and
//! the round trip (back up, restore, back up again: the same file).

use serde_json::Value;

use super::document::{deserialize, serialize, BackupDocument, StartupVolume};
use super::fake::{self, Fake};
use super::plan::RestoreOptions;
use super::{capture, restore, Cancel, CoreAccess, Progress};
use crate::monitor;
use crate::protocol::*;
use crate::registry::vc;

fn backup_of(c: &std::sync::Mutex<crate::DspiCore>) -> BackupDocument {
    capture(c, "test", &Cancel::default(), &Progress::default()).unwrap_or_else(|e| panic!("{}", e.message)).document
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

fn restored(c: &std::sync::Mutex<crate::DspiCore>, doc: &BackupDocument, options: RestoreOptions) -> super::RestoreReport {
    restore(c, doc, options, &Cancel::default(), &Progress::default())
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
    let off = (OFF_INPUT as u16).to_le_bytes();
    let changed = monitor::decode(&[0x02, 0x02, 0, 1, off[0], off[1], 1, 0, 3, 0, 0, 0, 2]);
    assert!(changed.contains("input.source "), "{changed}");
}

#[test]
fn a_backup_reads_every_preset_and_puts_the_device_back() {
    let (f, c) = Fake::new(fake::three_presets());
    let before = f.live();

    let doc = backup_of(&c);

    assert_eq!(doc.schema, 2);
    let d = &doc.device;
    assert_eq!((d.active_slot, d.startup_mode, d.default_slot), (Some(2), Some(1), Some(0)));
    assert_eq!(d.startup_volume, Some(StartupVolume { fixed: true, db: -40.0 }));
    assert_eq!(d.master_volume_db, Some(-12.5));
    assert_eq!(d.save_policy, Some((false, 5)));
    assert_eq!(doc.presets.iter().map(|p| (p.slot, p.name.as_str())).collect::<Vec<_>>(), vec![(0, "Music"), (2, "Movies"), (5, "")]);
    assert_eq!(doc.presets[0].document["global"]["masterVolumeDb"].as_f64(), Some(-20.0));
    assert_eq!(doc.presets[2].document["global"]["masterVolumeDb"].as_f64(), Some(-35.0));
    // What each brings back besides its sound is in the preset itself
    assert_eq!(doc.presets[0].document["global"]["recall"], 7);
    assert_eq!(d.name.as_deref(), Some("Lounge"));
    assert_eq!(d.input_source_names.as_ref().unwrap()[3], (3, "TV".to_string()));
    let config = d.output_config.as_ref().unwrap();
    assert!(config.io.get("dacHwMute").is_none() && d.dac_mute.is_some(), "the DAC mute is kept once");
    assert_eq!(config.limiters.as_ref().unwrap().len(), f.live_state().num_output_channels as usize);
    assert!(doc.control_surfaces.is_none(), "this firmware has none");

    // The active preset needed no load; it was loaded again at the end
    let loads: Vec<u16> = f.sets(vc::STORE::PRESET_LOAD.id).into_iter().map(|(s, _)| s).collect();
    assert_eq!(loads, vec![0, 5, 2]);
    assert_eq!(f.fw.lock().unwrap().last_active, 2);
    assert_eq!(f.live(), before);
    // Nothing of the walk was stored, and the speakers did not play it
    assert_eq!(f.fw.lock().unwrap().hold_ends, vec![0]);
    assert_eq!(f.sets(vc::ROUTE::USER_MUTE.id), vec![(0, vec![1]), (0, vec![0])]);
    assert_eq!(serialize(&deserialize(&serialize(&doc)).unwrap()), serialize(&doc));
}

/// Loading the other presets would lose them, and the file would hold
/// temporary values as if they were chosen.
#[test]
fn a_backup_is_refused_over_unsaved_or_temporary_changes() {
    use crate::saving::{SAVE_SOUND_AUTOMATIC, SAVE_SOUND_CHANGED};
    for (flags, slot) in [(SAVE_SOUND_CHANGED, 2), (SAVE_SOUND_AUTOMATIC, 2), (0, 4)] {
        let (f, c) = Fake::new(fake::three_presets());
        f.fw.lock().unwrap().save_flags = flags;
        if slot != 2 {
            f.fw.lock().unwrap().last_active = slot;
        }
        let e = capture(&c, "test", &Cancel::default(), &Progress::default()).unwrap_err();
        assert_eq!(e.message, "The backup was not made. The current sound is not saved to a preset. Save or revert it first, then back up again.");
        assert!(f.sets(vc::STORE::PRESET_LOAD.id).is_empty());
    }
}

#[test]
fn a_slot_the_device_will_not_stay_on_stops_the_backup() {
    let mut fw = fake::three_presets();
    fw.stuck_loads.insert(5);
    let (f, c) = Fake::new(fw);
    let before = f.live();
    let e = capture(&c, "test", &Cancel::default(), &Progress::default()).unwrap_err();
    assert_eq!(e.message, "The backup was not made. Preset slot 6 could not be loaded (the device did not stay on it).");
    assert_eq!((f.live(), f.fw.lock().unwrap().last_active), (before, 2));
    assert!(!f.fw.lock().unwrap().user_mute);
}

/// When every preset replaces the device's own wiring, it shows only with that
/// taken out of what the active preset recalls.
#[test]
fn the_devices_own_wiring_is_read_behind_presets_with_their_own() {
    let mut fw = fake::three_presets();
    fw.wiring = fw.factory[OFF_WIRING..OFF_WIRING + wiring::SIZE].to_vec();
    let own = fw.wiring[wiring::OUTPUT_BLOCK] & wiring::OUTPUT_BLOCK_COUNT;
    for slot in [0, 2, 5] {
        let image = fw.slots[slot].take().unwrap();
        fw.slots[slot] = Some(fake::with_state(&image, |s| {
            s.preset_recall |= PRESET_RECALL_WIRING;
            s.output_slot_count = 2;
        }));
    }
    let (f, c) = Fake::new(fw);
    let before = f.live();
    let doc = backup_of(&c);
    let device = &doc.device.output_config.as_ref().unwrap().io;
    assert_ne!(own, 2);
    assert_eq!((&device["outputSlotCount"], &doc.presets[0].document["io"]["outputSlotCount"]), (&own.into(), &2.into()));
    assert_eq!(f.live(), before, "the active preset has its wiring back");
}

#[test]
fn a_cancelled_backup_puts_the_device_back() {
    let (f, c) = Fake::new(fake::three_presets());
    let before = f.live();
    let cancel = std::sync::Arc::new(Cancel::default());
    f.fw.lock().unwrap().on_set = Some((vc::STORE::PRESET_LOAD.id, cancel.clone()));

    let e = capture(&c, "test", &cancel, &Progress::default()).unwrap_err();

    assert!(e.cancelled);
    assert_eq!((f.live(), f.fw.lock().unwrap().last_active), (before, 2));
    assert!(!f.fw.lock().unwrap().user_mute);
}

#[test]
fn a_restore_onto_a_changed_device_brings_back_the_backup() {
    let (f, c) = Fake::new(fake::three_presets());
    let first = backup_of(&c);

    // The device changes after the backup: a preset deleted, one added, one
    // renamed, another active, the volume at startup and the startup slot changed, the names too.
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
        fw.startup_volume = (0, 0.0);
        fw.user_mute = true;
    }
    c.with(|c| {
        c.set_device_name("Bedroom").unwrap();
        c.set_source_name(3, "Console").unwrap();
    });
    c.with(|c| c.get_preset_directory()).unwrap();

    let report = restored(&c, &first, RestoreOptions::default());

    assert!(report.completed(), "{:?}", report.to_json());
    assert_eq!(report.skipped, Vec::<String>::new());
    assert_eq!(report.presets_restored, vec!["\"Music\" (slot 1)", "slot 6", "\"Movies\" (slot 3)"]);
    assert_eq!(report.presets_removed, vec!["\"Extra\" (slot 8)"]);
    assert_eq!(report.settings_restored, vec!["Board name", "Input source names", "LG Sound Sync", "When settings are saved",
        "Inputs and outputs", "Master volume", "Startup preset", "DAC hardware mute", "UART control interface",
        "I2C control interface", "Output latency"]);
    {
        let fw = f.fw.lock().unwrap();
        let occupied: Vec<usize> = (0..fake::SLOTS).filter(|&s| fw.slots[s].is_some()).collect();
        assert_eq!(occupied, vec![0, 2, 5]);
        assert_eq!((fw.names[0].as_str(), fw.names[2].as_str(), fw.names[5].as_str()), ("Music", "Movies", ""));
        assert_eq!((fw.startup_mode, fw.default_slot, fw.last_active), (1, 0, 2));
        assert_eq!(fw.startup_volume, (1, -40.0));
        assert_eq!(fw.hold_ends.last(), Some(&0));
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
    let report = restored(&c, &doc, options);

    assert!(report.completed(), "{:?}", report.to_json());
    assert!(report.presets_restored.is_empty());
    assert_eq!(f.fw.lock().unwrap().names[2], "Renamed");
    assert_eq!(f.sets(vc::STORE::PRESET_LOAD.id).len(), loads_before);
    assert!(f.sets(vc::STORE::PRESET_SAVE.id).is_empty());
    assert!(f.sets(vc::STORE::RESET_SOUND.id).is_empty());
}

#[test]
fn a_cancelled_restore_writes_nothing() {
    let (f, c) = Fake::new(fake::three_presets());
    let doc = backup_of(&c);
    let cancel = Cancel::default();
    cancel.cancel();

    let report = restore(&c, &doc, RestoreOptions::default(), &cancel, &Progress::default());

    assert!(report.cancelled && !report.completed());
    assert!(!report.wrote_anything);
    assert!(f.sets(vc::STORE::PRESET_SAVE.id).is_empty());
}

#[test]
fn a_refused_save_is_reported_and_the_restore_goes_on() {
    let (f, c) = Fake::new(fake::three_presets());
    let doc = backup_of(&c);
    f.fw.lock().unwrap().refuse.insert(vc::STORE::PRESET_SAVE.id);

    let report = restored(&c, &doc, RestoreOptions::default());

    assert!(report.completed() && report.presets_restored.is_empty());
    let lines: Vec<&String> = report.skipped.iter().filter(|s| s.contains("could not be saved")).collect();
    assert_eq!(lines.len(), 3, "{:?}", report.skipped);
    assert!(lines[2].starts_with("Preset \"Movies\" (slot 3) could not be saved ("), "the active preset goes last: {lines:?}");
}

/// The save the device accepted and could not finish is a failure too, and the
/// slot keeps its old name.
#[test]
fn a_save_the_device_could_not_finish_is_reported() {
    let (f, c) = Fake::new(fake::three_presets());
    let mut doc = backup_of(&c);
    doc.presets[0].name = "New".into();
    f.fw.lock().unwrap().save_result = PRESET_ERR_FLASH_WRITE;

    let report = restored(&c, &doc, RestoreOptions::default());

    assert!(report.completed() && report.presets_restored.is_empty());
    assert_eq!(report.skipped.len(), 3, "{:?}", report.skipped);
    assert_eq!(f.fw.lock().unwrap().names[0], "Music");
}

/// A file of the older format from the Windows Console.
#[test]
fn a_windows_backup_restores_onto_this_device() {
    let windows = deserialize(include_str!("testdata/windows.dspibackup")).unwrap();
    let (f, c) = Fake::new(fake::three_presets());

    // The fake has no control surfaces and no radio
    let report = restored(&c, &windows, RestoreOptions::default());

    assert!(report.completed(), "{:?}", report.to_json());
    assert_eq!(report.presets_restored, vec!["\"Music\" (slot 1)", "\"Movies\" (slot 3)"]);
    assert_eq!(report.presets_removed, vec!["slot 6"]);
    assert!(report.skipped.contains(&"Control surfaces (not supported by this firmware)".to_string()), "{:?}", report.skipped);
    eprintln!("{:#?}", report.skipped);
    let fw = f.fw.lock().unwrap();
    assert_eq!((fw.names[0].as_str(), fw.names[2].as_str()), ("Music", "Movies"));
    assert!(fw.slots[5].is_none());
    assert_eq!((fw.startup_mode, fw.default_slot, fw.last_active), (1, 0, 2));
    assert_eq!(fw.startup_volume, (1, -20.0));
    // That backup's device kept the volume and the wiring apart from its presets
    for slot in [0, 2] {
        assert_eq!(fw.slots[slot].as_ref().unwrap()[OFF_PRESET_OPTIONS], PRESET_RECALL_INPUT | PRESET_RECALL_USER_VOLUME);
    }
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

/// Radio and control interface writes go only over the board's own USB port.
#[test]
fn only_a_local_usb_link_counts_as_one() {
    use super::devio::Ctx;
    use crate::transport::{LinkKind, TransportCaps};
    let (f, c) = Fake::new(fake::three_presets());
    let (cancel, progress) = (Cancel::default(), Progress::default());
    let remote = |link| TransportCaps { is_remote: true, retries_timed_out_reads: true, link };
    for (caps, local) in [(TransportCaps::default(), true), (remote(LinkKind::Hub), false), (remote(LinkKind::Wifi), false), (remote(LinkKind::Ble), false)] {
        *f.t.caps.lock().unwrap() = caps;
        let ctx = Ctx::new(&c, &cancel, &progress);
        assert_eq!((ctx.local_usb, ctx.network), (local, caps.is_remote));
    }
}

/// The run's lock is taken once and released once: applying a document inside
/// the run must not take it again, since the hub's lock is not counted and that
/// inner release would let another console in between.
#[test]
fn a_run_holds_its_lock_from_start_to_end() {
    let (f, c) = Fake::new(fake::three_presets());
    let doc = backup_of(&c);
    let taken_and_released = || {
        let l = *f.t.lock.lock().unwrap();
        (l.1, l.2)
    };
    assert_eq!(taken_and_released(), (1, 1), "backup");
    *f.t.lock.lock().unwrap() = (true, 0, 0);
    let report = restored(&c, &doc, RestoreOptions::default());
    assert!(report.completed() && !report.presets_restored.is_empty(), "{:?}", report.to_json());
    assert_eq!(taken_and_released(), (1, 1), "restore");
}

/// SETs of `ids`, in order, as (index into `ids`, wValue).
fn order(f: &Fake, ids: &[u16]) -> Vec<(usize, u16)> {
    f.t.requests().iter().filter(|r| r.dir == crate::transport::Dir::Set)
        .filter_map(|r| Some((ids.iter().position(|i| *i == r.id())?, r.w_value))).collect()
}

/// A preset is stored with its name, and the device stores its settings last
/// (macOS testRestoreNamesAPresetBeforeSavingIt).
#[test]
fn a_preset_is_named_before_it_is_saved() {
    let (f, c) = Fake::new(fake::three_presets());
    let mut doc = backup_of(&c);
    doc.presets.retain(|p| p.slot == 2);
    let ids = [vc::STORE::PRESET_NAME.id, vc::STORE::PRESET_SAVE.id];
    let before = order(&f, &ids).len();
    let options = RestoreOptions { remove_presets_not_in_backup: false, ..Default::default() };
    assert!(restored(&c, &doc, options).completed());
    assert_eq!(order(&f, &ids)[before..], [(0, 2), (1, 2)]);
}

/// The input is back before the outputs sound again (macOS
/// testBackupPutsTheInputAndVolumesBackBeforeTheDeviceSaves).
#[test]
fn a_backup_puts_the_input_back_before_it_unmutes() {
    let (f, c) = Fake::new(fake::three_presets());
    backup_of(&c);
    let seen = order(&f, &[vc::ROUTE::USER_MUTE.id, vc::STORE::PRESET_LOAD.id, vc::INPUT::SOURCE.id]);
    let kinds: Vec<usize> = seen.iter().map(|s| s.0).collect();
    assert_eq!(kinds, [0, 1, 1, 1, 2, 0], "mute, load, put the input back, unmute");
}

/// Channel links are part of a preset's sound: each comes back as its preset
/// had it, whatever is linked on the device meanwhile.
#[test]
fn channel_links_come_back_with_their_preset() {
    use crate::links::LINK_ALL_BANDS;
    use crate::types::{ChannelLink, LINK_S_INPUTS};
    let linked = ChannelLink { channels: 0b11, settings: LINK_S_INPUTS, eq_bands: LINK_ALL_BANDS, ..Default::default() };
    let mut fw = fake::three_presets();
    for slot in [0, 2, 5] {
        let image = fw.slots[slot].take().unwrap();
        fw.slots[slot] = Some(fake::with_state(&image, |s| {
            s.links = Default::default();
            if slot == 5 {
                s.links[0] = linked;
            }
        }));
    }
    let (f, c) = Fake::new(fw);
    let doc = backup_of(&c);
    let plain = fake::with_state(&f.live(), |s| s.links[0] = ChannelLink { channels: 0b1100, ..linked });
    f.fw.lock().unwrap().slots[5] = Some(plain);

    let report = restored(&c, &doc, RestoreOptions::default());

    assert!(report.completed(), "{:?}", report.to_json());
    let fw = f.fw.lock().unwrap();
    let links = |slot: usize| fake::state_of(fw.slots[slot].as_ref().unwrap()).links;
    assert_eq!(links(5)[0], linked);
    assert!(links(5)[1..].iter().chain(&links(2)).all(|l| !l.is_active()));
}

/// A restore that stops leaves the device's own settings as they were stored
/// before it, on the preset it was on.
#[test]
fn a_restore_that_stops_puts_the_device_settings_back() {
    let (f, c) = Fake::new(fake::three_presets());
    let doc = backup_of(&c);
    f.fw.lock().unwrap().startup_volume = (0, -10.0);
    f.fw.lock().unwrap().last_active = 5;
    let cancel = std::sync::Arc::new(Cancel::default());
    f.fw.lock().unwrap().on_set = Some((vc::STORE::PRESET_SAVE.id, cancel.clone()));

    let report = restore(&c, &doc, RestoreOptions::default(), &cancel, &Progress::default());

    assert!(report.cancelled && report.wrote_anything && !report.completed());
    assert_eq!(report.skipped, Vec::<String>::new());
    assert!(!f.sets(vc::ROUTE::STARTUP_VOLUME.id).is_empty(), "it was written before the stop");
    let fw = f.fw.lock().unwrap();
    assert_eq!(fw.hold_ends, vec![0, 2]); // the backup saved, the restore discarded
    assert!(report.settings_put_back.is_some() && report.settings_restored.is_empty(), "{:?}", report.to_json());
    assert_eq!(report.presets_restored.len(), 1, "the save under way was finished");
    assert_eq!(fw.startup_volume, (0, -10.0));
    assert_eq!(fw.last_active, 5);
    assert!(!fw.user_mute);
}

/// A device that goes away drops what it had not stored, so none of its
/// settings count as restored.
#[test]
fn a_device_lost_during_a_restore_is_not_reported_as_restored() {
    let (f, c) = Fake::new(fake::three_presets());
    let doc = backup_of(&c);
    let lost = std::sync::atomic::AtomicBool::new(false);
    let report = std::thread::scope(|s| {
        s.spawn(|| {
            while f.sets(vc::STORE::PRESET_SAVE.id).is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            c.with(|c| c.device_manager.disconnect());
            lost.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        restored(&c, &doc, RestoreOptions::default())
    });
    assert!(lost.into_inner());
    assert!(report.aborted.is_some() && !report.completed(), "{:?}", report.to_json());
    assert!(report.settings_restored.is_empty() && report.settings_put_back.is_some(), "{:?}", report.to_json());
}

/// A preset with its own wiring gets it back, and it stays out of the
/// device's; the others play the device's (macOS testRestoreKeepsOwnWiring).
#[test]
fn a_presets_own_wiring_stays_its_own() {
    let mut fw = fake::three_presets();
    let image = fw.slots[0].take().unwrap();
    fw.slots[0] = Some(fake::with_state(&image, |s| {
        s.preset_recall |= PRESET_RECALL_WIRING;
        s.output_slot_count = 2;
    }));
    let (f, c) = Fake::new(fw);
    let doc = backup_of(&c);
    f.fw.lock().unwrap().slots[0] = None;
    let own = f.live_state().output_slot_count;
    assert_ne!(own, 2);

    let report = restored(&c, &doc, RestoreOptions::default());

    assert!(report.completed() && report.skipped.is_empty(), "{:?}", report.to_json());
    let fw = f.fw.lock().unwrap();
    let stored = |slot: usize| {
        let s = fake::state_of(fw.slots[slot].as_ref().unwrap());
        (s.preset_recall & PRESET_RECALL_WIRING != 0, s.output_slot_count)
    };
    assert_eq!((stored(0), stored(2), stored(5)), ((true, 2), (false, own), (false, own)));
    assert_eq!(fw.wiring[wiring::OUTPUT_BLOCK] & wiring::OUTPUT_BLOCK_COUNT, own);
    assert_eq!(f.live_state().output_slot_count, own);
}

/// What a preset of the backup says nothing about is not taken from the preset
/// restored before it (macOS testRestoreFillsWhatThePresetLacks).
#[test]
fn a_presets_gaps_get_the_factory_state() {
    let (f, c) = Fake::new(fake::three_presets());
    let mut doc = backup_of(&c);
    let movies = doc.presets.iter_mut().find(|p| p.slot == 2).unwrap();
    movies.document = serde_json::json!({ "global": { "recall": 1 } });

    let report = restored(&c, &doc, RestoreOptions::default());

    assert!(report.completed() && report.skipped.is_empty(), "{:?}", report.to_json());
    let s = f.live_state();
    assert!(s.filters.iter().flatten().all(|b| b.gain == 0.0));
    assert!(s.matrix_routing.iter().flatten().all(|on| !on));
    assert!(s.links.iter().all(|l| !l.is_active()));
    assert_eq!(s.tone_mode, 0);
}

/// A write that does not wait and is refused lands in the report under its
/// step, not as a notice in the main window.
#[test]
fn late_refusals_are_reported_with_their_step() {
    let (f, c) = Fake::new(fake::three_presets());
    let doc = backup_of(&c);
    f.fw.lock().unwrap().refuse.insert(vc::INPUT::LG_SOUND_SYNC_ENABLE.id);
    let queue = c.with(|c| c.device_manager.refusals());
    while queue.take().is_some() {}
    let report = restored(&c, &doc, RestoreOptions::default());
    let line = report.skipped.iter().find(|s| s.contains("LG_SOUND_SYNC_ENABLE"));
    assert!(line.is_some_and(|l| l.starts_with("Device settings: ") && l.contains(" was refused (")), "{:?}", report.skipped);
    assert!(queue.take().is_none());
}

/// An older Linux file with unsaved changes: they come back unsaved, over the
/// active preset.
#[test]
fn an_older_files_unsaved_changes_come_back_unsaved() {
    let (f, c) = Fake::new(fake::three_presets());
    let mut doc = backup_of(&c);
    let mut live = doc.presets.iter().find(|p| p.slot == 2).unwrap().document.clone();
    live["channels"][8]["name"] = "Tweeter".into();
    doc.unsaved = Some(live);
    let report = restored(&c, &doc, RestoreOptions::default());
    assert!(report.completed() && report.settings_restored.contains(&"Unsaved changes".to_string()), "{:?}", report.to_json());
    assert_eq!(name_from_bytes(&f.live_state().channel_names[8]), "Tweeter");
    let stored = fake::state_of(f.fw.lock().unwrap().slots[2].as_ref().unwrap());
    assert_eq!(name_from_bytes(&stored.channel_names[8]), "Sub");
}
