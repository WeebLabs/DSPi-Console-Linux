//! The `.dspibackup` file (macOS `DeviceBackup.swift`, schema 2): every
//! occupied preset slot as a whole preset document, plus the device's own
//! settings, which no preset carries.
//!
//! The file has the macOS Console's keys and layout, so it moves between the
//! two Consoles. The reader is forgiving: unknown keys are ignored, missing or
//! mistyped ones take defaults, a bad entry drops only itself, and a newer
//! `schema` is read as far as this build understands it. Whether a value still
//! applies is decided at restore time. Files of the older format
//! (`schemaVersion` 1, earlier Linux builds and the Windows Console) are turned
//! into this one by `old.rs` when they are read.
//!
//! Control surface and control interface records are the firmware's own wire
//! bytes in hex, so nothing a newer firmware stored is lost. The Wi-Fi network,
//! its password, the control token and pairings are never in the file.

use serde_json::{json, Value};
use std::collections::BTreeMap;

use crate::protocol::*;

pub const SCHEMA: i64 = 2;

// ── Lenient reading ─────────────────────────────────────────────────

pub(super) fn whole(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 1e15).map(|f| f as i64))
}
pub(super) fn int(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(whole)
}
pub(super) fn float(v: &Value, key: &str) -> Option<f32> {
    v.get(key).and_then(Value::as_f64).map(|f| f as f32)
}
pub(super) fn flag(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(Value::as_bool)
}
pub(super) fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}
pub(super) fn object<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|b| b.is_object())
}
pub(super) fn list<'a>(v: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    v.get(key).and_then(Value::as_array)
}
/// One string per entry; one that is not a string is an empty record, so the
/// rest keep their slots.
fn strings(v: &Value, key: &str) -> Vec<String> {
    list(v, key).into_iter().flatten().map(|s| s.as_str().unwrap_or("").to_string()).collect()
}

/// An object of the entries that have a value (Swift leaves out nil).
fn present(entries: Vec<(&str, Option<Value>)>) -> Value {
    Value::Object(entries.into_iter().filter_map(|(k, v)| Some((k.to_string(), v?))).collect())
}
fn some<T: Into<Value>>(v: Option<T>) -> Option<Value> {
    v.map(Into::into)
}

// ── Hex records ─────────────────────────────────────────────────────

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Either case, whitespace ignored; None for an odd length or another character.
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = s.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_digit(16).map(|d| d as u8)).collect();
    let digits = digits?;
    (digits.len() % 2 == 0).then(|| digits.chunks(2).map(|p| p[0] << 4 | p[1]).collect())
}

// ── The document ────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackupDocument {
    pub schema: i64,
    pub meta: BackupMeta,
    pub device: DeviceBlock,
    pub presets: Vec<BackupPreset>,
    pub control_surfaces: Option<ControlSurfacesBlock>,
    pub control_interfaces: Option<ControlInterfacesBlock>,
    pub wireless: Option<WirelessBlock>,

    // Not in the file:
    /// Slots the file names but holds no usable preset for. They had one, so a
    /// restore never removes a preset from them.
    pub kept_slots: Vec<i64>,
    /// Unsaved changes over the active preset, in a file of the older format.
    pub unsaved: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackupMeta {
    /// ISO-8601 UTC; empty when unknown.
    pub saved_utc: String,
    pub app_version: Option<String>,
    /// "RP2040" / "RP2350".
    pub platform: Option<String>,
    pub firmware_version: Option<String>,
    pub wire_format_version: i64,
    pub serial: Option<String>,
    pub device_name: Option<String>,
}

/// What the device keeps apart from its presets. None: the device that was
/// backed up did not have it, and a restore leaves this one's alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceBlock {
    pub name: Option<String>,
    pub input_source_names: Option<Vec<(i64, String)>>,
    pub startup_mode: Option<i64>,
    pub default_slot: Option<i64>,
    pub active_slot: Option<i64>,
    /// The master volume at the time of the backup.
    pub master_volume_db: Option<f32>,
    pub startup_volume: Option<StartupVolume>,
    /// After the audio stops (else after a delay), and that delay in seconds.
    pub save_policy: Option<(bool, i64)>,
    pub lg_sound_sync: Option<bool>,
    /// Older files only: firmware that stored a master volume apart from the
    /// presets always started with it.
    pub saved_master_volume_db: Option<f32>,
    pub output_latency_id: Option<i64>,
    /// `{enabled, activeLow, pin, holdMs, releaseMs}`
    pub dac_mute: Option<Value>,
    pub output_config: Option<OutputConfig>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StartupVolume {
    /// Always start at `db`; else at the volume last in use.
    pub fixed: bool,
    pub db: f32,
}

/// Pins and clocks, the limiters by output and the AC-3 / DTS decoding, as a
/// preset document's blocks of the same names.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputConfig {
    pub io: Value,
    pub limiters: Option<Vec<Value>>,
    pub decode: Option<Value>,
}

impl OutputConfig {
    /// A preset document with only this in it, for a hardware-only import.
    pub fn as_document(&self) -> Value {
        let channels: Vec<Value> = self.limiters.iter().flatten().enumerate()
            .map(|(o, l)| json!({ "isOutput": true, "outputIndex": o, "limiter": l }))
            .collect();
        let mut d = json!({ "io": self.io, "channels": channels });
        if let Some(decode) = &self.decode {
            d["decode"] = decode.clone();
        }
        d
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BackupPreset {
    /// From 0.
    pub slot: i64,
    pub name: String,
    pub document: Value,
}

/// Wire records by slot. `caps_version` decides their layout, so read them only
/// through `cs_plan`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlSurfacesBlock {
    pub caps_version: i64,
    pub bindings: Vec<String>,
    pub names: Vec<String>,
    pub ir_commands: Vec<String>,
    /// Only in files from before `CS_CHANNEL_MASK_CAPS`, whose records point
    /// at these. Never written into a new backup.
    pub groups: Option<Vec<String>>,
    pub macros: Vec<String>,
    /// What starts each macro, by the same index.
    pub automations: Vec<String>,
    pub automations_armed: Option<bool>,
    pub display_config: Option<String>,
    pub display_pages: Vec<String>,
}

/// The 8-byte UART and I2C configs in hex.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlInterfacesBlock {
    pub uart: Option<String>,
    pub i2c: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WirelessBlock {
    /// The Bluetooth row's settings; kept for builds from before `sources`.
    pub bluetooth_config: Option<i64>,
    /// (source, `WIRELESS_*` bits) of every input the firmware has.
    pub sources: Option<Vec<(i64, i64)>>,
    /// The stream VBAN's auto switch takes; empty is no name.
    pub vban_stream_name: Option<String>,
}

impl WirelessBlock {
    /// What a restore writes, per source.
    pub fn restore_settings(&self) -> Vec<(i64, i64)> {
        match &self.sources {
            Some(s) if !s.is_empty() => s.clone(),
            _ => self.bluetooth_config.map(|c| (crate::types::WIRELESS_SOURCE_BLUETOOTH as i64, c)).into_iter().collect(),
        }
    }
}

// ── What a restore takes from it (older files included) ─────────────

/// `{io}` without the DAC mute, which is the device's and never a preset's.
pub fn shared_wiring(doc: &Value) -> Value {
    let mut io = object(doc, "io").cloned().unwrap_or_else(|| json!({}));
    if let Some(o) = io.as_object_mut() {
        o.remove("dacHwMute");
    }
    io
}

fn global<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    doc.get("global")?.get(key)
}

fn master_volume(doc: &Value) -> f32 {
    global(doc, "masterVolumeDb").and_then(Value::as_f64).unwrap_or(0.0) as f32
}

/// Each output's limiter. One Console wrote every preset of a file, so equal
/// settings are equal JSON.
fn limiters(doc: &Value) -> BTreeMap<i64, Option<&Value>> {
    list(doc, "channels").into_iter().flatten().filter(|c| flag(c, "isOutput") == Some(true))
        .map(|c| (int(c, "outputIndex").or_else(|| int(c, "channelId")).unwrap_or(-1), object(c, "limiter")))
        .collect()
}

impl BackupDocument {
    pub fn is_newer(&self) -> bool {
        self.schema > SCHEMA
    }

    /// The preset a device from before self-saving settings started with. What
    /// is now one setting per device comes from it when an older file kept it
    /// in the presets, as the firmware does when it takes over its own.
    fn startup_entry(&self) -> Option<&BackupPreset> {
        let d = &self.device;
        let slot = if d.startup_mode == Some(1) { d.active_slot } else { d.default_slot };
        let at = |slot: Option<i64>| self.presets.iter().find(|p| Some(p.slot) == slot);
        at(slot).or_else(|| at(d.active_slot)).or_else(|| self.presets.first())
    }

    fn startup_preset(&self) -> Option<&Value> {
        self.startup_entry().map(|p| &p.document)
    }

    /// The document an older file's device settings come from.
    pub(super) fn wiring_source(&self) -> Option<&Value> {
        self.startup_preset().or(self.unsaved.as_ref())
    }

    /// What a preset of an older file kept for itself and a restore cannot give
    /// it, because the device now has one value taken from the startup preset.
    pub fn settings_lost(&self, entry: &BackupPreset) -> Vec<&'static str> {
        let Some(kept) = self.startup_entry().filter(|k| k.slot != entry.slot) else { return vec![] };
        let (a, b, d) = (&kept.document, &entry.document, &self.device);
        let mut lost = Vec::new();
        if d.output_config.is_none() {
            if limiters(a) != limiters(b) {
                lost.push("output limiters");
            }
            if object(a, "decode") != object(b, "decode") {
                lost.push("AC-3 and DTS decoding");
            }
        }
        let lg = |d: &Value| global(d, "lgSoundSyncEnabled").and_then(Value::as_bool).unwrap_or(false);
        if d.lg_sound_sync.is_none() && lg(a) != lg(b) {
            lost.push("LG Sound Sync");
        }
        let own_volume = self.recall(entry) & PRESET_RECALL_MASTER_VOLUME != 0;
        if !own_volume && d.master_volume_db.is_none() && d.saved_master_volume_db.is_none() && master_volume(a) != master_volume(b) {
            lost.push("master volume");
        }
        lost
    }

    /// What a preset recalls besides its sound (`PRESET_RECALL_*`). In an older
    /// file whose presets kept the wiring, one with other pins than the startup
    /// preset gets wiring of its own.
    pub fn recall(&self, entry: &BackupPreset) -> u8 {
        if let Some(bits) = global(&entry.document, "recall").and_then(whole) {
            return bits as u8 & PRESET_RECALL_ALL;
        }
        let usual = PRESET_RECALL_INPUT | PRESET_RECALL_USER_VOLUME;
        let own = self.device.output_config.is_none()
            && self.startup_preset().is_some_and(|kept| shared_wiring(kept) != shared_wiring(&entry.document));
        if own { usual | PRESET_RECALL_WIRING } else { usual }
    }

    /// Pins, clocks, limiters and decoding to restore, as a preset document.
    pub fn wiring(&self) -> Option<Value> {
        let mut doc = match &self.device.output_config {
            Some(c) => c.as_document(),
            None => self.wiring_source()?.clone(),
        };
        doc["io"] = shared_wiring(&doc);
        Some(doc)
    }

    pub fn lg_sound_sync(&self) -> Option<bool> {
        self.device.lg_sound_sync
            .or_else(|| self.startup_preset().map(|d| global(d, "lgSoundSyncEnabled").and_then(Value::as_bool).unwrap_or(false)))
    }

    pub fn master_volume_db(&self) -> Option<f32> {
        self.device.master_volume_db.or(self.device.saved_master_volume_db).or_else(|| self.startup_preset().map(master_volume))
    }

    pub fn startup_volume(&self) -> Option<StartupVolume> {
        if self.device.startup_volume.is_some() {
            return self.device.startup_volume;
        }
        if let Some(db) = self.device.saved_master_volume_db {
            return Some(StartupVolume { fixed: true, db });
        }
        self.startup_preset().map(|_| StartupVolume { fixed: false, db: self.master_volume_db().unwrap_or(0.0) })
    }

    /// How many inputs the device that made the backup had; None when the file
    /// does not say. Its DSP channel numbers count from them.
    pub fn input_count(&self) -> Option<usize> {
        input_count(self.meta.platform.as_deref())
    }
}

pub fn input_count(platform: Option<&str>) -> Option<usize> {
    platform.filter(|p| !p.is_empty()).map(|p| if p == "RP2040" { 2 } else { 8 })
}

// ── JSON ────────────────────────────────────────────────────────────

impl BackupDocument {
    pub fn to_value(&self) -> Value {
        let m = &self.meta;
        let d = &self.device;
        let pairs = |list: &Vec<(i64, i64)>| {
            Value::Array(list.iter().map(|(s, v)| json!({ "source": s, "settings": v })).collect())
        };
        present(vec![
            ("schema", Some(self.schema.into())),
            ("meta", Some(present(vec![
                ("savedUtc", Some(m.saved_utc.clone().into())),
                ("appVersion", some(m.app_version.clone())),
                ("platform", some(m.platform.clone())),
                ("firmwareVersion", some(m.firmware_version.clone())),
                ("wireFormatVersion", Some(m.wire_format_version.into())),
                ("serial", some(m.serial.clone())),
                ("deviceName", some(m.device_name.clone())),
            ]))),
            ("device", Some(present(vec![
                ("name", some(d.name.clone())),
                ("inputSourceNames", d.input_source_names.as_ref().map(|l| {
                    Value::Array(l.iter().map(|(s, n)| json!({ "source": s, "name": n })).collect())
                })),
                ("startupMode", some(d.startup_mode)),
                ("defaultSlot", some(d.default_slot)),
                ("activeSlot", some(d.active_slot)),
                ("masterVolumeDb", some(d.master_volume_db)),
                ("startupVolume", d.startup_volume.map(|v| json!({ "fixed": v.fixed, "db": v.db }))),
                ("savePolicy", d.save_policy.map(|(silence, s)| json!({ "atSilence": silence, "seconds": s }))),
                ("lgSoundSyncEnabled", some(d.lg_sound_sync)),
                ("savedMasterVolumeDb", some(d.saved_master_volume_db)),
                ("outputLatencyId", some(d.output_latency_id)),
                ("dacHwMute", d.dac_mute.clone()),
                ("outputConfig", d.output_config.as_ref().map(|c| present(vec![
                    ("io", Some(c.io.clone())),
                    ("limiters", some(c.limiters.clone())),
                    ("decode", c.decode.clone()),
                ]))),
            ]))),
            ("presets", Some(Value::Array(self.presets.iter()
                .map(|p| json!({ "slot": p.slot, "name": p.name, "document": p.document })).collect()))),
            ("controlSurfaces", self.control_surfaces.as_ref().map(|c| present(vec![
                ("capsVersion", Some(c.caps_version.into())),
                ("bindings", Some(json!(c.bindings))),
                ("names", Some(json!(c.names))),
                ("irCommands", Some(json!(c.ir_commands))),
                ("groups", some(c.groups.clone())),
                ("macros", Some(json!(c.macros))),
                ("automations", Some(json!(c.automations))),
                ("automationsArmed", some(c.automations_armed)),
                ("displayConfig", some(c.display_config.clone())),
                ("displayPages", Some(json!(c.display_pages))),
            ]))),
            ("controlInterfaces", self.control_interfaces.as_ref().map(|c| present(vec![
                ("uart", some(c.uart.clone())),
                ("i2c", some(c.i2c.clone())),
            ]))),
            ("wireless", self.wireless.as_ref().map(|w| present(vec![
                ("bluetoothConfig", some(w.bluetooth_config)),
                ("sources", w.sources.as_ref().map(pairs)),
                ("vbanStreamName", some(w.vban_stream_name.clone())),
            ]))),
        ])
    }

    pub fn from_value(v: &Value) -> Self {
        let null = Value::Null;
        let m = object(v, "meta").unwrap_or(&null);
        let mut doc = BackupDocument {
            schema: int(v, "schema").unwrap_or(0),
            meta: BackupMeta {
                saved_utc: text(m, "savedUtc").unwrap_or_default(),
                app_version: text(m, "appVersion"),
                platform: text(m, "platform"),
                firmware_version: text(m, "firmwareVersion"),
                wire_format_version: int(m, "wireFormatVersion").unwrap_or(0),
                serial: text(m, "serial"),
                device_name: text(m, "deviceName"),
            },
            device: device_from(object(v, "device").unwrap_or(&null)),
            ..Default::default()
        };
        for p in list(v, "presets").into_iter().flatten() {
            // Without a slot or a document it is no preset
            match (int(p, "slot"), object(p, "document")) {
                (Some(slot), Some(d)) => doc.presets.push(BackupPreset {
                    slot,
                    name: text(p, "name").unwrap_or_default(),
                    document: d.clone(),
                }),
                (Some(slot), None) => doc.kept_slots.push(slot),
                _ => {}
            }
        }
        doc.control_surfaces = object(v, "controlSurfaces").map(|c| ControlSurfacesBlock {
            caps_version: int(c, "capsVersion").unwrap_or(0),
            bindings: strings(c, "bindings"),
            names: strings(c, "names"),
            ir_commands: strings(c, "irCommands"),
            groups: list(c, "groups").map(|_| strings(c, "groups")),
            macros: strings(c, "macros"),
            automations: strings(c, "automations"),
            automations_armed: flag(c, "automationsArmed"),
            display_config: text(c, "displayConfig"),
            display_pages: strings(c, "displayPages"),
        });
        doc.control_interfaces = object(v, "controlInterfaces")
            .map(|c| ControlInterfacesBlock { uart: text(c, "uart"), i2c: text(c, "i2c") });
        doc.wireless = object(v, "wireless").map(|w| WirelessBlock {
            bluetooth_config: int(w, "bluetoothConfig"),
            sources: list(w, "sources")
                .map(|l| l.iter().filter_map(|s| Some((int(s, "source")?, int(s, "settings")?))).collect::<Vec<_>>())
                .filter(|l| !l.is_empty()),
            vban_stream_name: text(w, "vbanStreamName"),
        });
        doc
    }
}

fn device_from(d: &Value) -> DeviceBlock {
    DeviceBlock {
        name: text(d, "name"),
        input_source_names: list(d, "inputSourceNames")
            .map(|l| l.iter().filter_map(|n| Some((int(n, "source")?, text(n, "name")?))).collect()),
        startup_mode: int(d, "startupMode"),
        default_slot: int(d, "defaultSlot"),
        active_slot: int(d, "activeSlot"),
        master_volume_db: float(d, "masterVolumeDb"),
        startup_volume: object(d, "startupVolume")
            .and_then(|v| Some(StartupVolume { fixed: flag(v, "fixed")?, db: float(v, "db")? })),
        save_policy: object(d, "savePolicy").and_then(|p| Some((flag(p, "atSilence")?, int(p, "seconds")?))),
        lg_sound_sync: flag(d, "lgSoundSyncEnabled"),
        saved_master_volume_db: float(d, "savedMasterVolumeDb"),
        output_latency_id: int(d, "outputLatencyId"),
        dac_mute: object(d, "dacHwMute").cloned(),
        output_config: object(d, "outputConfig").map(|c| OutputConfig {
            io: object(c, "io").cloned().unwrap_or_else(|| json!({})),
            limiters: list(c, "limiters").cloned(),
            decode: object(c, "decode").cloned(),
        }),
    }
}

/// Read a file; Err is the message to show.
pub fn deserialize(text: &str) -> Result<BackupDocument, String> {
    let bad = |detail: &str| format!("Not a valid DSPi backup file: {detail}");
    // A UTF-8 byte-order mark is skipped, as Windows does
    let v: Value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).map_err(|_| bad("it is damaged, or another kind of file."))?;
    if v.get("schema").is_none() && int(&v, "schemaVersion").is_some_and(|n| n > 0) {
        return super::old::read(&v);
    }
    let doc = BackupDocument::from_value(&v);
    if doc.schema <= 0 {
        return Err(bad("no backup data found."));
    }
    Ok(doc)
}

/// The file's text, laid out as the macOS Console's encoder writes it (sorted
/// keys, two spaces, `"key" : value`), so a file re-saved by either compares.
pub fn serialize(doc: &BackupDocument) -> String {
    let mut out = String::new();
    write_value(&doc.to_value(), 0, &mut out);
    out
}

fn write_value(v: &Value, depth: usize, out: &mut String) {
    let line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat("  ").take(depth));
    };
    match v {
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(out, depth + 1);
                write_value(x, depth + 1, out);
            }
            if a.is_empty() {
                out.push('\n');
            }
            line(out, depth);
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            // serde_json's map is sorted by key
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(out, depth + 1);
                write_text(k, out);
                out.push_str(" : ");
                write_value(x, depth + 1, out);
            }
            if o.is_empty() {
                out.push('\n');
            }
            line(out, depth);
            out.push('}');
        }
        Value::String(s) => write_text(s, out),
        Value::Number(n) => out.push_str(&number(n)),
        _ => out.push_str(&v.to_string()),
    }
}

fn write_text(s: &str, out: &mut String) {
    out.push_str(&Value::from(s).to_string().replace('/', "\\/"));
}

/// The shortest digits that read back the same; a whole number without ".0".
/// The device's floats are 32-bit, so one that fits is written as such.
fn number(n: &serde_json::Number) -> String {
    let Some(f) = n.as_f64().filter(|_| n.is_f64()) else { return n.to_string() };
    if f as f32 as f64 == f { format!("{}", f as f32) } else { format!("{f}") }
}
