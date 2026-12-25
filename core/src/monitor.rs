//! Interrupt Monitor: a log of the device's notification packets (bulk IN
//! EP 0x83), decoded into one line each in the macOS Console's format, with
//! PARAM_CHANGED named by its bulk-image offset. The notification listener
//! records every packet but the idle keep-alive, whether or not a window
//! shows the log; it keeps the last 2000.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::protocol::*;
use crate::types::{ChannelLink, MAX_CHANNELS, MAX_OUTPUTS, MAX_XOVER_BANDS};

const LOG_LIMIT: usize = 2000;

pub struct MonitorEntry {
    pub id: u64,
    /// Host time, ms since the Unix epoch.
    pub time_ms: i64,
    pub text: String,
}

#[derive(Default)]
pub struct MonitorLog {
    inner: Mutex<(VecDeque<MonitorEntry>, u64)>,
    error: Mutex<Option<String>>,
}

impl MonitorLog {
    pub fn record(&self, packet: &[u8]) {
        let time_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        let text = decode(packet);
        let mut g = self.inner.lock().unwrap();
        g.1 += 1;
        let id = g.1;
        if g.0.len() >= LOG_LIMIT {
            g.0.pop_front();
        }
        g.0.push_back(MonitorEntry { id, time_ms, text });
    }

    /// Why no notifications arrive: the reader keeps failing (None: it works).
    pub fn set_error(&self, error: Option<&str>) {
        *self.error.lock().unwrap() = error.map(Into::into);
    }

    pub fn error(&self) -> String {
        self.error.lock().unwrap().clone().unwrap_or_default()
    }

    pub fn clear(&self) {
        self.inner.lock().unwrap().0.clear();
    }

    /// Entries after `after_id`, oldest first, each `f`-ed; returns the last id.
    pub fn read_after(&self, after_id: u64, mut f: impl FnMut(&MonitorEntry)) -> u64 {
        let g = self.inner.lock().unwrap();
        for e in g.0.iter().filter(|e| e.id > after_id) {
            f(e);
        }
        g.1
    }
}

/// The float fields of WireUpmixParams after its four bytes, in order.
const UPMIX_FLOAT_FIELDS: [(&str, &str); 10] = [
    ("strength_pct", "%"),
    ("center_width_pct", "%"),
    ("threshold_pct", "%"),
    ("attack_ms", " ms"),
    ("release_ms", " ms"),
    ("detector_hpf_hz", " Hz"),
    ("surround_delay_ms", " ms"),
    ("surround_hpf_hz", " Hz"),
    ("surround_lpf_hz", " Hz"),
    ("decorr_pct", "%"),
];

fn source_label(s: u8) -> String {
    match s {
        0 => "?".into(),
        1 => "HOST".into(),
        2 => "BULK".into(),
        3 => "PRESET".into(),
        4 => "FACTORY".into(),
        5 => "GPIO".into(),
        6 => "INTERNAL".into(),
        7 => "UAC1".into(),
        8 => "UART".into(),
        9 => "I2C".into(),
        10 => "UDP".into(),
        11 => "BLE".into(),
        12 => "AUTOMATION".into(),
        _ => format!("src=0x{s:02X}"),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

fn le_f32(b: &[u8]) -> Option<f32> {
    (b.len() >= 4).then(|| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn le_u32(b: &[u8], at: usize) -> u32 {
    if b.len() < at + 4 { 0 } else { u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) }
}

/// One packet as a log line (without the timestamp).
pub fn decode(b: &[u8]) -> String {
    let Some(&first) = b.first() else { return "(empty)".into() };
    if first == 0 && b.len() <= 1 {
        return "Idle".into();
    }
    if first == 0x02 && b.len() >= 4 {
        return decode_v2(b);
    }
    // v1: byte 0 is the event
    if first == 0x01 {
        return match le_f32(&b[4.min(b.len())..]) {
            Some(db) => format!("{:<14}  {}", "v1.MasterVolume", volume(db)),
            None => format!("{:<14}  (short: {} bytes)", "v1.MasterVolume", b.len()),
        };
    }
    format!("{:<14}  {}", format!("v1?evt=0x{first:02X}"), hex(b))
}

fn volume(db: f32) -> String {
    if db <= -128.0 { "MUTE".into() } else { format!("{db:+7.2} dB") }
}

fn decode_v2(b: &[u8]) -> String {
    let evt = b[1];
    let seq = format!("[{:3}]", b[3]);
    let short = |name: &str| format!("{seq} v2.{name} (short: {} bytes)", b.len());
    match evt {
        0x02 => {
            if b.len() < 12 {
                return short("ParamChanged");
            }
            let off = u16::from_le_bytes([b[4], b[5]]) as usize;
            let size = u16::from_le_bytes([b[6], b[7]]) as usize;
            let payload = &b[12..(12 + size).min(b.len())];
            let (name, value) = param(off, size, payload);
            format!("{seq} [{:<8}] {:<32}  {}", source_label(b[8]), name, value)
        }
        0x03 => format!("{seq} v2.BulkInvalidated            source={}", source_label(*b.get(4).unwrap_or(&0))),
        0x04 => format!("{seq} v2.PresetLoaded                slot={}", b.get(4).unwrap_or(&0)),
        0x05 => format!("{seq} v2.InputFormat                 channels={}", b.get(4).unwrap_or(&0)),
        0x07 => {
            if b.len() < 8 {
                return short("SiggenState");
            }
            let state = ["IDLE", "FADE_IN", "RUN", "GAP", "FADE_OUT"].get(b[4] as usize).map(|s| s.to_string()).unwrap_or(format!("state={}", b[4]));
            let reason = ["-", "HOST", "COMPLETED", "PRESET", "RECONFIG"].get(b[5] as usize).map(|s| s.to_string()).unwrap_or(format!("reason={}", b[5]));
            let ch = if b[7] == 0xFF { "-".to_string() } else { b[7].to_string() };
            format!("{seq} v2.SiggenState                 {state} reason={reason} type={} ch={ch}", b[6])
        }
        0x08 => {
            if b.len() < 8 {
                return short("AdatState");
            }
            format!("{seq} v2.AdatState                   enabled={} active={} pin={}", b[4], b[5], b[6])
        }
        0x09 => {
            if b.len() < 9 {
                return short("I2sSlaveState");
            }
            let state = ["INACTIVE", "ACQUIRING", "RELOCKING", "LOCKED"].get(b[4] as usize).map(|s| s.to_string()).unwrap_or(format!("state={}", b[4]));
            format!("{seq} v2.I2sSlaveState              {state} rate={}", le_u32(b, 5))
        }
        0x0A => {
            if b.len() < 12 {
                return short("IrLearn");
            }
            let proto = ["NONE", "NEC", "RC5", "RC6", "HASH"].get(b[5] as usize).copied().unwrap_or("?");
            if b[4] == 2 {
                format!("{seq} v2.IrLearn                     DONE {proto} code=0x{:08X}", le_u32(b, 8))
            } else {
                format!("{seq} v2.IrLearn                     TIMEOUT")
            }
        }
        0x0B => {
            if b.len() < 10 {
                return short("AdatInputState");
            }
            let state = ["INACTIVE", "ACQUIRING", "SYNCING", "LOCKED", "RELOCKING"].get(b[4] as usize).map(|s| s.to_string()).unwrap_or(format!("state={}", b[4]));
            let mode = if b[9] == 1 { "slave" } else { "master" };
            format!("{seq} v2.AdatInputState             {state} rate={} mode={mode}", le_u32(b, 5))
        }
        0x0C => {
            if b.len() < 9 {
                return short("CsAux");
            }
            let q8 = u16::from_le_bytes([b[6], b[7]]) as f32 / 256.0;
            format!("{seq} v2.CsAux                      slot={} state={} level={q8:.1}% src={}", b[4], b[5], source_label(b[8]))
        }
        0x0D => match crate::rta::RtaConfig::from_notification(b) {
            Some((c, src)) => {
                let tap = if c.tap == crate::rta::RTA_TAP_INPUT { "in" } else { "out" };
                format!(
                    "{seq} v2.RtaConfig                   tap={tap} mask=0x{:04X} points={} avg={}ms decay={} src={}",
                    c.mask, 1u32 << c.fft_order.min(31), c.avg_ms, c.peak_decay_db_s, source_label(src)
                )
            }
            None => short("RtaConfig"),
        },
        0x0E => {
            if b.len() < 8 {
                return short("SpdifFormat");
            }
            let format = ["PCM", "AC-3", "DTS", "OTHER"].get(b[4] as usize).map(|s| s.to_string()).unwrap_or(format!("format={}", b[4]));
            let kind = if b[5] == 0xFF { "-".to_string() } else { b[5].to_string() };
            format!("{seq} v2.SpdifFormat                 {format} type={kind} muted={} flags=0x{:02X}", b[6], b[7])
        }
        0x0F => {
            if b.len() < 40 {
                return short("InputSourceName");
            }
            format!("{seq} v2.InputSourceName             source={} name=\"{}\" src={}", b[4], name(&b[8..40]), source_label(b[5]))
        }
        0x10 => {
            if b.len() < 40 {
                return short("DeviceName");
            }
            format!("{seq} v2.DeviceName                  name=\"{}\" src={}", name(&b[8..40]), source_label(b[5]))
        }
        0x11 => format!("{seq} v2.PinMapChanged               generation={}", if b.len() >= 8 { le_u32(b, 4) } else { 0 }),
        0x12 => format!("{seq} v2.Radio                       {}", hex(&b[4..])),
        0x13 => format!("{seq} v2.BtState                     {}", hex(&b[4..])),
        0x14 => format!("{seq} v2.BtNowPlaying                {}", hex(&b[4..])),
        0x15 => format!("{seq} v2.BtAac                       {}", hex(&b[4..])),
        0x16 => {
            if b.len() < 8 {
                return short("InputSources");
            }
            format!("{seq} v2.InputSources               valid=0x{:04X} selectable=0x{:04X}", read_u16_le(b, 4), read_u16_le(b, 6))
        }
        0x17 => {
            if b.len() < 7 {
                return format!("{seq} v2.Automation (malformed: {} bytes)", b.len());
            }
            // NOTIFY_AUTOMATION_*: counted from 1
            let what = ["started", "tripped", "conditionFalse", "eventEnded", "manualRefused"]
                .get((b[5] as usize).wrapping_sub(1)).map(|s| s.to_string()).unwrap_or(format!("reason {}", b[5]));
            let event = if b[6] == 0xFF { String::new() } else { format!(" event={}", b[6] as u16 + 1) };
            format!("{seq} v2.Automation                 automation={} {what}{event}", b[4] as u16 + 1)
        }
        0x18 => match crate::saving::SaveReading::from_notification(b) {
            Some(s) => {
                let when = if s.seconds == crate::saving::SAVE_AT_SILENCE { "at silence".into() } else { format!("in {} s", s.seconds) };
                format!("{seq} v2.SaveState                  flags=0x{:04X} {when} result={}", s.flags, s.last_result)
            }
            None => format!("{seq} v2.SaveState (malformed: {} bytes)", b.len()),
        },
        _ => format!("{seq} v2?evt=0x{evt:02X}  {}", hex(&b[4..])),
    }
}

/// A stored name: up to the first NUL.
fn name(p: &[u8]) -> String {
    let end = p.iter().position(|&c| c == 0).unwrap_or(p.len());
    String::from_utf8_lossy(&p[..end]).into_owned()
}

fn f(p: &[u8], suffix: &str) -> String {
    match le_f32(p) {
        Some(v) => format!("{v:+.3}{suffix}"),
        None => "(short)".into(),
    }
}
fn flag(p: &[u8]) -> String {
    match p.first() {
        Some(0) => "0 (false)".into(),
        Some(_) => "1 (true)".into(),
        None => "(empty)".into(),
    }
}
fn byte(p: &[u8]) -> String {
    p.first().map(|v| v.to_string()).unwrap_or("(empty)".into())
}
/// A byte that picks one of `names`; an unknown one as "`kind` n".
fn named(p: &[u8], names: &[&str], kind: &str) -> String {
    match p.first() {
        Some(&v) => names.get(v as usize).map_or_else(|| format!("{kind} {v}"), |s| s.to_string()),
        None => "(empty)".into(),
    }
}
fn band(p: &[u8]) -> String {
    if p.len() < 16 {
        return hex(p);
    }
    let fl = |o: usize| f32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]);
    format!("type={}  byp={}  f={:.1} Hz  Q={:.2}  g={:+.2} dB", p[0], p[1], fl(4), fl(8), fl(12))
}

/// A bulk-image offset's field name and its value, formatted by type.
fn param(off: usize, size: usize, p: &[u8]) -> (String, String) {
    let n = |s: &str| s.to_string();
    if off < OFF_BYPASS {
        return (format!("header+0x{off:02X}"), hex(p));
    }
    match off {
        OFF_BYPASS => return (n("bypass.enabled"), flag(p)),
        OFF_LOUDNESS => return (n("loudness.enabled"), flag(p)),
        _ => {}
    }
    match off.wrapping_sub(OFF_LOUDNESS) {
        1 => return (n("loudness.treble_enabled"), flag(p)),
        2 => return (n("loudness.output_mask"), hex(p)),
        4 => return (n("loudness.ref_spl"), f(p, " dB SPL")),
        8 => return (n("loudness.intensity_pct"), f(p, "%")),
        _ => {}
    }
    match off.wrapping_sub(OFF_CROSSFEED) {
        0 => return (n("crossfeed.enabled"), flag(p)),
        1 => return (n("crossfeed.preset"), byte(p)),
        2 => return (n("crossfeed.itd_enabled"), flag(p)),
        4 => return (n("crossfeed.custom_fc"), f(p, " Hz")),
        8 => return (n("crossfeed.custom_feed_db"), f(p, " dB")),
        _ => {}
    }
    if (OFF_DELAYS..OFF_DELAYS + MAX_CHANNELS * 4).contains(&off) && (off - OFF_DELAYS) % 4 == 0 && size == 4 {
        return (format!("delays.delay_ms[{}]", (off - OFF_DELAYS) / 4), f(p, " ms"));
    }
    if (OFF_CROSSPOINTS..OFF_OUTPUTS).contains(&off) {
        let rel = off - OFF_CROSSPOINTS;
        let (input, output, sub) = (rel / 8 / MAX_OUTPUTS, rel / 8 % MAX_OUTPUTS, rel % 8);
        if sub == 0 && size == 8 && p.len() >= 8 {
            let g = f32::from_le_bytes([p[4], p[5], p[6], p[7]]);
            return (format!("crosspoints[{input}][{output}]"), format!("en={} inv={} {g:+6.2} dB", (p[0] != 0) as u8, (p[1] != 0) as u8));
        }
        return (format!("crosspoints[{input}][{output}]+0x{sub:X}"), hex(p));
    }
    if (OFF_OUTPUTS..OFF_DELAYS).contains(&off) {
        let rel = off - OFF_OUTPUTS;
        let (i, sub) = (rel / 12, rel % 12);
        return match sub {
            0 => (format!("outputs[{i}].enabled"), flag(p)),
            1 => (format!("outputs[{i}].mute"), flag(p)),
            4 => (format!("outputs[{i}].gain_db"), f(p, " dB")),
            8 => (format!("outputs[{i}].delay_ms"), f(p, " ms")),
            _ => (format!("outputs[{i}]+0x{sub:X}"), hex(p)),
        };
    }
    if (OFF_WIRING..OFF_WIRING + wiring::SIZE).contains(&off) && size == 1 {
        return wiring_byte(off - OFF_WIRING, p);
    }
    if (OFF_EQ..OFF_CROSSOVER).contains(&off) {
        let rel = off - OFF_EQ;
        let (ch, b, sub) = (rel / 16 / 12, rel / 16 % 12, rel % 16);
        if sub == 0 && size == 16 {
            return (format!("eq[{ch}][{b}]"), band(p));
        }
        return (format!("eq[{ch}][{b}]+0x{sub:X}"), hex(p));
    }
    if (OFF_CHANNEL_NAMES..OFF_LEVELLER).contains(&off) && (off - OFF_CHANNEL_NAMES) % 32 == 0 {
        let end = p.iter().position(|&c| c == 0).unwrap_or(p.len());
        return (format!("channel_names[{}]", (off - OFF_CHANNEL_NAMES) / 32), format!("\"{}\"", String::from_utf8_lossy(&p[..end])));
    }
    match off.wrapping_sub(OFF_LEVELLER) {
        0 => return (n("leveller.enabled"), flag(p)),
        1 => return (n("leveller.speed"), byte(p)),
        2 => return (n("leveller.lookahead"), flag(p)),
        4 => return (n("leveller.amount"), f(p, "%")),
        8 => return (n("leveller.max_gain_db"), f(p, " dB")),
        12 => return (n("leveller.gate_threshold_db"), f(p, " dB")),
        16 => return (n("leveller.detector_mask"), hex(p)),
        17 => return (n("leveller.apply_mask"), hex(p)),
        _ => {}
    }
    if (OFF_PREAMP..OFF_PREAMP + 32).contains(&off) && (off - OFF_PREAMP) % 4 == 0 && size == 4 {
        return (format!("preamp.preamp_db[{}]", (off - OFF_PREAMP) / 4), f(p, " dB"));
    }
    if off == OFF_MASTER_VOLUME && size == 4 {
        return (n("master_volume.master_volume_db"), le_f32(p).map(volume).unwrap_or(hex(p)));
    }
    if off == OFF_INPUT && size == 1 {
        let v = p.first().copied().unwrap_or(0);
        let name = ["USB", "SPDIF", "I2S", "ADAT", "SPDIF2", "SPDIF3", "SPDIF4", "Bluetooth", "AirPlay", "VBAN"]
            .get(v as usize).copied().unwrap_or("?");
        return (n("input.source"), format!("{v} ({name})"));
    }
    if off == OFF_PRESET_OPTIONS && size == 1 {
        return (n("preset.recall"), hex(p));
    }
    match off.wrapping_sub(OFF_LG_SOUND_SYNC) {
        0 if size == 1 => return (n("lg_sound_sync.enabled"), flag(p)),
        1 if size == 1 => return (n("lg_sound_sync.present"), flag(p)),
        2 if size == 1 => {
            let v = p.first().copied().unwrap_or(0xFF);
            return (n("lg_sound_sync.volume"), if v == 0xFF { "-".into() } else { format!("{v} / 100") });
        }
        3 if size == 1 => return (n("lg_sound_sync.muted"), flag(p)),
        _ => {}
    }
    if off == OFF_USER_VOLUME && size == 4 {
        return (n("user_volume.user_volume_db"), le_f32(p).map(volume).unwrap_or(hex(p)));
    }
    if off == OFF_USER_VOLUME + 4 && size == 1 {
        return (n("user_volume.user_mute"), flag(p));
    }
    match off.wrapping_sub(OFF_DAC_HW_MUTE) {
        0 => return (n("dac_mute.enabled"), flag(p)),
        1 => return (n("dac_mute.active_low"), flag(p)),
        2 => return (n("dac_mute.pin"), byte(p)),
        4 if p.len() >= 2 => return (n("dac_mute.hold_ms"), format!("{} ms", u16::from_le_bytes([p[0], p[1]]))),
        6 if p.len() >= 2 => return (n("dac_mute.release_ms"), format!("{} ms", u16::from_le_bytes([p[0], p[1]]))),
        _ => {}
    }
    if (OFF_CROSSOVER..OFF_CHANNEL_NAMES).contains(&off) {
        let rel = off - OFF_CROSSOVER;
        // By output, not by channel
        let (out, b, sub) = (rel / 16 / MAX_XOVER_BANDS, rel / 16 % MAX_XOVER_BANDS, rel % 16);
        if sub == 0 && size == 16 {
            return (format!("xover[{out}][{b}]"), band(p));
        }
        return (format!("xover[{out}][{b}]+0x{sub:X}"), hex(p));
    }
    match off.wrapping_sub(OFF_PSYBASS) {
        0 => return (n("psybass.enabled"), flag(p)),
        2 => return (n("psybass.output_mask"), hex(p)),
        4 => return (n("psybass.cutoff_hz"), f(p, " Hz")),
        8 => return (n("psybass.harmonics_db"), f(p, " dB")),
        12 => return (n("psybass.drive_db"), f(p, " dB")),
        16 => return (n("psybass.character_pct"), f(p, "%")),
        20 => return (n("psybass.original_db"), f(p, " dB")),
        _ => {}
    }
    if (OFF_UPMIX..OFF_LINKS).contains(&off) {
        let (profile, k) = ((off - OFF_UPMIX) / UPMIX_PROFILE_SIZE, (off - OFF_UPMIX) % UPMIX_PROFILE_SIZE);
        let field = |name: &str| format!("upmix.p{profile}.{name}");
        if k >= UPMIX_BASE_SIZE {
            return match k - UPMIX_BASE_SIZE {
                0 => (field("src_a"), hex(p)),
                1 => (field("src_b"), hex(p)),
                2 => (field("active_counts"), hex(p)),
                4 => (field("back_offset_ms"), f(p, " ms")),
                e if e >= 8 => (field(&format!("route[{}]+{}", (e - 8) / 4, (e - 8) % 4)), hex(p)),
                e => (field(&format!("ext+{e}")), hex(p)),
            };
        }
        return match k {
            // Three bytes, presence in 0.5 dB steps, then ten floats
            0 if size == 1 => (field("enabled"), flag(p)),
            1 => (field("center_mode"), byte(p)),
            2 => (field("surround_mode"), byte(p)),
            3 => (field("presence_q1"), p.first().map(|&v| format!("{:+.1} dB", (v as i8) as f32 * 0.5)).unwrap_or_default()),
            _ if k >= 4 && size == 4 && (k - 4) % 4 == 0 && (k - 4) / 4 < UPMIX_FLOAT_FIELDS.len() => {
                let (name, unit) = UPMIX_FLOAT_FIELDS[(k - 4) / 4];
                (field(name), f(p, unit))
            }
            _ => (field(&format!("base+{k}")), hex(p)),
        };
    }
    match off.wrapping_sub(OFF_SUBHARM) {
        0 => return (n("subharm.enabled"), flag(p)),
        2 => return (n("subharm.output_mask"), hex(p)),
        4 => return (n("subharm.low_db"), f(p, " dB")),
        8 => return (n("subharm.high_db"), f(p, " dB")),
        12 => return (n("subharm.boost_db"), f(p, " dB")),
        16 => return (n("subharm.top_db"), f(p, " dB")),
        20 => return (n("subharm.select_depth"), f(p, "%")),
        24 => return (n("subharm.select_hold_ms"), f(p, " ms")),
        28 => return (n("subharm.ceiling_db"), f(p, " dBFS")),
        32 => return (n("subharm.select_mode"), hex(p)),
        33 => return (n("subharm.link_pairs"), flag(p)),
        _ => {}
    }
    match off.wrapping_sub(OFF_TUBE) {
        0 => return (n("tube.enabled"), flag(p)),
        1 => return (n("tube.tube_type"), named(p, crate::cs::catalog::TUBE_NAMES, "Type")),
        2 => return (n("tube.rectifier"), named(p, &["Solid state", "GZ34 / 5AR4", "5U4", "5Y3"], "Rectifier")),
        3 => return (n("tube.xfmr_enabled"), flag(p)),
        4 => return (n("tube.output_mask"), hex(p)),
        8 => return (n("tube.drive_db"), f(p, " dB")),
        12 => return (n("tube.bias_pct"), f(p, "%")),
        16 => return (n("tube.asym_db"), f(p, " dB")),
        20 => return (n("tube.hardness_pct"), f(p, "%")),
        24 => return (n("tube.sag_pct"), f(p, "%")),
        28 => return (n("tube.xfmr_damping"), f(p, "")),
        32 => return (n("tube.xfmr_res_hz"), f(p, " Hz")),
        36 => return (n("tube.mix_pct"), f(p, "%")),
        40 => return (n("tube.trim_db"), f(p, " dB")),
        _ => {}
    }
    match off.wrapping_sub(OFF_SPATIAL) {
        0 => return (n("spatial.enabled"), flag(p)),
        1 => return (n("spatial.mode"), if p.first() == Some(&1) { "XTC".into() } else { "width".into() }),
        2 => return (n("spatial.pair_mask"), hex(p)),
        k @ (4 | 8 | 12 | 16 | 20 | 24 | 28) => {
            let (name, unit) = [("width_pct", "%"), ("bass_width_pct", "%"), ("shelf_hz", " Hz"), ("span_deg", "°"),
                                ("atten_db", " dB"), ("mid_pct", "%"), ("trim_db", " dB")][(k - 4) / 4];
            return (format!("spatial.{name}"), f(p, unit));
        }
        _ => {}
    }
    let label = |names: &[&str]| p.first().map(|&v| names.get(v as usize).map_or(v.to_string(), |s| s.to_string())).unwrap_or_default();
    match off.wrapping_sub(OFF_DECODE) {
        0 => return (n("decode.enabled"), flag(p)),
        1 => return (n("decode.drc_mode"), label(&["off", "full", "half"])),
        2 => return (n("decode.dialnorm_mode"), label(&["ignore", "apply"])),
        _ => {}
    }
    match off.wrapping_sub(OFF_TONE) {
        0 => return (n("tone.enabled"), flag(p)),
        1 => return (n("tone.mode"), label(&["Standard", "Quad 33", "Quad 34"])),
        2 => return (n("tone.output_mask"), hex(p)),
        4 => return (n("tone.bass_db"), f(p, " dB")),
        8 => return (n("tone.treble_db"), f(p, " dB")),
        12 => return (n("tone.tilt_db"), f(p, " dB")),
        _ => {}
    }
    if (OFF_LINKS..OFF_TONE).contains(&off) && size == LINK_RECORD_SIZE && p.len() >= LINK_RECORD_SIZE {
        let l = ChannelLink::parse(p);
        let channels: Vec<String> = l.members().map(|c| (c + 1).to_string()).collect();
        let value = if l.is_active() { format!("channels {} settings 0x{:x}", channels.join(", "), l.settings) } else { "empty".into() };
        return (format!("links[{}]", (off - OFF_LINKS) / LINK_RECORD_SIZE), value);
    }
    if (OFF_LIMITER..OFF_DECODE).contains(&off) {
        let rel = off - OFF_LIMITER;
        let o = rel / 12;
        return match rel % 12 {
            0 => (format!("limiter[{o}].enabled"), flag(p)),
            1 => (format!("limiter[{o}].link_group"), p.first().map(|&v| if v == 0 { "off".into() } else { format!("group {v}") }).unwrap_or_default()),
            4 => (format!("limiter[{o}].threshold_db"), f(p, " dBFS")),
            8 => (format!("limiter[{o}].release_ms"), f(p, " ms")),
            s => (format!("limiter[{o}]+0x{s:X}"), hex(p)),
        };
    }
    (format!("offset=0x{off:04X} size={size}"), hex(p))
}

/// One byte of the wiring record.
fn wiring_byte(at: usize, p: &[u8]) -> (String, String) {
    use wiring::*;
    let v = p.first().copied().unwrap_or(0);
    let array = |start: usize, name: &str| format!("wiring.{name}[{}]", at - start);
    let pin = |unset: u8| if v == unset { "unset".to_string() } else { format!("GPIO {v}") };
    let clock = if v == 1 { "slave" } else { "master" }.to_string();
    let (name, value) = match at {
        _ if at < OUTPUT_TYPES => return (array(OUTPUT_PINS, "output_pins"), v.to_string()),
        _ if at < BCK_PIN => {
            let kind = match v { 1 => "I2S", 2 => "PWM", _ => "SPDIF" };
            return (array(OUTPUT_TYPES, "output_types"), format!("{v} ({kind})"));
        }
        _ if (I2S_RX_PIN_EXT..I2S_RX_PIN_EXT + 3).contains(&at) => return (array(I2S_RX_PIN_EXT, "i2s_rx_pin_ext"), v.to_string()),
        _ if (SPDIF_RX_PIN_EXT..SPDIF_RX_PIN_EXT + 2).contains(&at) => return (array(SPDIF_RX_PIN_EXT, "spdif_rx_pin_ext"), v.to_string()),
        _ if (OUTPUT_PINS_R..OUTPUT_PINS_R + 4).contains(&at) => return (array(OUTPUT_PINS_R, "output_pins_r"), v.to_string()),
        _ if (PWM_LEVELS..PWM_LEVELS + 4).contains(&at) => {
            let level = ["Low", "Medium", "High"].get(v as usize).map(|l| format!("{v} ({l})")).unwrap_or(v.to_string());
            return (array(PWM_LEVELS, "output_pwm_levels"), level);
        }
        BCK_PIN => ("i2s_bck_pin", pin(0)),
        MCK_PIN => ("i2s_mck_pin", pin(0)),
        MCK_ENABLED => ("i2s_mck_enabled", flag(p)),
        MCK_MULTIPLIER => ("i2s_mck_multiplier", if v == 1 { "256x" } else { "128x" }.into()),
        SPDIF_RX_PIN => ("spdif_rx_pin", pin(0)),
        I2S_RX_PIN => ("i2s_rx_pin", pin(0)),
        I2S_RATE_P1 => ("i2s_input_rate", ["unset", "44100 Hz", "48000 Hz", "96000 Hz"].get(v as usize).copied().unwrap_or("?").into()),
        I2S_CHANNELS => ("i2s_input_channels", v.to_string()),
        ADAT_OUT_ENABLED => ("adat_enabled", flag(p)),
        ADAT_OUT_PIN => ("adat_pin", pin(0)),
        INPUT_BLOCKS => ("input_blocks", format!("S/PDIF {} x{}, I2S {}", if v & BLOCK_SPDIF_ON != 0 { "on" } else { "off" },
                                                 (v & 3) + 1, if v & BLOCK_I2S_ON != 0 { "on" } else { "off" })),
        I2S_CLOCK_MODE => ("i2s_clock_mode", clock),
        CLOCK_PIN_MODE => ("i2s_clock_pin_mode", if v == 1 { "split" } else { "unified" }.into()),
        BCK_PIN_SLAVE => ("i2s_bck_pin_slave", pin(0)),
        ADAT_IN_PIN => ("adat_input_pin", pin(0xFF)),
        ADAT_IN_ENABLED => ("adat_input_enabled", flag(p)),
        ADAT_IN_CLOCK_MODE => ("adat_input_clock_mode", clock),
        OUTPUT_BLOCK => ("output_block", format!("outputs {} x{}", if v & OUTPUT_BLOCK_OFF != 0 { "off" } else { "on" },
                                                 if v & OUTPUT_BLOCK_COUNT == 0 { 4 } else { v & OUTPUT_BLOCK_COUNT })),
        _ => ("spdif_rx_pin4", pin(0)),
    };
    (format!("wiring.{name}"), value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn param_packet(off: u16, src: u8, payload: &[u8]) -> Vec<u8> {
        let mut b = vec![2, 2, 0, 7];
        b.extend_from_slice(&off.to_le_bytes());
        b.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        b.extend_from_slice(&[src, 0, 0, 0]);
        b.extend_from_slice(payload);
        b
    }

    #[test]
    fn param_changes_are_named() {
        let line = decode(&param_packet(OFF_MASTER_VOLUME as u16, 7, &(-12.5f32).to_le_bytes()));
        assert!(line.starts_with("[  7] [UAC1    ] master_volume.master_volume_db"), "{line}");
        assert!(line.ends_with(" -12.50 dB"), "{line}");
        let gain = decode(&param_packet((OFF_OUTPUTS + 12 * 2 + 4) as u16, 1, &3.0f32.to_le_bytes()));
        assert!(gain.contains("outputs[2].gain_db") && gain.ends_with("+3.000 dB"), "{gain}");
        let mut band = [0u8; 16];
        band[0] = 1;
        band[4..8].copy_from_slice(&1000.0f32.to_le_bytes());
        band[8..12].copy_from_slice(&0.7f32.to_le_bytes());
        band[12..16].copy_from_slice(&(-3.0f32).to_le_bytes());
        let eq = decode(&param_packet((OFF_EQ + (12 * 3 + 2) * 16) as u16, 5, &band));
        assert!(eq.contains("eq[3][2]") && eq.contains("f=1000.0 Hz") && eq.contains("g=-3.00 dB"), "{eq}");
    }

    #[test]
    fn names_formats_and_rta_config_are_decoded() {
        let mut p = vec![2, 0x0F, 0, 1, 3, 1, 0, 0];
        p.extend_from_slice(b"TV\0junk");
        p.resize(40, 0);
        assert!(decode(&p).ends_with("v2.InputSourceName             source=3 name=\"TV\" src=HOST"), "{}", decode(&p));
        p[1] = 0x10;
        assert!(decode(&p).ends_with("name=\"TV\" src=HOST"));
        assert!(decode(&p[..20]).contains("short: 20 bytes"));
        assert!(decode(&[2, 0x0E, 0, 1, 1, 0xFF, 0, 0x81]).ends_with("AC-3 type=- muted=0 flags=0x81"));
        let mut r = vec![2, 0x0D, 0, 1];
        let c = crate::rta::RtaConfig { tap: 1, mask: 0x0003, fft_order: 10, avg_ms: 300, peak_decay_db_s: 12 };
        r.extend_from_slice(&c.encode());
        r.push(1);
        assert!(decode(&r).ends_with("tap=out mask=0x0003 points=1024 avg=300ms decay=12 src=HOST"), "{}", decode(&r));
    }

    #[test]
    fn events_and_fallbacks() {
        assert_eq!(decode(&[0]), "Idle");
        assert!(decode(&[2, 7, 0, 9, 2, 0, 4, 0xFF]).contains("v2.SiggenState                 RUN reason=- type=4 ch=-"));
        assert!(decode(&[2, 4, 0, 1, 3, 0, 0, 0]).ends_with("slot=3"));
        assert!(decode(&[2, 0x0E, 0, 1, 0xAB]).contains("v2.SpdifFormat"));
        assert!(decode(&[2, 0x1F, 0, 1, 0xAB]).contains("v2?evt=0x1F  AB"));
        let v1 = decode(&[1, 0, 0, 0, 0, 0, 0x20, 0xC1]);
        assert!(v1.starts_with("v1.MasterVolume") && v1.ends_with("-10.00 dB"), "{v1}");
    }

    /// V42: crossovers by output, the wiring record, tone, links, and the
    /// events of 1.1.7 beta 4.
    #[test]
    fn new_sections_and_events_are_named() {
        let line = |off: usize, v: &[u8]| decode(&param_packet(off as u16, 12, v));
        let xover = line(OFF_CROSSOVER + (3 * MAX_XOVER_BANDS + 1) * 16, &[0u8; 16]);
        assert!(xover.contains("[AUTOMATION] xover[3][1]"), "{xover}");
        assert!(line(OFF_LOUDNESS + 1, &[1]).contains("loudness.treble_enabled"));
        assert!(line(OFF_TONE + 1, &[2]).ends_with("Quad 34"));
        assert!(line(OFF_TUBE + 1, &[1]).ends_with("12AX7 / ECC83"));
        assert!(line(OFF_TUBE + 1, &[99]).ends_with("Type 99"));
        assert!(line(OFF_TUBE + 2, &[2]).ends_with("5U4"));
        assert!(line(OFF_SPATIAL + 1, &[1]).ends_with("XTC"));
        assert!(line(OFF_SPATIAL + 1, &[0]).ends_with("width"));
        assert!(line(OFF_SPATIAL + 16, &30.0f32.to_le_bytes()).ends_with("+30.000°"));
        assert!(line(OFF_WIRING + wiring::OUTPUT_BLOCK, &[0x82]).ends_with("outputs off x2"));
        assert!(line(OFF_WIRING + wiring::OUTPUT_TYPES + 1, &[2]).contains("wiring.output_types[1]"));
        let link = ChannelLink { channels: 0b11, settings: 5, ..Default::default() };
        assert!(line(OFF_LINKS + LINK_RECORD_SIZE, &link.record()).ends_with("channels 1, 2 settings 0x5"));
        assert!(line(OFF_UPMIX + UPMIX_PROFILE_SIZE + 4, &50.0f32.to_le_bytes()).contains("upmix.p1.strength_pct"));

        assert!(decode(&[2, 0x16, 0, 1, 0xFF, 3, 1, 0]).ends_with("valid=0x03FF selectable=0x0001"));
        // The firmware's outcomes (notify.h NOTIFY_AUTOMATION_*) start at 1
        for (code, what) in [(0, "reason 0"), (1, "started"), (2, "tripped"), (3, "conditionFalse"),
                             (4, "eventEnded"), (5, "manualRefused"), (6, "reason 6")] {
            let l = decode(&[2, 0x17, 0, 1, 2, code, 0xFF, 0]);
            assert!(l.ends_with(&format!("automation=3 {what}")), "{l}");
        }
        assert!(decode(&[2, 0x17, 0, 1, 2, 1, 0, 0]).ends_with("automation=3 started event=1"));
        assert!(decode(&[2, 0x18, 0, 1, 3, 0, 5, 0]).ends_with("flags=0x0003 in 5 s result=0"));
        assert!(decode(&[2, 0x18, 0, 1]).ends_with("v2.SaveState (malformed: 4 bytes)"));
    }
}
