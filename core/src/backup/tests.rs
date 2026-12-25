//! The backup file and what a restore takes from it, without a device: the
//! macOS Console's `DeviceBackupTests`, and files of the older format.

use serde_json::{json, Value};

use super::cs_plan;
use super::document::*;
use super::plan::{self, RestoreOptions, Step, Timing};
use crate::presetfile::filled_for_restore;
use crate::protocol::*;

const MACOS: &str = include_str!("testdata/macos.dspibackup");
const WINDOWS: &str = include_str!("testdata/windows.dspibackup");
/// The shape the Linux Console 1.1.7-beta3 wrote: channel groups and the
/// unsaved changes.
const LINUX_BETA3: &str = include_str!("testdata/linux-beta3.dspibackup");

fn preset(slot: i64, name: &str) -> BackupPreset {
    let band = json!({ "type": 1, "freqHz": 1000, "q": 0.707, "gain": -3, "qp": 0.707, "bypass": false });
    let document = json!({ "schemaVersion": 1, "meta": { "name": name },
        "channels": [{ "channelId": 0, "inputIndex": 0, "isOutput": false, "eq": [band] }] });
    BackupPreset { slot, name: name.into(), document }
}

fn sample() -> BackupDocument {
    BackupDocument {
        schema: SCHEMA,
        meta: BackupMeta {
            saved_utc: "2026-12-10T10:00:00Z".into(),
            platform: Some("RP2350".into()),
            firmware_version: Some("1.1.7".into()),
            wire_format_version: 36,
            ..Default::default()
        },
        device: DeviceBlock {
            name: Some("Living Room".into()),
            input_source_names: Some(vec![(0, "Mac".into()), (1, "TV".into())]),
            startup_mode: Some(1),
            default_slot: Some(2),
            active_slot: Some(1),
            master_volume_db: Some(-12.5),
            startup_volume: Some(StartupVolume { fixed: true, db: -30.0 }),
            save_policy: Some((true, 10)),
            output_config: Some(OutputConfig { io: json!({}), limiters: None, decode: None }),
            output_latency_id: Some(2),
            ..Default::default()
        },
        presets: vec![preset(3, "Music"), preset(1, "Movies"), preset(0, "Flat")],
        control_surfaces: Some(ControlSurfacesBlock {
            caps_version: cs_plan::CHANNEL_MASK_CAPS,
            bindings: vec!["01".to_string() + &"0".repeat(46)],
            names: vec!["Mute".into()],
            ..Default::default()
        }),
        control_interfaces: Some(ControlInterfacesBlock { uart: Some("0010110000c20100".into()), i2c: None }),
        wireless: Some(WirelessBlock { bluetooth_config: Some(7), ..Default::default() }),
        ..Default::default()
    }
}

fn keys(v: &Value) -> Vec<&str> {
    v.as_object().unwrap().keys().map(String::as_str).collect()
}

// ── The file ────────────────────────────────────────────────────────

#[test]
fn a_backup_round_trips() {
    let doc = sample();
    assert_eq!(deserialize(&serialize(&doc)).unwrap(), doc);
}

/// Swift's JSONEncoder with `.prettyPrinted` and `.sortedKeys`, character for
/// character, so files compare whichever Console saved them.
#[test]
fn a_macos_file_is_written_back_byte_for_byte() {
    let doc = deserialize(MACOS).unwrap();
    assert_eq!(serialize(&doc), MACOS);
    assert_eq!(doc.device.name.as_deref(), Some("Salon é"));
    assert_eq!(doc.device.save_policy, Some((true, 10)));
    assert_eq!(doc.recall(&doc.presets[0]), PRESET_RECALL_INPUT | PRESET_RECALL_USER_VOLUME);
    let wireless = doc.wireless.unwrap();
    assert_eq!(wireless.restore_settings(), vec![(0, 7), (2, 9)]);
    assert_eq!(wireless.vban_stream_name.as_deref(), Some("Stream1"));
    let cs = doc.control_surfaces.unwrap();
    assert_eq!((cs.automations_armed, cs.names[0].as_str()), (Some(true), "Mute / dim"));
}

#[test]
fn the_file_has_the_macos_keys_and_no_secrets() {
    let v = sample().to_value();
    assert_eq!(keys(&v), ["controlInterfaces", "controlSurfaces", "device", "meta", "presets", "schema", "wireless"]);
    assert_eq!(keys(&v["wireless"]), ["bluetoothConfig"]);
    let text = serialize(&sample()).to_lowercase();
    assert!(!text.contains("passphrase") && !text.contains("token"));
}

#[test]
fn hex_records_parse_strictly() {
    let macro_record = crate::cs::Macro { name: "Night".into(), steps: vec![Default::default(); 2] }.encode();
    assert_eq!(macro_record.len(), 132);
    assert_eq!(unhex(&hex(&macro_record)).as_deref(), Some(&macro_record[..]));
    assert_eq!((unhex("abc"), unhex("zz")), (None, None));
}

#[test]
fn unknown_keys_and_a_newer_schema_are_read() {
    let doc = deserialize(
        r#"{ "schema": 7, "futureTopLevel": {"x": 1},
             "meta": {"savedUtc": "2030-01-01T00:00:00Z", "platform": "RP2350", "somethingNew": true},
             "device": {"name": "Den", "brandNewSetting": 5, "startupMode": 0},
             "presets": [{"slot": 2, "name": "A", "document": {"schemaVersion": 9, "channels": [], "newBlock": {}}, "extra": 1}] }"#,
    ).unwrap();
    assert!(doc.schema == 7 && doc.is_newer());
    assert_eq!((doc.device.name.as_deref(), doc.device.startup_mode), (Some("Den"), Some(0)));
    assert_eq!(doc.presets.iter().map(|p| p.slot).collect::<Vec<_>>(), [2]);
}

/// The country is fixed in the firmware, so a restore never writes it.
#[test]
fn a_wifi_country_in_a_file_is_ignored() {
    let doc = deserialize(r#"{"schema": 1, "device": {"name": "Den"}, "presets": [],
                              "wireless": {"bluetoothConfig": 7, "country": "GB", "wifiCountry": "GB"}}"#).unwrap();
    assert_eq!(doc.wireless.as_ref().unwrap().restore_settings(), vec![(0, 7)]);
    assert!(!serialize(&doc).to_lowercase().contains("country"));
}

#[test]
fn missing_sections_and_bad_entries_are_tolerated() {
    let doc = deserialize(
        r#"{ "schema": 1,
             "device": {"name": 42, "startupMode": "x", "inputSourceNames": [{"source": 0, "name": "USB"}, {"bogus": 1}]},
             "presets": [{"slot": 0, "name": "Good", "document": {"channels": []}}, {"name": "No slot", "document": {}},
                         {"slot": 1, "name": "No document"}, "not even an object"],
             "controlSurfaces": {"bindings": ["zz", "00"], "capsVersion": "nine"} }"#,
    ).unwrap();
    assert_eq!((&doc.device.name, doc.device.startup_mode), (&None, None));
    assert_eq!(doc.device.input_source_names, Some(vec![(0, "USB".to_string())]));
    assert_eq!(doc.presets.iter().map(|p| p.slot).collect::<Vec<_>>(), [0]);
    assert!(doc.control_interfaces.is_none() && doc.wireless.is_none());
    assert_eq!(doc.control_surfaces.as_ref().unwrap().caps_version, 0);
    // The slot had a preset, so a restore must not empty it
    assert_eq!(plan::slots_to_remove(&doc, 0b111), [2]);
}

#[test]
fn other_json_is_rejected() {
    for text in ["{}", "[1,2]", "null", "not json", r#"{"schema": 0}"#, r#"{"schemaVersion": 1, "global": {}, "channels": []}"#] {
        let e = deserialize(text).unwrap_err();
        assert!(e.starts_with("Not a valid DSPi backup file: "), "{text}: {e}");
    }
    assert!(deserialize("\u{feff}{\"schema\": 2}").is_ok(), "a byte-order mark is skipped");
}

// ── The order of a restore ──────────────────────────────────────────

fn slots(doc: &BackupDocument) -> Vec<i64> {
    plan::preset_order(doc).iter().map(|p| p.slot).collect()
}

#[test]
fn the_active_preset_is_restored_last() {
    let mut doc = sample();
    assert_eq!(slots(&doc), [0, 3, 1]);
    doc.presets.extend([preset(3, "Dup"), preset(10, "Out"), preset(-1, "Neg")]);
    assert_eq!(slots(&doc), [0, 3, 1]);
    assert_eq!(plan::preset_order(&doc)[1].name, "Music", "the first of two for a slot");
}

#[test]
fn pins_are_released_first_and_presets_precede_the_controls() {
    use Step::*;
    let doc = sample();
    let all = plan::steps(&doc, &RestoreOptions::default(), 0b10_0000_0001);
    assert_eq!(all, [ReleasePins, DeviceSettings, Wireless, Wiring, MasterVolume, Preset(0), Preset(3), Preset(1), RemovePreset(9),
                     Startup, ControlSurfaces, ControlInterfaces, OutputLatency]);
    let keep = RestoreOptions { remove_presets_not_in_backup: false, ..Default::default() };
    assert!(!plan::steps(&doc, &keep, 0x3FF).iter().any(|s| matches!(s, RemovePreset(_))));

    let none = BackupDocument { control_surfaces: None, control_interfaces: None, ..sample() };
    assert!(!plan::steps(&none, &RestoreOptions::default(), 0).contains(&ReleasePins), "nothing to release");
    // Presets of a backup without any say nothing about the device's
    let empty = BackupDocument { presets: vec![], ..sample() };
    assert!(plan::slots_to_remove(&empty, 0x3FF).is_empty());
}

#[test]
fn an_unticked_section_is_left_alone() {
    use Step::*;
    let mut doc = sample();
    doc.device.dac_mute = Some(json!({ "enabled": true }));
    let off = RestoreOptions { presets: false, remove_presets_not_in_backup: true, hardware_io: false, device_settings: false,
                               control_surfaces: false, control_interfaces: false, wireless: false };
    assert_eq!(plan::steps(&doc, &off, 0x3FF), []);
    let only = |o: RestoreOptions| plan::steps(&doc, &o, 0x3FF);
    assert_eq!(only(RestoreOptions { hardware_io: true, ..off }), [ReleasePins, Wiring, DacMute]);
    assert_eq!(only(RestoreOptions { device_settings: true, ..off }), [DeviceSettings, MasterVolume, OutputLatency]);
    assert_eq!(only(RestoreOptions { control_surfaces: true, ..off }), [ReleasePins, ControlSurfaces]);
    assert_eq!(only(RestoreOptions { control_interfaces: true, ..off }), [ReleasePins, ControlInterfaces]);
    assert_eq!(only(RestoreOptions { wireless: true, ..off }), [Wireless]);
}

#[test]
fn a_network_gets_more_time() {
    assert!(Timing::NETWORK.reload > Timing::USB.reload && Timing::NETWORK.source_land > Timing::USB.source_land);
    assert!(Timing::NETWORK.lock_renew_after.as_secs() < 60, "hubs drop a lock after a minute");
}

// ── Files from before the device saved its settings itself ──────────

fn older(device: &str) -> BackupDocument {
    let preset = |slot: i64, volume: i64, pin: i64| {
        json!({ "slot": slot, "name": format!("P{slot}"), "document": { "schemaVersion": 1,
                "global": { "masterVolumeDb": volume, "lgSoundSyncEnabled": slot == 1 }, "io": { "i2sBckPin": pin } } })
    };
    let device: Value = serde_json::from_str(device).unwrap();
    deserialize(&json!({ "schema": 1, "device": device, "presets": [preset(0, -10, 11), preset(1, -25, 12)] }).to_string()).unwrap()
}

fn bck(doc: &BackupDocument) -> i64 {
    doc.wiring().unwrap()["io"]["i2sBckPin"].as_i64().unwrap()
}

#[test]
fn an_older_file_with_settings_in_presets_uses_the_startup_preset() {
    let doc = older(r#"{"startupMode": 0, "defaultSlot": 1, "activeSlot": 0, "outputConfigMode": 1, "masterVolumeMode": 1}"#);
    assert_eq!(doc.master_volume_db(), Some(-25.0));
    assert_eq!(doc.startup_volume(), Some(StartupVolume { fixed: false, db: -25.0 }));
    assert_eq!((bck(&doc), doc.lg_sound_sync()), (12, Some(true)));

    let doc = older(r#"{"startupMode": 1, "defaultSlot": 1, "activeSlot": 0}"#);
    assert_eq!((bck(&doc), doc.lg_sound_sync()), (11, Some(false)));
    // The other preset's own values have no place any more
    assert!(doc.settings_lost(&doc.presets[0]).is_empty());
    assert_eq!(doc.settings_lost(&doc.presets[1]), ["LG Sound Sync", "master volume"]);
    // Its pins go with it
    let usual = PRESET_RECALL_INPUT | PRESET_RECALL_USER_VOLUME;
    assert_eq!(doc.recall(&doc.presets[0]), usual);
    assert_eq!(doc.recall(&doc.presets[1]), usual | PRESET_RECALL_WIRING);
}

#[test]
fn an_older_file_with_independent_settings_keeps_them() {
    let doc = older(r#"{"startupMode": 0, "defaultSlot": 1, "activeSlot": 0, "outputConfigMode": 0, "masterVolumeMode": 0,
                        "savedMasterVolumeDb": -40, "outputConfig": {"io": {"i2sBckPin": 20}}}"#);
    assert_eq!(doc.master_volume_db(), Some(-40.0));
    assert_eq!(doc.settings_lost(&doc.presets[0]), ["LG Sound Sync"], "the presets' pins and volume were never used");
    assert_eq!(doc.recall(&doc.presets[0]), PRESET_RECALL_INPUT | PRESET_RECALL_USER_VOLUME);
    assert_eq!(doc.startup_volume(), Some(StartupVolume { fixed: true, db: -40.0 }), "that firmware always started at it");
    assert_eq!(bck(&doc), 20);
}

#[test]
fn what_a_preset_recalls_survives_the_file() {
    let mut doc = sample();
    doc.presets[0].document["global"] = json!({ "recall": PRESET_RECALL_MASTER_VOLUME | PRESET_RECALL_WIRING });
    doc.presets[1].document["global"] = json!({ "recall": 0xF1 }); // bits a newer app may add
    let back = deserialize(&serialize(&doc)).unwrap();
    let recalls: Vec<u8> = back.presets.iter().map(|p| back.recall(p)).collect();
    assert_eq!(recalls, [PRESET_RECALL_MASTER_VOLUME | PRESET_RECALL_WIRING, PRESET_RECALL_INPUT, PRESET_RECALL_INPUT | PRESET_RECALL_USER_VOLUME]);
}

// ── schemaVersion 1: earlier Linux builds and the Windows Console ───

#[test]
fn a_newer_file_of_the_older_format_is_rejected() {
    let e = deserialize(r#"{ "schemaVersion": 99, "directory": {} }"#).unwrap_err();
    assert_eq!(e, "This backup was written by a newer version of DSPi Console (format 99, this build reads 1).");
}

#[test]
fn a_windows_file_becomes_the_current_document() {
    let doc = deserialize(WINDOWS).unwrap();
    assert_eq!((doc.schema, slots(&doc).len()), (SCHEMA, 2));
    assert_eq!(doc.startup_volume(), Some(StartupVolume { fixed: true, db: -20.0 }));
    assert!(doc.wiring().is_some() && doc.control_interfaces.is_some() && doc.wireless.is_some());
    // Saved again it is a file of the current format, with nothing lost
    let again = deserialize(&serialize(&doc)).unwrap();
    assert_eq!(again, BackupDocument { unsaved: None, kept_slots: vec![], ..doc });
}

/// The groups' channels take the place of the groups, and a page keeps the
/// title the panel drew for it.
#[test]
fn a_linux_file_with_channel_groups_keeps_their_channels() {
    let doc = deserialize(LINUX_BETA3).unwrap();
    assert_eq!(doc.meta.firmware_version.as_deref(), Some("1.1.7-beta3"));
    assert!(doc.unsaved.is_some(), "what was not saved when it was made");
    let block = doc.control_surfaces.as_ref().unwrap();
    assert!(block.caps_version < cs_plan::CHANNEL_MASK_CAPS && !block.groups.as_ref().unwrap().is_empty());
    let plan = cs_plan::build(block, &super::tests_cs_plan::targeted_caps(8, 8), doc.input_count());
    assert_eq!(plan.skipped, Vec::<String>::new());
    let c = &plan.config;
    assert_eq!((c.bindings[0].targets, c.bindings[1].targets), (0b1010, 1 << 3));
    assert_eq!((c.ir[0].targets, c.macros[0].name.as_str(), c.macros[0].steps[0].targets), (0b1010, "Night", 0b1010));
    assert_eq!((c.pages[0].targets, c.pages[0].label.as_str()), (0b1010, "Subs Gain"));
}

// ── What a preset's document lacks ──────────────────────────────────

#[test]
fn a_restore_fills_what_the_document_lacks() {
    let doc = json!({ "channels": [{ "channelId": 0, "inputIndex": 0, "isOutput": false, "eq": [] }] });
    let filled = filled_for_restore(&doc, 2, 4, true);
    for key in ["loudness", "crossfeed", "leveller", "psybass", "subharm", "tube", "spatial", "upmix"] {
        assert_eq!(filled[key]["enabled"], false, "{key}");
    }
    assert_eq!(filled["decode"]["enabled"], true);
    // An empty EQ becomes a flat band, which flattens the whole bank
    assert_eq!(filled["channels"][0]["eq"].as_array().unwrap().len(), 1);
    let channels = filled["channels"].as_array().unwrap();
    assert_eq!(channels.len(), 6, "one more input, four outputs");
    let outputs: Vec<&Value> = channels.iter().filter(|c| c["isOutput"] == true).collect();
    assert_eq!(outputs.len(), 4);
    assert!(outputs.iter().all(|c| !c["crossover"].as_array().unwrap().is_empty() && c["limiter"].is_object()));
    // Every crosspoint is named, so none keeps a previous preset's routing
    let matrix = filled["matrix"].as_array().unwrap();
    assert_eq!(matrix.len(), 32);
    assert!(matrix.iter().all(|x| x["enabled"] == false));
}

#[test]
fn a_restore_fills_only_what_the_device_has() {
    let doc = json!({ "matrix": [{ "input": 0, "output": 0, "enabled": true }] });
    let filled = filled_for_restore(&doc, 0, 1, false);
    assert!(filled.get("upmix").is_none());
    let matrix = filled["matrix"].as_array().unwrap();
    assert_eq!((matrix.len(), &matrix[0]["enabled"]), (8, &json!(true)));
}
