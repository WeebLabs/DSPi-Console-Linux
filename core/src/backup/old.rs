//! Backup files of the older format (`schemaVersion` 1), which earlier Linux
//! builds and the Windows Console write, turned into the current document.
//!
//! They keep each preset as the same preset document, but the device's own
//! settings by meaning rather than as wire bytes: a control's values are in
//! their unit, and its channel is one number or a group of the file. Those are
//! written back into the record layout the saving firmware used, which
//! `cs_plan` then reads as it reads an older macOS file. The Wi-Fi switches,
//! network name and country are not restored, as on macOS.

use serde_json::{json, Value};

use super::cs_plan::CHANNEL_MASK_CAPS;
use super::document::*;
use crate::cs::ty;
use crate::protocol::PRESET_RECALL_MASTER_VOLUME;
use crate::protocol::PRESET_RECALL_WIRING;
use crate::types::{WIRELESS_AUTO_SWITCH, WIRELESS_CONNECTABLE, WIRELESS_DISCOVERABLE, WIRELESS_ENABLED,
                   WIRELESS_SOURCE_AIRPLAY, WIRELESS_SOURCE_BLUETOOTH};

const VERSION: i64 = 1;
/// The most records of a kind a file is read for.
const MAX_RECORDS: i64 = 64;
/// In `flags`: `target` is a slot of the file's groups.
const GROUP_FLAG: u8 = 0x20;

pub fn read(v: &Value) -> Result<BackupDocument, String> {
    let version = int(v, "schemaVersion").unwrap_or(0);
    if version > VERSION {
        return Err(format!(
            "This backup was written by a newer version of DSPi Console (format {version}, this build reads {VERSION})."
        ));
    }
    const PARTS: [&str; 7] = ["directory", "presets", "live", "deviceSettings", "controlSurfaces", "controlInterfaces", "wireless"];
    if !PARTS.iter().any(|k| v.get(*k).is_some_and(|p| !p.is_null())) {
        return Err("Not a valid DSPi backup file: no backup data found.".into());
    }
    let null = Value::Null;
    let (m, d, s) = (part(v, "meta", &null), part(v, "directory", &null), part(v, "deviceSettings", &null));
    let mut doc = BackupDocument {
        schema: SCHEMA,
        meta: BackupMeta {
            saved_utc: text(m, "savedUtc").filter(|t| !t.starts_with("0001-01-01")).unwrap_or_default(),
            app_version: text(m, "appVersion"),
            platform: text(m, "platform"),
            firmware_version: text(m, "firmwareVersion").map(|f| f.replace(" beta ", "-beta")),
            wire_format_version: int(m, "wireFormatVersion").unwrap_or(0),
            serial: text(m, "serial"),
            device_name: text(m, "deviceName").filter(|n| !n.is_empty()),
        },
        device: DeviceBlock {
            name: text(s, "deviceName"),
            input_source_names: list(s, "inputSourceNames")
                .map(|l| l.iter().filter_map(|n| Some((int(n, "source")?, text(n, "name").unwrap_or_default()))).collect()),
            startup_mode: int(d, "startupMode"),
            default_slot: int(d, "defaultSlot"),
            active_slot: int(d, "activeSlot"),
            output_latency_id: int(s, "outputLatencyId"),
            ..Default::default()
        },
        kept_slots: list(d, "occupiedSlots").into_iter().flatten().filter_map(whole).collect(),
        unsaved: object(v, "live").filter(|l| has_channels(l)).cloned(),
        ..Default::default()
    };
    for p in list(v, "presets").into_iter().flatten() {
        let slot = int(p, "slot").unwrap_or(0);
        match object(p, "document").filter(|d| has_channels(d)) {
            Some(document) => doc.presets.push(BackupPreset {
                slot,
                name: text(p, "name").unwrap_or_default(),
                document: document.clone(),
            }),
            None => doc.kept_slots.push(slot),
        }
    }
    device_values(&mut doc, d);
    doc.control_surfaces = object(v, "controlSurfaces").map(controls);
    doc.control_interfaces = object(v, "controlInterfaces").map(|c| ControlInterfacesBlock {
        uart: object(c, "uart").and_then(uart),
        i2c: object(c, "i2c").and_then(i2c),
    });
    doc.wireless = object(v, "wireless").and_then(wireless);
    Ok(doc)
}

fn part<'a>(v: &'a Value, key: &str, none: &'a Value) -> &'a Value {
    object(v, key).unwrap_or(none)
}

fn has_channels(doc: &Value) -> bool {
    list(doc, "channels").is_some_and(|c| !c.is_empty())
}

/// What the presets of this format held for the device.
fn device_values(doc: &mut BackupDocument, directory: &Value) {
    let own_volumes = int(directory, "masterVolumeMode") == Some(1);
    if !own_volumes {
        doc.device.saved_master_volume_db = float(directory, "savedMasterVolumeDb");
    }
    let says_recall = |d: &Value| d.get("global").and_then(|g| int(g, "recall"));
    // Builds for 1.1.7 beta 4 say which presets have wiring of their own; the
    // others show the device's
    let device_doc = doc.unsaved.iter().chain(doc.presets.iter().map(|p| &p.document))
        .find(|d| says_recall(d).is_some_and(|r| r as u8 & PRESET_RECALL_WIRING == 0));
    if let Some(d) = device_doc {
        let mut limiters: Vec<(i64, Value)> = list(d, "channels").into_iter().flatten()
            .filter_map(|c| Some((int(c, "outputIndex")?, object(c, "limiter")?.clone()))).collect();
        limiters.sort_by_key(|l| l.0);
        let config = OutputConfig {
            io: shared_wiring(d),
            limiters: (!limiters.is_empty()).then(|| limiters.into_iter().map(|l| l.1).collect()),
            decode: object(d, "decode").cloned(),
        };
        doc.device.lg_sound_sync = d.get("global").and_then(|g| flag(g, "lgSoundSyncEnabled"));
        doc.device.output_config = Some(config);
    }
    let startup = doc.wiring_source().cloned();
    doc.device.dac_mute = startup.as_ref().and_then(|d| object(object(d, "io")?, "dacHwMute")).cloned();
    // A volume of its own stays the preset's
    if own_volumes {
        let volume = |d: &Value| d.get("global").and_then(|g| float(g, "masterVolumeDb")).unwrap_or(0.0);
        let device = startup.as_ref().map(volume);
        let recalls: Vec<u8> = doc.presets.iter().map(|p| doc.recall(p)).collect();
        for (p, recall) in doc.presets.iter_mut().zip(recalls) {
            if Some(volume(&p.document)) != device && says_recall(&p.document).is_none() {
                if let Some(g) = p.document.get_mut("global").and_then(Value::as_object_mut) {
                    g.insert("recall".into(), json!(recall | PRESET_RECALL_MASTER_VOLUME));
                }
            }
        }
    }
}

// ── Control surfaces ────────────────────────────────────────────────

/// Whole numbers in range, so a hand-edited value never wraps into another.
fn byte(v: &Value, key: &str) -> Option<u8> {
    match int(v, key) {
        None => Some(0),
        Some(n) => u8::try_from(n).ok(),
    }
}

/// A value in `unit` as the firmware stores it: 8.8 for dB, Q, percent and
/// ms, else whole.
fn raw(v: f64, unit: i64) -> Option<i16> {
    let r = (if matches!(unit, 1 | 3 | 4 | 5) { v * 256.0 } else { v }).round_ties_even();
    (r >= i16::MIN as f64 && r <= i16::MAX as f64).then_some(r as i16)
}

fn number(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// Seconds in the record's own delay unit.
fn ticks(v: &Value, key: &str, per_second: f64) -> u16 {
    (number(v, key) * per_second).round_ties_even().clamp(0.0, u16::MAX as f64) as u16
}

/// What a control, a remote button and a macro step share.
struct Action {
    noun: u8,
    action: u8,
    flags: u8,
    target: u8,
    targets: u16,
    index: u8,
    unit: i64,
    value: i16,
    step: i16,
}

fn action(v: &Value) -> Option<Action> {
    let unit = int(v, "unit").unwrap_or(0);
    let step = (number(v, "step") * if unit == 0 { 1.0 } else { 256.0 }).round_ties_even();
    let flags = byte(v, "flags")?;
    let target = byte(v, "target")?;
    Some(Action {
        noun: byte(v, "noun")?,
        action: byte(v, "action")?,
        flags,
        target,
        targets: targets(v, target, flags & GROUP_FLAG != 0),
        index: byte(v, "index")?,
        unit,
        value: raw(number(v, "value"), unit)?,
        step: (step >= i16::MIN as f64 && step <= i16::MAX as f64).then_some(step as i16)?,
    })
}

/// The channels as a mask, for records of firmware that has no groups.
fn targets(v: &Value, target: u8, grouped: bool) -> u16 {
    match list(v, "targets") {
        Some(l) => l.iter().filter_map(whole).filter(|c| (0..16).contains(c)).fold(0, |m, c| m | 1 << c),
        None if grouped || target >= 16 => 0,
        None => 1 << target,
    }
}

/// `list` as an array of records by slot, each `len` zero bytes when empty.
/// A record that does not fit the wire is left empty.
fn by_slot(v: &Value, key: &str, len: usize, encode: impl Fn(&Value) -> Option<Vec<u8>>) -> Vec<String> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    for x in list(v, key).into_iter().flatten() {
        let Some(slot) = int(x, "slot").filter(|s| (0..MAX_RECORDS).contains(s)) else { continue };
        if out.len() <= slot as usize {
            out.resize(slot as usize + 1, vec![0; len]);
        }
        if let Some(b) = encode(x) {
            out[slot as usize] = b;
        }
    }
    out.iter().map(|b| hex(b)).collect()
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_name(b: &mut [u8], name: &str) {
    let name = super::cs_plan::fit_text(name, b.len() - 1);
    b[..name.len()].copy_from_slice(name.as_bytes());
}

fn controls(v: &Value) -> ControlSurfacesBlock {
    let caps = int(v, "capsVersion").unwrap_or(0);
    let old = caps < CHANNEL_MASK_CAPS;
    let mut names = Vec::new();
    for s in list(v, "slots").into_iter().flatten() {
        if let Some(slot) = int(s, "slot").filter(|s| (0..MAX_RECORDS).contains(s)) {
            if names.len() <= slot as usize {
                names.resize(slot as usize + 1, String::new());
            }
            names[slot as usize] = text(s, "name").unwrap_or_default();
        }
    }
    let step = |v: &Value| {
        let a = action(v)?;
        let mut b = vec![0u8; 12];
        b[..3].copy_from_slice(&[a.noun, a.action, a.flags]);
        if old {
            b[3..5].copy_from_slice(&[a.target, a.index]);
        } else {
            b[3] = a.index;
            put16(&mut b, 4, a.targets);
        }
        put16(&mut b, 6, a.value as u16);
        put16(&mut b, 8, a.step as u16);
        put16(&mut b, 10, ticks(v, "delaySeconds", 100.0));
        Some(b)
    };
    let display = object(v, "display");
    let none = json!({});
    ControlSurfacesBlock {
        caps_version: caps,
        bindings: by_slot(v, "slots", 24, |s| binding(object(s, "control")?, old)),
        names,
        ir_commands: by_slot(v, "irCommands", 16, |c| {
            let a = action(c)?;
            let mut b = vec![0u8; 16];
            b[..3].copy_from_slice(&[a.noun, a.action, a.flags]);
            if old {
                b[3..6].copy_from_slice(&[a.target, a.index, byte(c, "protocol")?]);
                put16(&mut b, 6, a.value as u16);
                put16(&mut b, 8, a.step as u16);
            } else {
                b[3] = a.index;
                put16(&mut b, 4, a.targets);
                put16(&mut b, 6, a.value as u16);
                put16(&mut b, 8, a.step as u16);
                b[10] = byte(c, "protocol")?;
            }
            b[12..16].copy_from_slice(&u32::try_from(int(c, "code").unwrap_or(0)).ok()?.to_le_bytes());
            Some(b)
        }),
        groups: (old && list(v, "groups").is_some()).then(|| by_slot(v, "groups", 40, |g| {
            let mut b = vec![0u8; 40];
            b[0] = byte(g, "kind")?;
            let mask = list(g, "channels").into_iter().flatten().filter_map(whole)
                .filter(|c| (0..32).contains(c)).fold(0u32, |m, c| m | 1 << c);
            b[4..8].copy_from_slice(&mask.to_le_bytes());
            put_name(&mut b[8..40], &text(g, "name").unwrap_or_default());
            Some(b)
        })),
        macros: by_slot(v, "macros", 132, |m| {
            let mut b = vec![0u8; 132];
            put_name(&mut b[..32], &text(m, "name").unwrap_or_default());
            let steps = list(m, "steps").map_or(&[][..], Vec::as_slice);
            b[32] = steps.len().min(8) as u8;
            for (i, s) in steps.iter().take(8).enumerate() {
                b[36 + 12 * i..48 + 12 * i].copy_from_slice(&step(s).unwrap_or_else(|| vec![0; 12]));
            }
            Some(b)
        }),
        automations: vec![],
        automations_armed: None,
        display_config: display.map(|d| hex(&display_config(d))),
        display_pages: by_slot(display.unwrap_or(&none), "pages", if old { 4 } else { 24 }, |p| {
            let (noun, target, index) = (byte(p, "noun")?, byte(p, "target")?, byte(p, "index")?);
            let grouped = flag(p, "grouped") == Some(true);
            let bit = |key: &str, bit: u8| if flag(p, key) == Some(true) { bit } else { 0 };
            let flags = 0x01 | bit("large", 0x04) | bit("bar", 0x08);
            if old {
                return Some(vec![noun, target, index, flags | if grouped { 0x02 } else { 0 }]);
            }
            let mut b = vec![0u8; 24];
            b[..2].copy_from_slice(&[noun, index]);
            put16(&mut b, 2, targets(p, target, grouped));
            b[4] = flags;
            put_name(&mut b[5..24], &text(p, "label").unwrap_or_default());
            Some(b)
        }),
    }
}

fn binding(c: &Value, old: bool) -> Option<Vec<u8>> {
    let a = action(c)?;
    let kind = byte(c, "type")?;
    let pin2 = match int(c, "pin2") {
        Some(p) => u8::try_from(p).ok()?,
        None => 0xFF,
    };
    let (lo, hi) = (raw(number(c, "rangeMin"), a.unit)?, raw(number(c, "rangeMax"), a.unit)?);
    let delays = [ticks(c, "onDelaySeconds", 10.0), ticks(c, "offDelaySeconds", 10.0)];
    let (event, bright, extras) = (byte(c, "event")?, byte(c, "brightness")?, byte(c, "extras")?);
    let mut b = vec![0u8; 24];
    b[..6].copy_from_slice(&[kind, a.noun, a.action, a.flags, byte(c, "pin")?, pin2]);
    let values = [a.value as u16, a.step as u16, lo as u16, hi as u16, delays[0], delays[1]];
    if old {
        b[6..10].copy_from_slice(&[event, a.target, a.index, bright]);
        b[22] = extras;
    } else {
        let container = [ty::IR, ty::DISPLAY, ty::AUX_OUT, ty::AUX_PWM].contains(&kind);
        put16(&mut b, 6, if container { 0 } else { a.targets });
        b[8..12].copy_from_slice(&[event, a.index, bright, extras]);
    }
    for (i, v) in values.into_iter().enumerate() {
        put16(&mut b, if old { 10 } else { 12 } + 2 * i, v);
    }
    Some(b)
}

fn display_config(d: &Value) -> [u8; 12] {
    let small = |key: &str, max: i64, default: i64| int(d, key).unwrap_or(default).clamp(0, max) as u8;
    crate::cs::DisplayConfig {
        mode: small("mode", 2, 0),
        home_page: small("homePage", 255, 0),
        dwell: ticks(d, "dwellSeconds", 10.0),
        overlay_hold: ticks(d, "overlaySeconds", 10.0),
        brightness: small("brightness", 255, 0),
        flags: (flag(d, "overlayAny") == Some(true)) as u8 | ((flag(d, "editGated") == Some(true)) as u8) << 1
            | small("labelAlign", 2, 0) << 2 | small("valueAlign", 2, 0) << 4,
        edit_timeout: ticks(d, "editTimeoutSeconds", 10.0),
        scroll_step: Some(int(d, "scrollStepMs").unwrap_or(0) / 10).filter(|s| (10..=250).contains(s)).unwrap_or(0) as u8,
    }
    .encode()
}

// ── Interfaces and wireless ─────────────────────────────────────────

fn uart(u: &Value) -> Option<String> {
    let mut b = [0u8; 8];
    b[..4].copy_from_slice(&[flag(u, "enabled")? as u8, byte(u, "txPin")?, byte(u, "rxPin")?, flag(u, "notifications")? as u8]);
    b[4..].copy_from_slice(&u32::try_from(int(u, "baud")?).ok()?.to_le_bytes());
    Some(hex(&b))
}

fn i2c(c: &Value) -> Option<String> {
    Some(hex(&[flag(c, "enabled")? as u8, byte(c, "sdaPin")?, byte(c, "sclPin")?, byte(c, "address")?, 0, 0, 0, 0]))
}

fn wireless(w: &Value) -> Option<WirelessBlock> {
    let mut sources = Vec::new();
    let bluetooth = object(w, "bluetooth").map(|b| {
        [("sink", WIRELESS_ENABLED), ("discoverable", WIRELESS_DISCOVERABLE), ("connectable", WIRELESS_CONNECTABLE),
         ("autoSwitch", WIRELESS_AUTO_SWITCH)]
            .iter().filter(|(k, _)| flag(b, k) == Some(true)).fold(0i64, |m, (_, bit)| m | *bit as i64)
    });
    if let Some(bits) = bluetooth {
        sources.push((WIRELESS_SOURCE_BLUETOOTH as i64, bits));
    }
    if let Some(on) = flag(w, "airPlayEnabled") {
        sources.push((WIRELESS_SOURCE_AIRPLAY as i64, if on { WIRELESS_ENABLED as i64 } else { 0 }));
    }
    (!sources.is_empty()).then(|| WirelessBlock { bluetooth_config: bluetooth, sources: Some(sources), vban_stream_name: None })
}
