//! Device configuration files (`.dspipreset`): the JSON document the macOS
//! and Windows Consoles share (schema 1). It covers what a preset slot
//! covers: EQ and crossovers, delays, gains, routing, the DSP features and,
//! in its own block, the board's wiring. Values are stored raw, as the
//! firmware holds them, and every field is read leniently (a missing or
//! mistyped field takes its default), so files from either Console and from
//! older builds load.
//!
//! Channels carry the Windows Console's channel id and, additively, the
//! input / output index; the index wins when present. Firmware 1.1.7 has no
//! PDM sub output: a 1.1.6 document's PDM channel (output 9, id 10 on
//! RP2350) and its crosspoints name an output this device doesn't have and
//! are reported as missing, as the macOS Console does.
//!
//! Import follows the macOS Console (`PresetDocumentTransfer`): the audio
//! processing goes in one bulk SET, channel links included (a loaded link
//! moves no values), which carries nothing of the device's own settings; the
//! listening volume and the hardware I/O are applied only when the user asks,
//! the I/O through `pinio::PinIoApply` and single SETs. The master volume is
//! never applied. What could not be applied is reported, in the macOS wording.

use serde_json::{json, Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::links::{self, LinkTable};
use crate::pinio::{input_source_title, PinIoConfig, ADAT_INPUT_PIN_UNSET};
use crate::protocol::*;
use crate::state::DspState;
use crate::types::*;
use crate::transport::Result;
use crate::upmix::{migrated_routes, profiles, set_profiles, MigrationCrosspoint, UpmixProfile};
use crate::DspiCore;

pub const SCHEMA_VERSION: i64 = 1;

/// Windows Console channel ids: inputs 0-1 and 11-16, outputs from 2.
const EXTRA_INPUT_BASE: i64 = 11;
const OUTPUT_BASE: i64 = 2;
/// Spatializer defaults (firmware `spatial.h`), for a block missing a field.
const SPATIAL_DEFAULTS: [f32; SPATIAL_PARAM_COUNT] = [125.0, 150.0, 700.0, 10.0, 3.0, 100.0, 0.0];
const SPATIAL_KEYS: [&str; SPATIAL_PARAM_COUNT] =
    ["widthPct", "bassWidthPct", "shelfHz", "spanDeg", "attenDb", "midPct", "trimDb"];
/// The ranges the firmware clamps the spatializer to (macOS `SPATIAL_*_RANGE`).
const SPATIAL_RANGES: [(f32, f32); SPATIAL_PARAM_COUNT] =
    [(0.0, 200.0), (0.0, 200.0), (100.0, 1500.0), (5.0, 30.0), (2.5, 20.0), (0.0, 100.0), (-12.0, 0.0)];

/// Document defaults for an `io` block missing a field (macOS `IoBlock`).
const OUTPUT_PIN_DEFAULTS: [u8; 4] = [6, 7, 8, 9];
const SPDIF_RX_PIN_DEFAULTS: [u8; 4] = [5, 20, 21, 22];
const I2S_RX_PIN_DEFAULTS: [u8; 4] = [1, 2, 3, 4];
const ADAT_PIN_DEFAULT: u8 = 12;
const DAC_HW_MUTE_PIN_NONE: u8 = 0xFF;

/// The S/PDIF block count for a 1.1.6 document's optional-input mask (bit 0
/// = input 2): the highest input it enables, so a sparse mask (only input 3)
/// is count 3 and no input is renumbered (macOS `resolvedSpdifCount`).
fn spdif_count_from_mask(mask: u8) -> u8 {
    let mask = mask & 0x07;
    if mask == 0 { 1 } else { 1 + (8 - mask.leading_zeros() as u8) }
}

fn platform_name(id: u8) -> &'static str {
    if id == 1 { "RP2350" } else { "RP2040" }
}

fn id_for_input(i: usize) -> i64 {
    if i < 2 { i as i64 } else { EXTRA_INPUT_BASE + (i as i64 - 2) }
}

fn id_for_output(o: usize) -> i64 {
    OUTPUT_BASE + o as i64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChannelRef {
    Input(usize),
    Output(usize),
}

fn ref_for_id(id: i64, outputs: usize) -> Option<ChannelRef> {
    if (0..2).contains(&id) {
        return Some(ChannelRef::Input(id as usize));
    }
    if (EXTRA_INPUT_BASE..EXTRA_INPUT_BASE + (MAX_INPUTS as i64 - 2)).contains(&id) {
        return Some(ChannelRef::Input(2 + (id - EXTRA_INPUT_BASE) as usize));
    }
    let o = id - OUTPUT_BASE;
    (o >= 0 && (o as usize) < outputs).then_some(ChannelRef::Output(o as usize))
}

// ── Lenient reading ──

fn num(v: &Value, key: &str, def: f64) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(def)
}
fn f(v: &Value, key: &str, def: f32) -> f32 {
    num(v, key, def as f64) as f32
}
fn int(v: &Value, key: &str, def: i64) -> i64 {
    v.get(key).and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64))).unwrap_or(def)
}
fn flag(v: &Value, key: &str, def: bool) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(def)
}
fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}
/// A byte array: `[6, 7, 8]`, or the base64 string earlier Windows builds
/// wrote (`ByteArrayAsNumbersConverter`). Every caller reads a byte array.
fn ints(v: &Value, key: &str) -> Option<Vec<i64>> {
    match v.get(key)? {
        Value::Array(a) => Some(a.iter().map(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)).unwrap_or(0)).collect()),
        Value::String(s) => {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.decode(s.trim()).ok().map(|b| b.into_iter().map(i64::from).collect())
        }
        _ => None,
    }
}
fn floats(v: &Value, key: &str) -> Option<Vec<f32>> {
    v.get(key).and_then(Value::as_array).map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect())
}
/// A block that is an object (missing / null / wrong type = None).
fn block<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|b| b.is_object())
}

fn name_of(raw: &[u8]) -> String {
    let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

fn set_name(dst: &mut [u8; CHANNEL_NAME_LEN], name: &str) {
    let mut n = name.len().min(CHANNEL_NAME_LEN - 1);
    while !name.is_char_boundary(n) {
        n -= 1;
    }
    dst.fill(0);
    dst[..n].copy_from_slice(&name.as_bytes()[..n]);
}

/// "1.1.7", "1.1.7-beta4".
pub(crate) fn firmware_text(s: &DspState) -> String {
    format!("{}.{}.{}", s.fw_major, s.fw_minor, s.fw_patch)
        + &if s.fw_beta > 0 && s.fw_beta != FW_BETA_EARLY { format!("-beta{}", s.fw_beta) } else { String::new() }
}

/// ISO-8601 UTC for now, without a date library.
pub(crate) fn utc_now() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

fn band_json(p: &FilterParams) -> Value {
    json!({ "type": p.filter_type, "freqHz": p.freq, "q": p.q, "gain": p.gain, "qp": p.qp, "bypass": p.bypass })
}

fn band_from(v: &Value, xover: bool) -> (FilterParams, bool) {
    let t = int(v, "type", 0);
    let valid = t == 0 || if xover { (FILTER_XOVER_FIRST as i64..=FILTER_XOVER_LAST as i64).contains(&t) } else { (0..=13).contains(&t) };
    let p = FilterParams {
        filter_type: if valid { t as u8 } else { FILTER_FLAT },
        bypass: flag(v, "bypass", false),
        freq: f(v, "freqHz", 1000.0),
        q: f(v, "q", 0.707),
        gain: f(v, "gain", 0.0),
        qp: f(v, "qp", 0.707),
    };
    (p, valid)
}

// ═══════════════════════════════════════════════════════════════════
// Export
// ═══════════════════════════════════════════════════════════════════

fn link_json(l: &ChannelLink, inputs: u8) -> Value {
    let has = |s: u8| l.settings & s != 0;
    json!({
        "name": l.name_str(),
        "inputs": l.members().filter(|&c| c < inputs).collect::<Vec<_>>(),
        "outputs": l.members().filter(|&c| c >= inputs).map(|c| c - inputs).collect::<Vec<_>>(),
        "eq": has(LINK_S_EQ), "eqBands": (0..16).filter(|b| l.eq_bands & (1 << b) != 0).collect::<Vec<u8>>(),
        "crossover": has(LINK_S_XOVER), "gain": has(LINK_S_GAIN), "mute": has(LINK_S_MUTE), "delay": has(LINK_S_DELAY),
        "keepGainDifferences": l.keep & LINK_S_GAIN != 0, "keepDelayDifferences": l.keep & LINK_S_DELAY != 0,
    })
}

/// The link on a device with these channels; inactive when fewer than two remain.
fn link_from(b: &Value, inputs: u8, outputs: u8) -> ChannelLink {
    let mask = |key: &str, count: u8, base: u8| {
        ints(b, key).unwrap_or_default().into_iter().filter(|&c| (0..count as i64).contains(&c))
            .fold(0u16, |m, c| m | 1 << (c as u8 + base))
    };
    let (ins, outs) = (mask("inputs", inputs, 0), mask("outputs", outputs, inputs));
    let mut l = ChannelLink { channels: if ins != 0 { ins } else { outs }, ..Default::default() };
    l.set_name(&text(b, "name").unwrap_or_default());
    for (key, bit) in [("eq", LINK_S_EQ), ("crossover", LINK_S_XOVER), ("gain", LINK_S_GAIN), ("mute", LINK_S_MUTE), ("delay", LINK_S_DELAY)] {
        if flag(b, key, false) { l.settings |= bit; }
    }
    if l.settings & LINK_S_EQ != 0 {
        l.eq_bands = mask("eqBands", 16, 0) & links::LINK_ALL_BANDS;
    }
    for (key, bit) in [("keepGainDifferences", LINK_S_GAIN), ("keepDelayDifferences", LINK_S_DELAY)] {
        if flag(b, key, false) { l.keep |= bit; }
    }
    if ins != 0 { l.settings &= LINK_S_INPUTS; }
    l.tidy();
    l
}

/// The document's links on a device with these channels. A file from before
/// linking keeps the device's output links and names input pairs only.
fn link_table(v: &Value, inputs: u8, outputs: u8, current: &LinkTable) -> LinkTable {
    let mut table = LinkTable::default();
    let g = v.get("global").unwrap_or(&Value::Null);
    let free = |t: &LinkTable| t.iter().position(|l| !l.is_active());
    if let Some(blocks) = g.get("links").and_then(Value::as_array) {
        for b in blocks {
            let l = link_from(b, inputs, outputs);
            let Some(i) = free(&table) else { break };
            if links::check(&table, i, &l, inputs, inputs + outputs) == links::LinkCheck::Ok {
                table[i] = l;
            }
        }
        return table;
    }
    for (i, l) in current.iter().enumerate() {
        if l.channels & ((1u32 << inputs) - 1) as u16 == 0 {
            table[i] = *l;
        }
    }
    let pairs = g.get("inputPairLinked").and_then(Value::as_array).cloned().unwrap_or_default();
    for (p, on) in pairs.iter().enumerate().take(inputs as usize / 2) {
        if on.as_bool() == Some(true) {
            let Some(i) = free(&table) else { break };
            table[i] = links::starting(&table, 0b11 << (2 * p), true);
        }
    }
    table
}

/// The device's configuration as a document.
pub fn export(s: &DspState, name: &str, app_version: &str) -> String {
    let pairs = links::input_pair_mask(&s.links, s.num_input_channels);
    let rp2350 = s.platform_id == 1;
    let n_in = s.num_input_channels as usize;
    let n_out = s.num_output_channels as usize;
    let fw = firmware_text(s);

    let mut channels = Vec::new();
    for i in 0..n_in {
        channels.push(json!({
            "channelId": id_for_input(i), "name": name_of(&s.channel_names[i]), "isOutput": false,
            "eqChannel": i, "inputIndex": i,
            "delayMs": s.channel_delays[i], "gainDb": 0.0, "muted": false, "enabled": true,
            "eq": s.filters[i].iter().map(band_json).collect::<Vec<_>>(), "crossover": [],
        }));
    }
    for o in 0..n_out {
        let w = n_in + o;
        channels.push(json!({
            "channelId": id_for_output(o), "name": name_of(&s.channel_names[w]), "isOutput": true,
            "eqChannel": w, "outputIndex": o,
            "delayMs": s.channel_delays[w], "gainDb": s.output_gain_db[o], "muted": s.output_muted[o],
            "enabled": s.output_enabled[o], "outputDelayMs": s.output_delay_ms[o],
            "limiter": { "enabled": s.limiter_enabled[o], "thresholdDb": s.limiter_threshold_db[o],
                         "releaseMs": s.limiter_release_ms[o], "linkGroup": s.limiter_link_group[o] },
            "eq": s.filters[w].iter().map(band_json).collect::<Vec<_>>(),
            "crossover": s.xover[w].iter().map(band_json).collect::<Vec<_>>(),
        }));
    }
    let mut matrix = Vec::new();
    for i in 0..MAX_INPUTS {
        for o in 0..n_out {
            matrix.push(json!({ "input": i, "output": o, "enabled": s.matrix_routing[i][o],
                                "invert": s.matrix_invert[i][o], "gainDb": s.matrix_gain[i][o] }));
        }
    }

    let sh = &s.subharm;
    let t = &s.tube;
    let mut doc = Map::new();
    doc.insert("schemaVersion".into(), json!(SCHEMA_VERSION));
    doc.insert("meta".into(), json!({
        "name": name, "savedUtc": utc_now(), "appVersion": app_version,
        "platform": platform_name(s.platform_id), "firmwareVersion": fw,
        "wireFormatVersion": s.format_version, "inputChannelCount": n_in, "outputChannelCount": n_out,
    }));
    doc.insert("global".into(), json!({
        "inputPreampsDb": s.input_preamp_db.to_vec(), "bypass": s.bypass,
        "masterVolumeDb": s.master_volume_db, "userVolumeDb": s.user_volume_db,
        "inputSource": s.input_source, "lgSoundSyncEnabled": s.lg_sound_sync_enabled,
        // For apps that predate `links`
        "inputPairLinked": (0..4).map(|p| pairs >> p & 1 == 1).collect::<Vec<_>>(),
        "links": s.links.iter().filter(|l| l.is_active()).map(|l| link_json(l, s.num_input_channels)).collect::<Vec<_>>(),
        "recall": s.preset_recall,
    }));
    doc.insert("loudness".into(), json!({
        "enabled": s.loudness_enabled, "refSpl": s.loudness_ref_spl,
        "intensityPct": s.loudness_intensity, "outputMask": s.loudness_output_mask,
        "trebleEnabled": s.loudness_treble,
    }));
    doc.insert("tone".into(), json!({
        "enabled": s.tone_enabled, "mode": s.tone_mode, "bassDb": s.tone_bass_db, "trebleDb": s.tone_treble_db,
        "tiltDb": s.tone_tilt_db, "outputMask": s.tone_output_mask,
    }));
    doc.insert("crossfeed".into(), json!({
        "enabled": s.crossfeed_enabled, "preset": s.crossfeed_preset, "freqHz": s.crossfeed_freq,
        "feedDb": s.crossfeed_feed, "itd": s.crossfeed_itd, "outputPairMask": s.crossfeed_output_pair_mask,
    }));
    doc.insert("leveller".into(), json!({
        "enabled": s.leveller_enabled, "speed": s.leveller_speed, "lookahead": s.leveller_lookahead,
        "amountPct": s.leveller_amount, "maxGainDb": s.leveller_max_gain_db, "gateDb": s.leveller_gate_db,
        "detectorMask": s.leveller_detector_mask, "applyMask": s.leveller_apply_mask,
    }));
    doc.insert("psybass".into(), json!({
        "enabled": s.psybass_enabled, "cutoffHz": s.psybass_cutoff_hz, "harmonicsDb": s.psybass_harmonics_db,
        "driveDb": s.psybass_drive_db, "characterPct": s.psybass_character_pct,
        "originalDb": s.psybass_original_db, "outputMask": s.psybass_output_mask,
    }));
    // Both profiles: profile 0 in the block, profile 1 in additionalProfiles
    doc.insert("upmix".into(), if rp2350 {
        let p = profiles(s);
        let mut b = p[0].to_json();
        b["additionalProfiles"] = json!([p[1].to_json()]);
        b
    } else {
        Value::Null
    });
    doc.insert("subharm".into(), json!({
        "enabled": sh[0] != 0.0, "outputMask": sh[1] as i64, "lowDb": sh[2], "highDb": sh[3], "topDb": sh[4],
        "boostDb": sh[5], "selectMode": sh[6] as i64, "selectDepthPct": sh[7], "selectHoldMs": sh[8],
        "ceilingDb": sh[9], "linkPairs": sh[10] != 0.0,
    }));
    doc.insert("tube".into(), json!({
        "enabled": t[0] != 0.0, "outputMask": t[1] as i64, "tubeType": t[2] as i64, "driveDb": t[3],
        "biasPct": t[4], "asymDb": t[5], "hardnessPct": t[6], "sagPct": t[7], "rectifier": t[8] as i64,
        "xfmrEnabled": t[9] != 0.0, "xfmrDamping": t[10], "xfmrResHz": t[11], "mixPct": t[12], "trimDb": t[13],
    }));
    doc.insert("spatial".into(), json!({
        "enabled": s.spatial_enabled, "mode": s.spatial_mode, "pairMask": s.spatial_pair_mask,
        "widthPct": s.spatial[0], "bassWidthPct": s.spatial[1], "shelfHz": s.spatial[2], "spanDeg": s.spatial[3],
        "attenDb": s.spatial[4], "midPct": s.spatial[5], "trimDb": s.spatial[6],
    }));
    let (decode_on, drc, dialnorm) = s.decode_config();
    doc.insert("decode".into(), json!({ "enabled": decode_on, "drcMode": drc, "dialnormMode": dialnorm }));
    doc.insert("channels".into(), Value::Array(channels));
    doc.insert("matrix".into(), Value::Array(matrix));
    let rate_hz = [44_100u32, 48_000, 96_000][(s.i2s_input_rate as usize).min(2)];
    let slots = (s.num_pin_outputs as usize).clamp(1, MAX_PHYSICAL_OUTPUTS);
    let mut io = json!({
        "outputPins": s.output_pins[..slots].to_vec(),
        "outputSlotTypes": s.output_types.to_vec(),
        "outputPinsR": s.output_pins_r[..slots].to_vec(),
        "pwmLevels": s.pwm_levels[..slots].to_vec(),
        "i2sBckPin": s.i2s_bck_pin, "mckEnabled": s.mck_enabled, "mckPin": s.mck_pin,
        "mckMultiplier": if s.mck_multiplier == 1 { 256 } else { 128 },
        "i2sClockMode": s.i2s_clock_mode, "i2sClockPinMode": s.i2s_clock_pin_mode, "i2sBckPinSlave": s.i2s_bck_pin_slave,
        "spdifRxPins": s.spdif_rx_pins[..3].to_vec(), "spdifRxPin4": s.spdif_rx_pins[3],
        // The old per-input mask, for readers that predate the block: inputs
        // 2..count while the block is on
        "spdifEnabledExt": if s.input_enable_mask & INPUT_ENABLE_SPDIF != 0 {
            (((1u16 << s.spdif_rx_count.clamp(1, 4)) - 1) >> 1) as u8 & 0x07
        } else {
            0
        },
        "spdifInputEnabled": s.input_enable_mask & INPUT_ENABLE_SPDIF != 0,
        "spdifInputCount": s.spdif_rx_count.clamp(1, 4),
        "i2sRxPins": s.i2s_rx_pins.to_vec(), "i2sInputChannels": s.i2s_input_channels,
        "i2sInputRateHz": rate_hz,
        "i2sInputEnabled": s.input_enable_mask & INPUT_ENABLE_I2S != 0,
        "adatEnabled": s.adat_out_enabled, "adatPin": s.adat_out_pin,
        "adatInputEnabled": s.adat_input_enabled, "adatInputPin": s.adat_input_pin,
        "adatInputClockMode": s.adat_input_clock_mode, "dacHwMute": Value::Null,
    });
    io["outputSlotCount"] = json!(s.output_slot_count);
    // Absent on a board without the switch
    if rp2350 {
        io["outputsEnabled"] = json!(s.outputs_on);
    }
    if s.dac_mute_supported {
        io["dacHwMute"] = json!({ "enabled": s.dac_mute_enabled, "activeLow": s.dac_mute_active_low,
                                  "pin": s.dac_mute_pin, "holdMs": s.dac_mute_hold_ms, "releaseMs": s.dac_mute_release_ms });
    }
    doc.insert("io".into(), io);
    // serde_json's map is sorted, so two exports of one state diff cleanly
    serde_json::to_string_pretty(&Value::Object(doc)).unwrap_or_default()
}

// ═══════════════════════════════════════════════════════════════════
// Import
// ═══════════════════════════════════════════════════════════════════

/// Parse a document; Err is the message to show.
pub fn parse(text: &str) -> std::result::Result<Value, String> {
    // A UTF-8 byte-order mark is skipped, as Windows does.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let v: Value = serde_json::from_str(text).map_err(|e| format!("Not a valid configuration file: {e}."))?;
    let version = int(&v, "schemaVersion", 0);
    let has_channels = v.get("channels").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    if version <= 0 || !has_channels {
        return Err("Not a valid configuration file: no channel data found.".into());
    }
    if version > SCHEMA_VERSION {
        return Err(format!(
            "This configuration was written by a newer version of DSPi Console (format {version}, this build reads {SCHEMA_VERSION})."
        ));
    }
    Ok(v)
}

/// Where a document came from: (name, platform, firmware, saved UTC).
pub fn provenance(v: &Value) -> (String, String, String, String) {
    let m = v.get("meta").cloned().unwrap_or(Value::Null);
    (
        text(&m, "name").unwrap_or_default(),
        text(&m, "platform").unwrap_or_default(),
        text(&m, "firmwareVersion").unwrap_or_default(),
        text(&m, "savedUtc").unwrap_or_default(),
    )
}

pub const IMPORT_VOLUMES: u32 = 1;
pub const IMPORT_HARDWARE: u32 = 2;
/// With `IMPORT_HARDWARE`: only the hardware part (pins, input source,
/// limiters, decode); the audio bulk write is left out and the live audio
/// settings stay as they are (the Windows Console's IO-only apply, used by
/// the device backup).
pub const IMPORT_IO_ONLY: u32 = 4;
/// A device restore (macOS `restoreMode`): what the document lacks takes its
/// factory state instead of staying as it is (`filled_for_restore`), its links
/// are the only ones, and LG Sound Sync, the DAC mute and (with
/// `IMPORT_IO_ONLY`) the input source are the restore's own to set.
pub const IMPORT_RESTORE: u32 = 8;
/// With `IMPORT_HARDWARE`: only what a preset with wiring of its own keeps,
/// so no limiters and no decode settings (macOS `onlyPresetWiring`).
pub const IMPORT_ONLY_PRESET_WIRING: u32 = 16;

/// What an import did, as lines for the user.
#[derive(Default)]
pub struct ImportReport {
    pub lines: Vec<String>,
    pub clean: bool,
    /// Another console held the device lock: nothing was applied.
    pub locked_out: bool,
    /// The document's channels this device lacks, by name.
    pub missing: Vec<String>,
    /// What was left out or refused, one line each (as in `lines`).
    pub skipped: Vec<String>,
}

/// The document with every gap filled by the factory state (macOS
/// `filledForRestore`), so a preset does not take on what the one restored
/// before it left live. Only what the device has is filled, so a gap for a
/// feature it lacks is not reported as skipped.
pub(crate) fn filled_for_restore(v: &Value, inputs: usize, outputs: usize, rp2350: bool) -> Value {
    let mut doc = v.clone();
    if !doc.is_object() {
        doc = json!({});
    }
    let mut blocks = vec![
        ("loudness", json!({ "enabled": false, "refSpl": 83.0, "intensityPct": 100.0, "outputMask": 0xFFFF, "trebleEnabled": true })),
        ("tone", json!({ "enabled": true, "mode": 0, "bassDb": 0.0, "trebleDb": 0.0, "tiltDb": 0.0, "outputMask": 0xFFFF })),
        ("crossfeed", json!({ "enabled": false, "preset": 0, "freqHz": 700.0, "feedDb": 4.5, "itd": true, "outputPairMask": 1 })),
        ("leveller", json!({ "enabled": false, "speed": 0, "lookahead": true, "amountPct": 50.0, "maxGainDb": 15.0,
                             "gateDb": -96.0, "detectorMask": 0xFF, "applyMask": 0xFF })),
        ("psybass", json!({ "enabled": false, "cutoffHz": 80.0, "harmonicsDb": 0.0, "driveDb": 6.0, "characterPct": 50.0,
                            "originalDb": 0.0, "outputMask": 0xFFFF })),
        ("subharm", json!({ "enabled": false, "lowDb": 0.0, "highDb": 0.0, "topDb": -30.0, "boostDb": 0.0, "outputMask": 0xFFFF,
                            "selectMode": 0, "selectDepthPct": 100.0, "selectHoldMs": 150.0, "ceilingDb": 0.0, "linkPairs": true })),
        ("tube", json!({ "enabled": false, "outputMask": 0xFFFF, "tubeType": 1, "driveDb": -12.0, "biasPct": 10.0, "asymDb": 3.0,
                         "hardnessPct": 40.0, "sagPct": 15.0, "rectifier": 1, "xfmrEnabled": true, "xfmrDamping": 2.0,
                         "xfmrResHz": 95.0, "mixPct": 100.0, "trimDb": 0.0 })),
        ("spatial", json!({ "enabled": false, "mode": 0, "pairMask": 1, "widthPct": 125.0, "bassWidthPct": 150.0, "shelfHz": 700.0,
                            "spanDeg": 10.0, "attenDb": 3.0, "midPct": 100.0, "trimDb": 0.0 })),
        ("decode", json!({ "enabled": true, "drcMode": 1, "dialnormMode": 1 })),
    ];
    if rp2350 {
        let mut b = UpmixProfile::default().to_json();
        b["additionalProfiles"] = json!([UpmixProfile::default().to_json()]);
        blocks.push(("upmix", b));
    }
    for (key, b) in blocks {
        if block(&doc, key).is_none() {
            doc[key] = b;
        }
    }

    // One flat band is enough: the import flattens every band past the ones
    // a document carries
    let flat = json!([band_json(&FilterParams::default())]);
    let limiter = json!({ "enabled": false, "thresholdDb": -1.0, "releaseMs": 100.0, "linkGroup": 0 });
    let mut channels = doc.get("channels").and_then(Value::as_array).cloned().unwrap_or_default();
    channels.retain(Value::is_object);
    let mut present = Vec::new();
    for c in &mut channels {
        present.extend(channel_ref(c, outputs));
        let empty = |c: &Value, key: &str| c.get(key).and_then(Value::as_array).is_none_or(Vec::is_empty);
        if empty(c, "eq") {
            c["eq"] = flat.clone();
        }
        if flag(c, "isOutput", false) {
            if empty(c, "crossover") {
                c["crossover"] = flat.clone();
            }
            if block(c, "limiter").is_none() {
                c["limiter"] = limiter.clone();
            }
        }
    }
    for i in (0..inputs).filter(|i| !present.contains(&ChannelRef::Input(*i))) {
        channels.push(json!({ "channelId": id_for_input(i), "inputIndex": i, "isOutput": false, "eq": flat }));
    }
    for o in (0..outputs).filter(|o| !present.contains(&ChannelRef::Output(*o))) {
        channels.push(json!({ "channelId": id_for_output(o), "outputIndex": o, "isOutput": true, "enabled": true, "delayMs": 0.0,
                              "outputDelayMs": 0.0, "eq": flat, "crossover": flat, "limiter": limiter }));
    }
    doc["channels"] = Value::Array(channels);

    let mut matrix = doc.get("matrix").and_then(Value::as_array).cloned().unwrap_or_default();
    let routed: Vec<(i64, i64)> = matrix.iter().map(|x| (int(x, "input", 0), int(x, "output", 0))).collect();
    for i in 0..MAX_INPUTS as i64 {
        for o in (0..outputs as i64).filter(|o| !routed.contains(&(i, *o))) {
            matrix.push(json!({ "input": i, "output": o, "enabled": false, "invert": false, "gainDb": 0.0 }));
        }
    }
    doc["matrix"] = Value::Array(matrix);
    doc
}

/// The channel a document's block names; its index wins over its id.
fn channel_ref(c: &Value, outputs: usize) -> Option<ChannelRef> {
    match (flag(c, "isOutput", false), c.get("outputIndex").and_then(Value::as_i64), c.get("inputIndex").and_then(Value::as_i64)) {
        (true, Some(o), _) => Some(ChannelRef::Output(o.max(0) as usize)),
        (false, _, Some(i)) => Some(ChannelRef::Input(i.max(0) as usize)),
        _ => ref_for_id(int(c, "channelId", -1), outputs),
    }
}

impl DspiCore {
    /// Why a preset's wireless source is not applied, or None to apply it
    /// (macOS `PresetDocumentTransfer.wirelessSourceSkip`): the input is off,
    /// or the board has no such input.
    fn wireless_source_skip(&self, source: u8) -> Option<String> {
        if !(INPUT_SOURCE_BLUETOOTH..=INPUT_SOURCE_VBAN).contains(&source) || self.input_source_selectable(source) {
            return None;
        }
        let name = input_source_title(source, false);
        let s = &self.state;
        let exists = if s.input_sources_supported {
            s.input_sources_valid & (1 << source) != 0
        } else {
            s.wireless_sources[(source - INPUT_SOURCE_BLUETOOTH) as usize].is_input()
        };
        Some(if exists {
            format!("Input source {name} (the {name} input is off; turn it on in Settings > Inputs)")
        } else {
            format!("Input source {name} (this device has no {name} input)")
        })
    }

    /// Apply a document, in the macOS Console's order (`PresetDocumentApply`):
    /// the audio processing, the volumes, then with Hardware I/O the pins
    /// (through `PinIoApply`, which also selects the input source), the
    /// limiters and the decode settings.
    ///
    /// The audio part goes in one bulk SET, which carries only the sound (its
    /// device flag is off). The I/O, source, limiters, decode settings and the
    /// listening volume go through their own checked SETs once the bulk has
    /// landed.
    ///
    /// The whole apply holds the device lock (spec 7.7, macOS
    /// `PresetDocumentApply`) so no other session interleaves its writes
    /// with the document's; refused, nothing is written and the report is
    /// `locked_out`.
    pub fn import_preset(&mut self, v: &Value, options: u32) -> Result<ImportReport> {
        let timeout = crate::link::client::notices::MAX_LOCK_TIMEOUT;
        self.with_device_lock("Applying configuration", timeout, |c| c.import_preset_unlocked(v, options))
            .unwrap_or_else(|| Ok(ImportReport { locked_out: true, ..ImportReport::default() }))
    }

    /// The apply itself, for a flow that already holds the device lock (a
    /// device backup or restore): taking it again would release it at the
    /// end, since a release is not counted.
    pub(crate) fn import_preset_unlocked(&mut self, v: &Value, options: u32) -> Result<ImportReport> {
        let old = self.state.clone();
        let mut ns = self.state.clone();
        let rp2350 = ns.platform_id == 1;
        let n_in = ns.num_input_channels as usize;
        let n_out = ns.num_output_channels as usize;
        let max_delay = self.max_delay_ms();
        let hardware = options & IMPORT_HARDWARE != 0;
        let restore = options & IMPORT_RESTORE != 0;
        let io_only = hardware && options & IMPORT_IO_ONLY != 0;
        let filled = (restore && !io_only).then(|| filled_for_restore(v, n_in, n_out, rp2350));
        let v = filled.as_ref().unwrap_or(v);
        let mut missing: Vec<String> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        fn skip(list: &mut Vec<String>, s: String) {
            if !list.contains(&s) {
                list.push(s);
            }
        }

        // Global
        let g = v.get("global").cloned().unwrap_or(Value::Null);
        if let Some(pre) = floats(&g, "inputPreampsDb") {
            let (lo, hi) = ns.preamp_range();
            for (i, db) in pre.iter().enumerate().take(MAX_INPUTS) {
                ns.input_preamp_db[i] = db.clamp(lo, hi);
            }
        }
        ns.bypass = flag(&g, "bypass", ns.bypass);
        // 0..7 (7 = Bluetooth); anything else is the device's to refuse
        let doc_source = int(&g, "inputSource", INPUT_SOURCE_USB as i64).clamp(0, 255) as u8;
        // A restored preset has the links of its document and no others
        let kept_links = if restore { LinkTable::default() } else { old.links };
        ns.links = link_table(v, ns.num_input_channels, ns.num_output_channels, &kept_links);

        // Features
        if let Some(b) = block(v, "loudness") {
            ns.loudness_enabled = flag(b, "enabled", false);
            ns.loudness_ref_spl = f(b, "refSpl", 83.0);
            ns.loudness_intensity = f(b, "intensityPct", 100.0);
            ns.loudness_output_mask = int(b, "outputMask", ns.loudness_output_mask as i64) as u16;
            ns.loudness_treble = flag(b, "trebleEnabled", true);
        }
        // Absent in a file from before the tone controls: they stay as they are
        if let Some(b) = block(v, "tone") {
            let mode = int(b, "mode", 0);
            ns.tone_enabled = flag(b, "enabled", true);
            ns.tone_mode = if (0..=TONE_MODE_QUAD34 as i64).contains(&mode) { mode as u8 } else { TONE_MODE_STANDARD };
            ns.tone_bass_db = f(b, "bassDb", 0.0).clamp(-TONE_RANGE_DB, TONE_RANGE_DB);
            ns.tone_treble_db = f(b, "trebleDb", 0.0).clamp(-TONE_RANGE_DB, TONE_RANGE_DB);
            ns.tone_tilt_db = f(b, "tiltDb", 0.0).clamp(-TONE_RANGE_DB, TONE_RANGE_DB);
            ns.tone_output_mask = int(b, "outputMask", 0xFFFF) as u16;
        }
        if let Some(b) = block(v, "crossfeed") {
            ns.crossfeed_enabled = flag(b, "enabled", false);
            ns.crossfeed_preset = int(b, "preset", 0).clamp(0, 3) as u8;
            ns.crossfeed_freq = f(b, "freqHz", 700.0);
            ns.crossfeed_feed = f(b, "feedDb", 4.5);
            ns.crossfeed_itd = flag(b, "itd", true);
            ns.crossfeed_output_pair_mask = int(b, "outputPairMask", ns.crossfeed_output_pair_mask as i64) as u8;
        }
        if let Some(b) = block(v, "leveller") {
            ns.leveller_enabled = flag(b, "enabled", false);
            ns.leveller_speed = int(b, "speed", 0).clamp(0, 2) as u8;
            ns.leveller_lookahead = flag(b, "lookahead", true);
            ns.leveller_amount = f(b, "amountPct", 50.0);
            ns.leveller_max_gain_db = f(b, "maxGainDb", 15.0);
            ns.leveller_gate_db = f(b, "gateDb", -96.0);
            ns.leveller_detector_mask = int(b, "detectorMask", 0xFF) as u8;
            ns.leveller_apply_mask = int(b, "applyMask", 0xFF) as u8;
        }
        if let Some(b) = block(v, "psybass") {
            ns.psybass_enabled = flag(b, "enabled", false);
            ns.psybass_cutoff_hz = f(b, "cutoffHz", 80.0);
            ns.psybass_harmonics_db = f(b, "harmonicsDb", 0.0);
            ns.psybass_drive_db = f(b, "driveDb", 6.0);
            ns.psybass_character_pct = f(b, "characterPct", 50.0);
            ns.psybass_original_db = f(b, "originalDb", 0.0);
            ns.psybass_output_mask = int(b, "outputMask", ns.psybass_output_mask as i64) as u16;
        }
        if let Some(b) = block(v, "upmix") {
            if rp2350 {
                let mut p0 = UpmixProfile::from_json(b);
                if UpmixProfile::is_v1(b) {
                    // A v1 device routed through matrix rows 0-4; derive the
                    // routes from the document's matrix as the firmware does
                    // for an old preset slot (v2 spec §8.1)
                    let m: Vec<MigrationCrosspoint> = v.get("matrix").and_then(Value::as_array).into_iter().flatten()
                        .map(|x| MigrationCrosspoint {
                            input: int(x, "input", -1).max(-1) as usize,
                            output: int(x, "output", -1).max(-1) as usize,
                            enabled: flag(x, "enabled", false),
                            gain_db: f(x, "gainDb", 0.0),
                            invert: flag(x, "invert", false),
                        })
                        .collect();
                    p0.routes = migrated_routes(&m, n_out);
                }
                let p1 = b.get("additionalProfiles").and_then(Value::as_array).and_then(|a| a.first())
                    .map(UpmixProfile::from_json).unwrap_or_default();
                set_profiles(&mut ns, &[p0, p1]);
            } else {
                skip(&mut skipped, "Stereo upmixer (not supported by this device)".into());
            }
        }
        if let Some(b) = block(v, "subharm") {
            let s = &mut ns.subharm;
            s[0] = flag(b, "enabled", false) as u8 as f32;
            s[1] = int(b, "outputMask", s[1] as i64) as f32;
            for (k, key) in [(2, "lowDb"), (3, "highDb"), (4, "topDb"), (5, "boostDb"), (7, "selectDepthPct"),
                             (8, "selectHoldMs"), (9, "ceilingDb")] {
                s[k] = f(b, key, s[k]);
            }
            s[6] = int(b, "selectMode", s[6] as i64) as f32;
            s[10] = flag(b, "linkPairs", true) as u8 as f32;
        }
        if let Some(b) = block(v, "tube") {
            let t = &mut ns.tube;
            t[0] = flag(b, "enabled", false) as u8 as f32;
            t[1] = int(b, "outputMask", t[1] as i64) as f32;
            t[2] = int(b, "tubeType", t[2] as i64).clamp(0, 16) as f32;
            t[8] = int(b, "rectifier", t[8] as i64).clamp(0, 3) as f32;
            t[9] = flag(b, "xfmrEnabled", t[9] != 0.0) as u8 as f32;
            for (k, key) in [(3, "driveDb"), (4, "biasPct"), (5, "asymDb"), (6, "hardnessPct"), (7, "sagPct"),
                             (10, "xfmrDamping"), (11, "xfmrResHz"), (12, "mixPct"), (13, "trimDb")] {
                t[k] = f(b, key, t[k]);
            }
        }
        if let Some(b) = block(v, "spatial") {
            // Clamped as the firmware clamps; an unknown mode loads as width
            // with the stage off (macOS `SpatialBlock.config`)
            let mode = int(b, "mode", 0);
            let known = mode == 0 || mode == 1;
            ns.spatial_enabled = flag(b, "enabled", false) && known;
            ns.spatial_mode = if known { mode as u8 } else { 0 };
            ns.spatial_pair_mask = int(b, "pairMask", 0x01) as u8;
            for (k, key) in SPATIAL_KEYS.iter().enumerate() {
                let (lo, hi) = SPATIAL_RANGES[k];
                ns.spatial[k] = f(b, key, SPATIAL_DEFAULTS[k]).clamp(lo, hi);
            }
        }

        // Channels
        let (mut n_channels, mut n_bands, mut n_xover) = (0, 0, 0);
        let mut limiter_targets: Vec<(usize, bool, f32, f32, u8)> = Vec::new();
        for c in v.get("channels").and_then(Value::as_array).into_iter().flatten() {
            let r = channel_ref(c, n_out);
            let label = text(c, "name").filter(|s| !s.is_empty()).unwrap_or_else(|| format!("channel {}", int(c, "channelId", -1)));
            let w = match r {
                Some(ChannelRef::Input(i)) if i < n_in => i,
                Some(ChannelRef::Output(o)) if o < n_out => n_in + o,
                _ => {
                    missing.push(label);
                    continue;
                }
            };
            n_channels += 1;
            // An empty name leaves the channel's own
            if let Some(name) = text(c, "name").filter(|n| !n.is_empty()) {
                set_name(&mut ns.channel_names[w], &name);
            }
            ns.channel_delays[w] = f(c, "delayMs", 0.0).clamp(0.0, max_delay);
            // A channel without bands leaves its EQ alone; one with some
            // flattens the rest, so it is never a blend of two configurations.
            // Bands past the bank are dropped.
            let bands = c.get("eq").and_then(Value::as_array).cloned().unwrap_or_default();
            if !bands.is_empty() {
                for b in 0..BANDS_PER_CHANNEL {
                    let (p, ok) = bands.get(b).map(|x| band_from(x, false)).unwrap_or((FilterParams::default(), true));
                    if !ok {
                        skip(&mut skipped, "Filter types this firmware doesn't have (set to Off)".into());
                    }
                    if p.filter_type == FILTER_LINKWITZ_TRANSFORM && w < n_in {
                        skip(&mut skipped, "Linkwitz Transforms on inputs (set to Off)".into());
                        ns.filters[w][b] = FilterParams::default();
                        continue;
                    }
                    n_bands += 1;
                    ns.filters[w][b] = p;
                }
            }
            if let Some(ChannelRef::Output(o)) = r.filter(|_| w >= n_in) {
                ns.output_gain_db[o] = f(c, "gainDb", 0.0).clamp(-60.0, 12.0);
                ns.output_muted[o] = flag(c, "muted", false);
                ns.output_enabled[o] = flag(c, "enabled", true);
                // The firmware's output delay is the channel delay of this
                // output (bulk SET writes `outputs[o].delay_ms` over it), so
                // `delayMs` sets it and `outputDelayMs`, when the file has it,
                // overrides (macOS `applyChannel`: setDelay, then
                // setOutputDelay; Windows `OutputDelayMs ?? DelayMs`).
                // 1.1.6 files carry only `delayMs`.
                let delay = if c.get("outputDelayMs").is_some() { f(c, "outputDelayMs", 0.0) } else { f(c, "delayMs", 0.0) };
                ns.output_delay_ms[o] = delay.clamp(0.0, max_delay);
                ns.channel_delays[w] = ns.output_delay_ms[o];
                let xs = c.get("crossover").and_then(Value::as_array).cloned().unwrap_or_default();
                if !xs.is_empty() {
                    for b in 0..MAX_XOVER_BANDS {
                        let (p, ok) = xs.get(b).map(|x| band_from(x, true)).unwrap_or((FilterParams::default(), true));
                        if !ok {
                            skip(&mut skipped, "Crossover types this firmware doesn't have (set to Off)".into());
                        }
                        n_xover += 1;
                        ns.xover[w][b] = p;
                    }
                }
                // Limiters follow the output config, so they go with the
                // hardware I/O; a channel without one leaves the output's alone
                if let (true, Some(l)) = (hardware, block(c, "limiter")) {
                    limiter_targets.push((
                        o,
                        flag(l, "enabled", false),
                        f(l, "thresholdDb", -1.0),
                        f(l, "releaseMs", 100.0),
                        int(l, "linkGroup", 0).clamp(0, 4) as u8,
                    ));
                }
            }
        }

        // Matrix: every crosspoint the document has
        let mut n_points = 0;
        for x in v.get("matrix").and_then(Value::as_array).into_iter().flatten() {
            let (i, o) = (int(x, "input", -1), int(x, "output", -1));
            if i < 0 || o < 0 || i as usize >= MAX_INPUTS || o as usize >= n_out {
                continue;
            }
            let (i, o) = (i as usize, o as usize);
            ns.matrix_routing[i][o] = flag(x, "enabled", false);
            ns.matrix_invert[i][o] = flag(x, "invert", false);
            ns.matrix_gain[i][o] = f(x, "gainDb", 0.0);
            n_points += 1;
        }

        // The audio in one bulk write
        if io_only {
            // None of the sound is applied, so none of it is reported
            missing.clear();
            skipped.clear();
        } else {
            self.state = ns;
            if let Err(e) = self.apply_all_params() {
                self.state = old;
                return Err(e);
            }
            // The device applies the bulk from its main loop and answers
            // BULK_LOCKED until then: re-read once it has, so the pin steps start
            // from what the device holds
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while self.refresh_params().is_err() {
                if std::time::Instant::now() >= deadline {
                    skip(&mut skipped, "Hardware IO, input source, limiters and decode settings (the device did not finish applying the audio settings in time)".into());
                    return Ok(Self::report(n_channels, n_bands, n_xover, n_points, missing, skipped, false));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        self.report_progress(if hardware { 0.4 } else { 0.9 });

        if options & IMPORT_VOLUMES != 0 && g.get("userVolumeDb").is_some() {
            let db = f(&g, "userVolumeDb", self.state.user_volume_db).clamp(-128.0, 0.0);
            if self.set_user_volume(db).is_err() {
                skip(&mut skipped, "Listening volume (refused by the device)".into());
            }
        }

        let multi_spdif = self.state.spdif_rx_count > 1;
        let generation = self.device_manager.transport().map(|t| t.generation());
        if !hardware {
            // Without the hardware IO step the input blocks stay as they are,
            // and the device refuses a source whose block is off
            let now = self.state.input_source;
            if now != doc_source {
                if self.input_source_selectable(doc_source) {
                    let st = self.set_input_source_and_wait(doc_source);
                    if !matches!(st, Ok(PIN_CONFIG_SUCCESS)) {
                        skip(&mut skipped, format!("Input source {} (refused by the device)", input_source_title(doc_source, multi_spdif)));
                    }
                } else if let Some(reason) = self.wireless_source_skip(doc_source) {
                    skip(&mut skipped, reason);
                } else {
                    let todo = if restore {
                        "turn it on in Settings > Inputs, select it and save the preset"
                    } else {
                        "apply Hardware I/O too, or turn it on in Settings"
                    };
                    skip(&mut skipped, format!(
                        "Input source {} (its input is switched off on this device; {todo})",
                        input_source_title(doc_source, multi_spdif)
                    ));
                }
            }
        }

        if hardware {
            let io = block(v, "io").cloned().unwrap_or(Value::Object(Map::new()));
            let limit = self.spdif_input_limit();
            let current = self.current_pin_io_config(limit);
            let mut t = PinIoConfig::default();
            let slots = current.slot_types.as_ref().map_or(0, Vec::len);
            let doc_types = ints(&io, "outputSlotTypes").unwrap_or_else(|| vec![0; 4]);
            t.slot_types = Some((0..slots).map(|k| doc_types.get(k).copied().unwrap_or(0).clamp(0, 255) as u8).collect());
            let doc_pins = ints(&io, "outputPins").unwrap_or_else(|| OUTPUT_PIN_DEFAULTS.iter().map(|&p| p as i64).collect());
            let cur_pins = current.output_pins.clone().unwrap_or_default();
            t.output_pins = Some((0..slots).map(|k| doc_pins.get(k).map_or(cur_pins[k], |&p| p as u8)).collect());
            if let (Some(cur), Some(pins)) = (current.output_pins_r.clone(), ints(&io, "outputPinsR")) {
                t.output_pins_r = Some((0..slots).map(|k| pins.get(k).map_or(cur[k], |&p| p as u8)).collect());
            }
            if let (Some(cur), Some(levels)) = (current.pwm_levels.clone(), ints(&io, "pwmLevels")) {
                t.pwm_levels = Some((0..slots).map(|k| levels.get(k).map_or(cur[k], |&l| l.clamp(0, 2) as u8)).collect());
            }
            // Absent in older files: the device's own stay
            t.output_count = io.get("outputSlotCount").and_then(Value::as_i64).map(|n| n.clamp(1, slots.max(1) as i64) as u8);
            let on = io.get("outputsEnabled").and_then(Value::as_bool);
            if current.outputs_on.is_some() {
                t.outputs_on = on;
            } else if on == Some(false) {
                skip(&mut skipped, "Main outputs off (this device can't switch them off)".into());
            }
            t.bck_pins = Some(vec![int(&io, "i2sBckPin", 14) as u8, int(&io, "i2sBckPinSlave", 26) as u8]);
            t.mck_enabled = Some(flag(&io, "mckEnabled", false));
            t.mck_pin = Some(int(&io, "mckPin", 13) as u8);
            t.mck_multiplier = Some((int(&io, "mckMultiplier", 128) == 256) as u8);
            t.clock_pin_mode = Some(int(&io, "i2sClockPinMode", 0).clamp(0, 255) as u8);
            t.clock_mode = Some(int(&io, "i2sClockMode", 0).clamp(0, 255) as u8);
            if let Some(pins) = current.spdif_pins.clone() {
                let doc_rx = ints(&io, "spdifRxPins").unwrap_or_else(|| SPDIF_RX_PIN_DEFAULTS[..3].iter().map(|&p| p as i64).collect());
                let pin4 = io.get("spdifRxPin4").and_then(Value::as_i64);
                t.spdif_pins = Some((0..pins.len()).map(|i| {
                    let doc = if i == 3 { pin4 } else { doc_rx.get(i).copied() };
                    doc.map_or(pins[i], |p| p as u8)
                }).collect());
                t.spdif_enabled = Some(flag(&io, "spdifInputEnabled", true));
                let count = match io.get("spdifInputCount").and_then(Value::as_i64) {
                    Some(n) => n.clamp(1, 4) as u8,
                    None => spdif_count_from_mask(int(&io, "spdifEnabledExt", 0) as u8),
                };
                t.spdif_count = Some(count.min(pins.len() as u8));
                if count as usize > pins.len() {
                    skip(&mut skipped, format!("S/PDIF inputs above {} (not supported by this firmware)", pins.len()));
                }
                // The source goes with the pins: it is a pin-checked start.
                // A restore of the device's wiring leaves it to the presets
                if restore && io_only {
                } else if let Some(reason) = self.wireless_source_skip(doc_source) {
                    skip(&mut skipped, reason);
                } else {
                    t.input_source = Some(doc_source);
                }
            }
            if let Some(pins) = current.i2s_rx_pins.clone() {
                let max_channels = 2 * pins.len() as i64;
                let channels = int(&io, "i2sInputChannels", 2).min(max_channels);
                if [2, 4, 6, 8].contains(&channels) {
                    t.i2s_channels = Some(channels as u8);
                }
                t.i2s_enabled = Some(flag(&io, "i2sInputEnabled", doc_source == INPUT_SOURCE_I2S));
                let doc_rx = ints(&io, "i2sRxPins").unwrap_or_else(|| I2S_RX_PIN_DEFAULTS.iter().map(|&p| p as i64).collect());
                t.i2s_rx_pins = Some((0..pins.len()).map(|k| doc_rx.get(k).map_or(pins[k], |&p| p as u8)).collect());
                t.i2s_rate = Some(match int(&io, "i2sInputRateHz", 48_000) { 44_100 => 0, 96_000 => 2, _ => 1 });
            }
            if current.adat_pin.is_some() {
                t.adat_pin = Some(int(&io, "adatPin", ADAT_PIN_DEFAULT as i64) as u8);
                t.adat_enabled = Some(flag(&io, "adatEnabled", false));
            } else if flag(&io, "adatEnabled", false) {
                skip(&mut skipped, "ADAT output (not supported by this device)".into());
            }
            if current.adat_in_pin.is_some() {
                let pin = int(&io, "adatInputPin", ADAT_INPUT_PIN_UNSET as i64) as u8;
                if pin != ADAT_INPUT_PIN_UNSET {
                    t.adat_in_pin = Some(pin);
                }
                t.adat_in_clock_mode = Some(int(&io, "adatInputClockMode", 0).clamp(0, 255) as u8);
                t.adat_in_enabled = Some(flag(&io, "adatInputEnabled", false));
            } else if flag(&io, "adatInputEnabled", false) {
                skip(&mut skipped, "ADAT input (not supported by this device)".into());
            }

            let (problems, notes) = self.apply_pin_io(t);
            for p in problems.into_iter().chain(notes) {
                skip(&mut skipped, p);
            }
            let same_device = self.device_manager.transport().map(|t| t.generation()) == generation;
            if same_device {
                if let Some(d) = block(&io, "dacHwMute").filter(|_| !restore) {
                    if self.state.dac_mute_supported {
                        let (en, low) = (flag(d, "enabled", false), flag(d, "activeLow", true));
                        let pin = int(d, "pin", DAC_HW_MUTE_PIN_NONE as i64) as u8;
                        let (hold, release) = (int(d, "holdMs", 0) as u16, int(d, "releaseMs", 0) as u16);
                        if self.set_dac_mute(en, low, pin, hold, release).is_ok() {
                            // Validated on the device's main loop: read back what it kept
                            std::thread::sleep(std::time::Duration::from_millis(150));
                            if self.fetch_dac_mute().is_err() {
                                skip(&mut skipped, "External DAC hardware mute (refused by the device)".into());
                            }
                        } else {
                            skip(&mut skipped, "External DAC hardware mute (refused by the device)".into());
                        }
                    } else {
                        skip(&mut skipped, "External DAC hardware mute (not supported by this firmware)".into());
                    }
                }

                // Limiters: leave the groups, set each output, rejoin in
                // ascending order (macOS `applyLimiterSettings`)
                let only_preset_wiring = options & IMPORT_ONLY_PRESET_WIRING != 0;
                if only_preset_wiring {
                    limiter_targets.clear();
                }
                limiter_targets.sort_by_key(|t| t.0);
                for &(o, ..) in &limiter_targets {
                    if self.state.limiter_link_group[o] != 0 {
                        let _ = self.set_limiter_param(o as u8, LIMITER_PARAM_LINK_GROUP, 0.0);
                    }
                }
                for &(o, en, th, rel, _) in &limiter_targets {
                    let _ = self.set_limiter_param(o as u8, LIMITER_PARAM_THRESHOLD_DB, th);
                    let _ = self.set_limiter_param(o as u8, LIMITER_PARAM_RELEASE_MS, rel);
                    let _ = self.set_limiter_param(o as u8, LIMITER_PARAM_ENABLED, en as u8 as f32);
                }
                for &(o, .., group) in &limiter_targets {
                    if group != 0 {
                        let _ = self.set_limiter_param(o as u8, LIMITER_PARAM_LINK_GROUP, group as f32);
                    }
                }

                if let Some(on) = g.get("lgSoundSyncEnabled").and_then(Value::as_bool).filter(|_| !restore) {
                    if on != self.state.lg_sound_sync_enabled && self.set_lg_sound_sync(on).is_err() {
                        skip(&mut skipped, "LG Sound Sync (not supported by this firmware)".into());
                    }
                }

                // AC-3 / DTS decode; out-of-range modes take the defaults
                if let Some(b) = block(v, "decode").filter(|_| !only_preset_wiring) {
                    let drc = int(b, "drcMode", 1);
                    let dn = int(b, "dialnormMode", 1);
                    let want = [
                        flag(b, "enabled", true) as u8,
                        if (0..=2).contains(&drc) { drc as u8 } else { 1 },
                        if (0..=1).contains(&dn) { dn as u8 } else { 1 },
                    ];
                    let have = self.state.decode_config();
                    if want != [have.0 as u8, have.1, have.2] && self.set_decode_config(want[0] != 0, want[1], want[2]).is_err() {
                        skip(&mut skipped, "AC-3 / DTS decode settings (refused by the device)".into());
                    }
                }
            }
        }

        Ok(Self::report(n_channels, n_bands, n_xover, n_points, missing, skipped, hardware))
    }

    #[allow(clippy::too_many_arguments)]
    fn report(
        n_channels: usize, n_bands: usize, n_xover: usize, n_points: usize, missing: Vec<String>, skipped: Vec<String>,
        hardware: bool,
    ) -> ImportReport {
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        let mut lines = vec![format!(
            "Applied {n_channels} channel{}, {n_bands} EQ band{}, {n_xover} crossover band{} and {n_points} crosspoint{}.",
            plural(n_channels), plural(n_bands), plural(n_xover), plural(n_points)
        )];
        if !missing.is_empty() {
            lines.push(format!("Not present on this device: {}.", missing.join(", ")));
        }
        if !skipped.is_empty() {
            lines.push(format!("Skipped: {}.", skipped.join("; ")));
        }
        let clean = missing.is_empty() && skipped.is_empty();
        lines.push("The sound is live but not yet in a preset. Save it to a preset slot to keep it.".into());
        if hardware {
            lines.push("The hardware settings are stored on the device automatically. \
                        Undo in Settings puts them back, except for the output limiters.".into());
        }
        ImportReport { lines, clean, locked_out: false, missing, skipped }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_ids_match_the_shared_schema() {
        assert_eq!(id_for_input(0), 0);
        assert_eq!(id_for_input(2), 11);
        assert_eq!(id_for_output(0), 2);
        assert_eq!(id_for_output(7), 9);
        assert_eq!(ref_for_id(11, 8), Some(ChannelRef::Input(2)));
        assert_eq!(ref_for_id(9, 8), Some(ChannelRef::Output(7)));
        // 1.1.6's RP2350 PDM output (id 10) and RP2040 PDM (id 6) are gone
        assert_eq!(ref_for_id(10, 8), None);
        assert_eq!(ref_for_id(6, 4), None);
    }

    #[test]
    fn reads_the_windows_fixture() {
        // A file written by the macOS Console (from the Windows interop tests)
        let text = r#"{"schemaVersion": 1, "meta": {"name": "Desk", "platform": "RP2350", "firmwareVersion": "1.1.5",
            "savedUtc": "2026-07-14T09:31:07.4821563+00:00"},
          "global": {"inputPreampsDb": [-3, -3, 0, 0, 0, 0, 0, 0], "bypass": false, "inputSource": 1,
                     "inputPairLinked": [true, false, false, false]},
          "psybass": null, "upmix": null,
          "channels": [{"channelId": 0, "name": "Master L", "isOutput": false, "delayMs": 0,
              "eq": [{"type": 1, "freqHz": 100, "q": 1, "gain": 3, "qp": 0.707, "bypass": false}], "crossover": []},
            {"channelId": 10, "name": "PDM", "isOutput": true, "delayMs": 2, "gainDb": -4,
              "crossover": [{"type": 34, "freqHz": 80, "q": 0.707, "gain": 0, "qp": 0.707, "bypass": false}]}],
          "matrix": [{"input": 0, "output": 8, "enabled": true, "invert": false, "gainDb": -3}]}"#;
        let v = parse(text).unwrap();
        assert_eq!(provenance(&v).0, "Desk");
        assert!(block(&v, "psybass").is_none(), "null block is absent");
        let ch = &v["channels"][1];
        assert_eq!(ref_for_id(int(ch, "channelId", -1), 8), None, "the PDM output is gone");
        let (band, ok) = band_from(&ch["crossover"][0], true);
        assert!(ok && band.filter_type == 34 && band.freq == 80.0);
        assert_eq!(f(&v["global"], "inputPreampsDb", 0.0), 0.0, "wrong type takes the default");
    }

    #[test]
    fn rejects_empty_and_future_files() {
        assert!(parse("{}").unwrap_err().contains("no channel data"));
        assert!(parse(r#"{"schemaVersion": 2, "channels": [{}]}"#).unwrap_err().contains("format 2"));
        assert!(parse("not json").unwrap_err().starts_with("Not a valid configuration file"));
    }

    #[test]
    fn export_round_trips_the_fields_it_writes() {
        let mut s = DspState::default();
        s.platform_id = 1;
        s.num_input_channels = 8;
        s.num_output_channels = 8;
        s.num_pin_outputs = 4;
        s.filters[9][0] = FilterParams { filter_type: 1, bypass: false, freq: 250.0, q: 1.4, gain: -2.5, qp: 0.707 };
        set_name(&mut s.channel_names[8], "Left Woofer");
        s.links[0] = links::starting(&s.links, 0b11, true);
        s.matrix_routing[1][3] = true;
        let text = export(&s, "Test", "0.1");
        let v = parse(&text).unwrap();
        let out1 = v["channels"].as_array().unwrap().iter().find(|c| c["outputIndex"] == 1).unwrap();
        assert_eq!(out1["channelId"], 3);
        assert_eq!(out1["eq"][0]["freqHz"], 250.0);
        let out0 = v["channels"].as_array().unwrap().iter().find(|c| c["outputIndex"] == 0).unwrap();
        assert_eq!(out0["name"], "Left Woofer");
        assert_eq!(v["global"]["inputPairLinked"][0], true);
        assert!(v["matrix"].as_array().unwrap().iter().any(|x| x["input"] == 1 && x["output"] == 3 && x["enabled"] == true));
        assert!(text.find("\"channels\"").unwrap() < text.find("\"crossfeed\"").unwrap(), "keys sorted");
        assert_eq!(v["io"]["outputPins"].as_array().unwrap().len(), 4);
        assert_eq!(v["decode"]["enabled"], true);
        assert_eq!(v["spatial"]["widthPct"], 0.0);
    }

    #[test]
    fn old_spdif_mask_migrates_to_a_count() {
        // As the macOS Console: the highest input the mask enables
        for (mask, count) in [(0u8, 1u8), (1, 2), (2, 3), (3, 3), (4, 4), (5, 4)] {
            assert_eq!(spdif_count_from_mask(mask), count, "mask {mask}");
        }
    }

    // ── import_preset against a scripted device ──

    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use crate::registry::{vc, VendorCommand};
    use crate::transport::mock::MockTransport;
    use crate::transport::{CmdRequest, Dir};

    const IMAGE: &[u8] = include_bytes!("testdata/v42_rp2350.bin");
    const MAC_117: &str = include_str!("testdata/macos_1.1.7.dspipreset");
    const MAC_116: &str = include_str!("testdata/macos_1.1.6.dspipreset");

    /// A core on the captured RP2350 image, over a device that accepts every
    /// SET, reads back what was set, applies a bulk SET at once and has no
    /// pin conflicts. Board defaults: S/PDIF block on (count 1), I2S and
    /// ADAT off, source USB.
    fn core() -> (DspiCore, Arc<MockTransport>) {
        let regs: Arc<Mutex<HashMap<(u16, u16), Vec<u8>>>> = Arc::default();
        let t = MockTransport::new(move |r: &CmdRequest| {
            let mut regs = regs.lock().unwrap();
            match r.dir {
                Dir::Set => {
                    regs.insert((r.id(), r.w_value), r.payload.clone());
                    Ok(vec![])
                }
                Dir::Get if r.id() == vc::INPUT::SPDIF_RX_CONFIG.id => Ok(vec![4, 1, 1, 5, 20, 21, 22]),
                Dir::Get => Ok(regs.get(&(r.id(), r.w_value)).cloned().unwrap_or_else(|| vec![0; r.w_length as usize])),
            }
        });
        let mut s = DspState::default();
        decode_bulk(IMAGE, &mut s).unwrap();
        s.input_enable_mask = INPUT_ENABLE_SPDIF;
        s.spdif_rx_count = 1;
        s.input_source = INPUT_SOURCE_USB;
        s.master_volume_db = -30.0;
        s.dac_mute_supported = true;
        s.derive_input_flags();
        *t.bulk.lock().unwrap() = encode_bulk(&s);
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        c.state = s;
        (c, t)
    }

    fn sets(t: &MockTransport, cmd: &VendorCommand) -> Vec<(u16, Vec<u8>)> {
        t.requests().into_iter().filter(|r| r.dir == Dir::Set && r.id() == cmd.id).map(|r| (r.w_value, r.payload)).collect()
    }

    /// The state of the image the import wrote with its bulk SET.
    fn written(t: &MockTransport) -> DspState {
        let mut s = DspState::default();
        decode_bulk(&t.bulk.lock().unwrap(), &mut s).unwrap();
        s
    }

    fn skipped(r: &ImportReport) -> String {
        r.lines.iter().find(|l| l.starts_with("Skipped: ")).cloned().unwrap_or_default()
    }

    /// macOS showImportResult: where the hardware part went is said only when
    /// it was asked for.
    #[test]
    fn a_hardware_import_says_it_is_stored() {
        let doc = parse(MAC_117).unwrap();
        for hardware in [false, true] {
            let (mut c, _t) = core();
            let r = c.import_preset(&doc, if hardware { IMPORT_HARDWARE } else { 0 }).unwrap();
            assert_eq!(r.lines.last().unwrap().starts_with("The hardware settings are stored"), hardware, "{:?}", r.lines);
        }
    }

    /// macOS `bluetoothSourceSkip`: a radio board with its Bluetooth input
    /// off says so; with it on, the source is applied.
    #[test]
    fn a_bluetooth_source_follows_the_boards_bluetooth_input() {
        let (mut c, t) = core();
        c.state.radio_present = true;
        c.state.bluetooth_supported = true;
        c.state.wireless_sources[0].caps = WIRELESS_CAP_BUILT | WIRELESS_CAP_INPUT;
        let doc = parse(MAC_117).unwrap();
        let r = c.import_preset(&doc, IMPORT_VOLUMES).unwrap();
        let sk = skipped(&r);
        assert!(sk.contains("Input source Bluetooth (the Bluetooth input is off; turn it on in Settings > Inputs)"), "{sk}");
        assert!(sets(&t, &vc::INPUT::SOURCE).is_empty());

        let (mut c, t) = core();
        c.state.radio_present = true;
        c.state.bluetooth_supported = true;
        c.state.bluetooth_enabled = true;
        let r = c.import_preset(&doc, IMPORT_VOLUMES).unwrap();
        assert!(!skipped(&r).contains("Bluetooth"), "{}", skipped(&r));
        assert_eq!(sets(&t, &vc::INPUT::SOURCE), vec![(0, vec![7u8])]);
    }

    /// Earlier Windows builds wrote pin arrays as base64 strings; they are
    /// read like number arrays (Windows `ByteArrayAsNumbersConverter`).
    #[test]
    fn base64_pin_arrays_read_like_number_arrays() {
        let v = serde_json::json!({"a": [6, 7, 8], "b": "BgcI", "c": "not base64!", "d": 3});
        assert_eq!(ints(&v, "a"), Some(vec![6, 7, 8]));
        assert_eq!(ints(&v, "b"), Some(vec![6, 7, 8]));
        assert_eq!(ints(&v, "c"), None);
        assert_eq!(ints(&v, "d"), None);
        assert_eq!(ints(&v, "e"), None);
    }

    /// A 1.1.6 file has no `outputDelayMs`: an output's `delayMs` is its
    /// delay (macOS `applyChannel` sets it, Windows `OutputDelayMs ??
    /// DelayMs`). With `outputDelayMs` present, that one wins.
    #[test]
    fn an_output_delay_comes_from_delay_ms_when_the_file_has_no_output_delay() {
        let mut doc = parse(MAC_116).unwrap();
        {
            let chans = doc["channels"].as_array_mut().unwrap();
            let out2 = chans.iter_mut().find(|c| c["isOutput"] == true && c["outputIndex"] == 2).unwrap();
            out2["delayMs"] = serde_json::json!(2.5);
            assert!(out2.get("outputDelayMs").is_none());
        }
        let (mut c, t) = core();
        c.state.output_delay_ms[2] = 0.0;
        c.import_preset(&doc, IMPORT_VOLUMES).unwrap();
        let w = written(&t);
        assert_eq!(w.output_delay_ms[2], 2.5);
        assert_eq!(c.state.output_delay_ms[2], 2.5);

        // outputDelayMs overrides delayMs
        let chans = doc["channels"].as_array_mut().unwrap();
        let out2 = chans.iter_mut().find(|c| c["isOutput"] == true && c["outputIndex"] == 2).unwrap();
        out2["outputDelayMs"] = serde_json::json!(4.0);
        let (mut c, t) = core();
        c.import_preset(&doc, IMPORT_VOLUMES).unwrap();
        assert_eq!(written(&t).output_delay_ms[2], 4.0);
    }

    #[test]
    fn a_macos_117_file_without_hardware_io_leaves_the_io_alone() {
        let (mut c, t) = core();
        let old = c.state.clone();
        let doc = parse(MAC_117).unwrap();
        let r = c.import_preset(&doc, IMPORT_VOLUMES).unwrap();
        let w = written(&t);
        // The bulk carries the device's own I/O, source and blocks
        assert_eq!((w.input_source, w.input_enable_mask, w.spdif_rx_count), (old.input_source, old.input_enable_mask, old.spdif_rx_count));
        assert_eq!((w.output_types, w.output_pins, w.output_pins_r), (old.output_types, old.output_pins, old.output_pins_r));
        assert_eq!((w.limiter_enabled, w.decode_config), (old.limiter_enabled, old.decode_config));
        // The bulk carries the sound alone; the master volume is never applied,
        // the listening volume has its own command
        assert_eq!(read_u32_le(&t.bulk.lock().unwrap(), OFF_FLAGS), 0);
        assert!(sets(&t, &vc::ROUTE::MASTER_VOLUME).is_empty());
        assert_eq!(sets(&t, &vc::ROUTE::USER_VOLUME), vec![(0, (-6.0f32).to_le_bytes().to_vec())]);
        let sk = skipped(&r);
        // Bluetooth is source 7, not S/PDIF 4, and cannot be selected here
        assert!(sk.contains("Input source Bluetooth (this device has no Bluetooth input)"), "{sk}");
        assert!(sets(&t, &vc::INPUT::SOURCE).is_empty());
        // No I/O SETs without the option
        for cmd in [vc::INPUT::SPDIF_RX_ENABLE, vc::INPUT::SPDIF_RX_COUNT, vc::INPUT::I2S_RX_ENABLE, vc::OUTPUT::PIN_R,
                    vc::OUTPUT::TYPE, vc::INPUT::DECODE_CONFIG] {
            assert!(sets(&t, &cmd).is_empty(), "{cmd:?}");
        }
        // Empty eq / crossover arrays and an empty name leave the channel alone
        let out0 = n_in(&c) + 0;
        assert_eq!(w.filters[out0], old.filters[out0]);
        assert_eq!(w.xover[out0], old.xover[out0]);
        assert_eq!(w.channel_names[out0], old.channel_names[out0]);
        assert_eq!(name_of(&w.channel_names[n_in(&c) + 2]), "Sub");
        assert_eq!(w.filters[0][0].freq, 120.0);
        assert_eq!(w.xover[n_in(&c) + 2][0].filter_type, 34);
        // Upmix v2, both profiles
        let p = profiles(&w);
        assert_eq!((p[0].base[3], p[0].routes[5].out_mask, p[0].routes[5].trim_q1, p[0].routes[5].invert), (80.0, 0x40, -12, true));
        assert_eq!((p[0].back_offset_ms, p[0].base[13]), (3.0, -1.5));
        assert_eq!((p[1].src_a, p[1].src_b, p[1].active_counts, p[1].base[3], p[1].routes[0].out_mask), (2, 3, 0x02, 60.0, 0x01));
        // Spatial clamped as the firmware clamps
        assert_eq!((w.spatial_enabled, w.spatial_mode, w.spatial[0]), (true, 1, 200.0));
        assert!(!r.clean);
    }

    fn n_in(c: &DspiCore) -> usize {
        c.state.num_input_channels as usize
    }

    #[test]
    fn a_macos_117_file_with_hardware_io_goes_through_the_pin_steps() {
        let (mut c, t) = core();
        let old = c.state.clone();
        let doc = parse(MAC_117).unwrap();
        let r = c.import_preset(&doc, IMPORT_HARDWARE).unwrap();
        eprintln!("{:#?}", r.lines);
        // The bulk still changes no I/O
        let w = written(&t);
        assert_eq!((w.output_types, w.input_enable_mask), (old.output_types, old.input_enable_mask));
        // The I/O went in its own SETs
        assert_eq!(sets(&t, &vc::INPUT::SPDIF_RX_COUNT), vec![(0, vec![2])]);
        assert_eq!(sets(&t, &vc::INPUT::I2S_RX_ENABLE), vec![(0, vec![1])]);
        assert!(sets(&t, &vc::OUTPUT::TYPE).contains(&(0, vec![OUTPUT_TYPE_PWM])));
        assert!(sets(&t, &vc::OUTPUT::PWM_LEVEL).contains(&(0, vec![1])) || c.state.pwm_levels[0] == 1);
        assert_eq!(sets(&t, &vc::INPUT::DECODE_CONFIG), vec![(0, vec![0, 2, 0, 0])]);
        assert_eq!(c.state.decode_config, [0, 2, 0]);
        // Limiters: groups left first, values set, then rejoined
        let groups = sets(&t, &LIMITER_COMMANDS[LIMITER_PARAM_LINK_GROUP as usize]);
        let thresholds = sets(&t, &LIMITER_COMMANDS[LIMITER_PARAM_THRESHOLD_DB as usize]);
        assert!(!thresholds.is_empty());
        assert_eq!(groups.iter().map(|(o, _)| *o).collect::<Vec<_>>(), vec![0, 1], "joined in ascending order");
        assert!(c.state.limiter_enabled[0] && c.state.limiter_enabled[1] && !c.state.limiter_enabled[2]);
        assert_eq!((c.state.limiter_link_group[0], c.state.limiter_link_group[1]), (1, 1));
        assert_eq!(c.state.limiter_threshold_db[0], -6.0);
        // Bluetooth is still reported, not mapped to an S/PDIF input
        let sk = skipped(&r);
        assert!(sk.contains("Input source Bluetooth"), "{sk}");
        assert!(!sets(&t, &vc::INPUT::SOURCE).iter().any(|(_, p)| p[0] == 6), "never S/PDIF 4");
        assert_eq!(c.state.spdif_rx_count, 2);
        assert_ne!(c.state.input_enable_mask & INPUT_ENABLE_I2S, 0);
    }

    #[test]
    fn a_116_file_reports_the_pdm_channel_migrates_the_upmix_and_skips_a_blocked_source() {
        let (mut c, t) = core();
        let doc = parse(MAC_116).unwrap();
        let r = c.import_preset(&doc, 0).unwrap();
        let missing = r.lines.iter().find(|l| l.starts_with("Not present")).cloned().unwrap_or_default();
        assert!(missing.contains("PDM Sub"), "{missing}");
        let w = written(&t);
        // v1 upmix: routes from the matrix (rows 0-1 feed outputs 0 and 1 alone)
        let p = profiles(&w);
        assert_eq!((p[0].base[0], p[0].base[3]), (1.0, 70.0));
        assert_eq!((p[0].routes[0].out_mask, p[0].routes[1].out_mask), (0x01, 0x02));
        assert_eq!(p[0].routes[0].trim_q1, -2);
        assert_eq!(p[1], UpmixProfile::default());
        // I2S's block is off and Hardware I/O was not asked for
        let sk = skipped(&r);
        assert!(sk.contains("Input source I2S (its input is switched off on this device; apply Hardware I/O too, or turn it on in Settings)"), "{sk}");
        assert!(sets(&t, &vc::INPUT::SOURCE).is_empty());
        assert_eq!(w.input_enable_mask, INPUT_ENABLE_SPDIF);
    }

    #[test]
    fn a_116_file_with_hardware_io_turns_on_the_i2s_block_and_selects_it_last() {
        let (mut c, t) = core();
        let doc = parse(MAC_116).unwrap();
        let r = c.import_preset(&doc, IMPORT_HARDWARE).unwrap();
        eprintln!("{:#?}", r.lines);
        assert_eq!(sets(&t, &vc::INPUT::I2S_RX_ENABLE), vec![(0, vec![1])]);
        assert_eq!(sets(&t, &vc::INPUT::SPDIF_RX_COUNT), vec![(0, vec![2])], "mask 1 = inputs 1-2");
        let log = t.requests();
        let i2s_on = log.iter().position(|q| q.dir == Dir::Set && q.id() == vc::INPUT::I2S_RX_ENABLE.id).unwrap();
        let source = log.iter().position(|q| q.dir == Dir::Set && q.id() == vc::INPUT::SOURCE.id).unwrap();
        assert!(source > i2s_on);
        assert_eq!(c.state.input_source, INPUT_SOURCE_I2S);
        // The fifth (PDM) pin is not read as a slot
        assert!(sets(&t, &vc::OUTPUT::PIN).iter().all(|(slot, _)| *slot < 4));
        assert!(!skipped(&r).contains("Input source"), "{}", skipped(&r));
    }

    /// V42 stores no master volume in a preset and has no mode for it: a
    /// file's is never applied, whatever is asked (macOS).
    #[test]
    fn the_master_volume_is_never_applied() {
        let (mut c, t) = core();
        let r = c.import_preset(&parse(MAC_117).unwrap(), IMPORT_VOLUMES | IMPORT_HARDWARE).unwrap();
        assert!(sets(&t, &vc::ROUTE::MASTER_VOLUME).is_empty());
        assert_eq!(written(&t).master_volume_db, -30.0);
        assert!(!skipped(&r).contains("Master volume"));
        // LG Sound Sync is the device's: with the hardware I/O only
        let (mut c, t) = core();
        c.import_preset(&parse(MAC_117).unwrap(), IMPORT_VOLUMES).unwrap();
        assert!(sets(&t, &vc::INPUT::LG_SOUND_SYNC_ENABLE).is_empty());
    }

    /// macOS PresetDocumentTests, ChannelLinksTests: tone, treble and links
    /// survive the file, and a file from before them leaves tone alone.
    #[test]
    fn tone_and_links_round_trip_and_older_files_leave_them_alone() {
        let (mut c, _t) = core();
        c.state.loudness_treble = false;
        c.state.tone_enabled = true;
        c.state.tone_mode = TONE_MODE_QUAD34;
        c.state.tone_bass_db = -6.0;
        c.state.tone_tilt_db = 1.5;
        c.state.tone_output_mask = 0x0003;
        let ins = n_in(&c) as u8;
        let mut woofers = links::starting(&c.state.links, 0b11 << ins, false);
        woofers.set_name("Woofers");
        woofers.eq_bands = 0b101;
        c.state.links = LinkTable::default();
        c.state.links[0] = links::starting(&c.state.links, 0b11, true);
        c.state.links[3] = woofers;
        let doc = parse(&export(&c.state, "x", "t")).unwrap();
        let block = &doc["global"]["links"][1];
        assert_eq!((&block["name"], &block["outputs"], &block["eqBands"]), (&json!("Woofers"), &json!([0, 1]), &json!([0, 2])));
        assert_eq!(doc["global"]["inputPairLinked"], json!([true, false, false, false]));

        let (mut d, t) = core();
        d.import_preset(&doc, 0).unwrap();
        let w = written(&t);
        assert_eq!((w.loudness_treble, w.tone_enabled, w.tone_mode, w.tone_bass_db, w.tone_tilt_db, w.tone_output_mask),
                   (false, true, TONE_MODE_QUAD34, -6.0, 1.5, 0x0003));
        assert_eq!((w.links[0], w.links[1]), (c.state.links[0], woofers));

        // An older file: the pairs it names, the device's output links, its tone
        let old = parse(MAC_117).unwrap();
        assert!(old["global"].get("links").is_none() && old.get("tone").is_none());
        let (mut e, t) = core();
        e.state.links[2] = woofers;
        e.state.tone_bass_db = 4.0;
        e.import_preset(&old, 0).unwrap();
        let w = written(&t);
        assert!(w.links.contains(&woofers));
        assert_eq!(w.tone_bass_db, 4.0);
        let pairs = links::input_pair_mask(&w.links, ins);
        let want = old["global"]["inputPairLinked"].as_array().map_or(0, |a| a.iter().enumerate()
            .fold(0u8, |m, (p, x)| m | (x.as_bool().unwrap_or(false) as u8) << p));
        assert_eq!(pairs, want);
    }

    /// macOS `testDocumentLinksMoveBetweenPlatforms`: indices are kept per
    /// side, so outputs stay outputs; blocks that clash or shrink are dropped.
    #[test]
    fn links_move_between_platforms() {
        let doc = json!({"global": {"links": [
            {"name": "Mains", "outputs": [0, 1], "eq": true, "eqBands": [0, 1], "gain": true, "keepGainDifferences": true},
            {"outputs": [0, 2], "gain": true},
            {"outputs": [6, 7], "mute": true},
            {"inputs": [0, 1], "eq": true, "eqBands": [3], "mute": true},
        ]}});
        let t = link_table(&doc, 2, 4, &LinkTable::default());
        assert_eq!((t[0].channels, t[0].settings, t[0].keep, t[0].eq_bands), (0b1100, LINK_S_EQ | LINK_S_GAIN, LINK_S_GAIN, 0b11));
        assert_eq!((t[1].channels, t[1].settings), (0b11, LINK_S_EQ));
        assert!(!t[2].is_active());
        assert_eq!(link_table(&doc, 8, 8, &LinkTable::default())[1].channels, 0b11 << 14);
    }

    /// macOS OutputBlockTests: both settings travel, an RP2040 file has no
    /// switch, an older file leaves both alone.
    #[test]
    fn the_output_switch_and_count_travel_with_the_hardware() {
        let (mut c, t) = core();
        c.state.output_slot_count = 2;
        c.state.outputs_on = false;
        let doc = parse(&export(&c.state, "x", "t")).unwrap();
        assert_eq!((&doc["io"]["outputSlotCount"], &doc["io"]["outputsEnabled"]), (&json!(2), &json!(false)));
        c.state.output_slot_count = 4;
        c.state.outputs_on = true;
        c.import_preset(&doc, IMPORT_HARDWARE).unwrap();
        assert_eq!(sets(&t, &vc::OUTPUT::SLOT_COUNT), vec![(0, vec![2])]);
        assert_eq!(sets(&t, &vc::OUTPUT::ENABLE), vec![(0, vec![0])]);

        let mut pico = c.state.clone();
        pico.platform_id = 0;
        let doc = parse(&export(&pico, "x", "t")).unwrap();
        assert!(doc["io"].get("outputsEnabled").is_none());

        let (mut c, t) = core();
        c.import_preset(&parse(MAC_117).unwrap(), IMPORT_HARDWARE).unwrap();
        assert!(sets(&t, &vc::OUTPUT::SLOT_COUNT).is_empty() && sets(&t, &vc::OUTPUT::ENABLE).is_empty());
    }

    #[test]
    fn upmix_v2_survives_an_export_and_import() {
        let (mut c, _t) = core();
        let mut p = profiles(&c.state);
        p[0].routes[3] = crate::upmix::UpmixRoute { out_mask: 0x30, trim_q1: -5, invert: true };
        p[0].src_a = 1;
        p[0].src_b = 0;
        p[1].base[0] = 1.0;
        p[1].active_counts = 0x0C;
        p[1].back_offset_ms = 7.5;
        p[1].routes[6] = crate::upmix::UpmixRoute { out_mask: 0x80, trim_q1: 4, invert: false };
        set_profiles(&mut c.state, &p);
        let text = export(&c.state, "Round trip", "test");
        let doc = parse(&text).unwrap();
        assert!(doc["upmix"]["routes"].is_array() && doc["upmix"]["additionalProfiles"][0]["sourceA"].is_number());
        let (mut d, t) = core();
        d.import_preset(&doc, 0).unwrap();
        assert_eq!(profiles(&written(&t)), p);
    }

    #[test]
    fn spdif_enabled_ext_follows_the_block() {
        let mut s = DspState::default();
        decode_bulk(IMAGE, &mut s).unwrap();
        s.spdif_rx_count = 3;
        s.input_enable_mask = INPUT_ENABLE_SPDIF;
        let v = parse(&export(&s, "x", "t")).unwrap();
        assert_eq!(v["io"]["spdifEnabledExt"], 0b011);
        s.input_enable_mask = 0;
        let v = parse(&export(&s, "x", "t")).unwrap();
        assert_eq!(v["io"]["spdifEnabledExt"], 0);
    }
}
