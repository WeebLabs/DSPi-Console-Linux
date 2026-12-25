//! Unsaved-changes tracking, as on macOS: a copy of the state taken when it
//! last matched the active preset (the device says when, STORE.SAVE_STATE),
//! and a readable list of what differs since. Only what a preset stores is
//! listed: its sound, its options, and with the option for it its wiring.

use crate::tone_response::bass_name;
use crate::protocol::*;
use crate::state::DspState;
use crate::types::*;
use crate::DspiCore;

fn db(v: f32) -> String {
    format!("{v:.1} dB")
}

/// Whole numbers without decimals, others with one
fn val(v: f32) -> String {
    if v == v.round() && v.abs() < 100000.0 { format!("{v:.0}") } else { format!("{v:.1}") }
}

/// A delay to its stored 0.0001 ms, without trailing zeros ("1", "1.25")
fn ms(v: f32) -> String {
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn on(b: bool) -> &'static str {
    if b { "enabled" } else { "disabled" }
}

pub(crate) fn channel_label(s: &DspState, wire: usize) -> String {
    let name = name_from_bytes(&s.channel_names[wire]);
    if !name.is_empty() {
        return name;
    }
    let ins = s.num_input_channels as usize;
    if wire < ins {
        return match wire { 0 => "USB L".into(), 1 => "USB R".into(), n => format!("Input {}", n + 1) };
    }
    format!("Output {}", wire - ins + 1)
}

/// The name the firmware gives output `i` for its slot's type
/// (`get_default_channel_name`).
fn default_output_name(s: &DspState, i: usize) -> String {
    let kind = match s.output_types.get(i / 2) { Some(1) => "I2S", Some(2) => "PWM", _ => "SPDIF" };
    format!("{kind} {} {}", i / 2 + 1, if i % 2 == 0 { "L" } else { "R" })
}

fn same_filter(a: &FilterParams, b: &FilterParams) -> bool {
    // A Linkwitz Transform's target Q counts; for every other type it's ignored
    let qp = |f: &FilterParams| if f.filter_type == FILTER_LINKWITZ_TRANSFORM { f.qp } else { 0.0 };
    a.filter_type == b.filter_type && a.bypass == b.bypass && a.freq == b.freq && a.q == b.q
        && a.gain == b.gain && qp(a) == qp(b)
}

const UPMIX_GEN_NAMES: [&str; 7] = ["Front A", "Front B", "Centre", "Side A", "Side B", "Back A", "Back B"];

fn upmix_counts_text(m: u8) -> String {
    let s: Vec<String> = (0..4).filter(|k| m & (1 << k) != 0).map(|k| format!("{}", 2 * (k + 1))).collect();
    if s.is_empty() { "none".into() } else { s.join("/") + " ch" }
}

fn upmix_profile_changes(o: &crate::upmix::UpmixProfile, n: &crate::upmix::UpmixProfile) -> Vec<String> {
    let mut out = Vec::new();
    if o == n {
        return out;
    }
    let name = |names: &[&str], v: f32| names.get(v as usize).map_or(format!("{}", v as i32), |s| s.to_string());
    let centre = ["Sinner", "Logician", "Off"];
    let surround = ["Off", "Sinner", "Logician"];
    let (ob, nb) = (&o.base, &n.base);
    if ob[0] != nb[0] {
        out.push(if nb[0] != 0.0 { "enabled".into() } else { "disabled".into() });
    }
    if ob[1] != nb[1] {
        out.push(format!("centre mode {} → {}", name(&centre, ob[1]), name(&centre, nb[1])));
    }
    if ob[2] != nb[2] {
        out.push(format!("surround mode {} → {}", name(&surround, ob[2]), name(&surround, nb[2])));
    }
    let floats: [(&str, f32, f32, &str); 12] = [
        ("centre strength", ob[3], nb[3], "%"), ("centre width", ob[4], nb[4], "%"),
        ("correlation threshold", ob[5], nb[5], "%"), ("centre attack", ob[6], nb[6], " ms"),
        ("centre release", ob[7], nb[7], " ms"), ("detector HPF", ob[8], nb[8], " Hz"),
        ("surround delay", ob[9], nb[9], " ms"), ("surround HPF", ob[10], nb[10], " Hz"),
        ("surround LPF", ob[11], nb[11], " Hz"), ("decorrelation", ob[12], nb[12], "%"),
        ("centre presence", ob[13], nb[13], " dB"), ("back offset", o.back_offset_ms, n.back_offset_ms, " ms"),
    ];
    for (label, a, b, unit) in floats {
        if a != b {
            out.push(format!("{label} {}{unit} → {}{unit}", val(a), val(b)));
        }
    }
    if o.src_a != n.src_a || o.src_b != n.src_b {
        out.push(format!("sources {}/{} → {}/{}", o.src_a + 1, o.src_b + 1, n.src_a + 1, n.src_b + 1));
    }
    if o.active_counts != n.active_counts {
        out.push(format!("input counts {} → {}", upmix_counts_text(o.active_counts), upmix_counts_text(n.active_counts)));
    }
    for g in 0..UPMIX_GEN_NAMES.len() {
        if o.routes[g] != n.routes[g] {
            out.push(format!("{} routing changed", UPMIX_GEN_NAMES[g]));
        }
    }
    out
}

fn spatial_changes(o: &DspState, n: &DspState) -> Vec<String> {
    let mut out = Vec::new();
    let modes = ["Width", "Crosstalk Cancellation"];
    let mode = |m: u8| modes[(m as usize).min(1)];
    if o.spatial_enabled != n.spatial_enabled {
        out.push(format!("Stereo Spatializer: {}", on(n.spatial_enabled)));
    }
    if o.spatial_mode != n.spatial_mode {
        out.push(format!("Spatializer mode: {} → {}", mode(o.spatial_mode), mode(n.spatial_mode)));
    }
    if o.spatial_pair_mask != n.spatial_pair_mask {
        out.push("Spatializer output pairs changed".into());
    }
    let labels = [("width", "%"), ("bass width", "%"), ("shelf", " Hz"), ("speaker span", "°"), ("attenuation", " dB"),
                  ("mid amount", "%"), ("trim", " dB")];
    for (k, (label, unit)) in labels.iter().enumerate() {
        let (a, b) = (o.spatial[k], n.spatial[k]);
        if a != b {
            out.push(format!("Spatializer {label}: {}{unit} → {}{unit}", val(a), val(b)));
        }
    }
    out
}

/// What differs between the baseline `o` and the live state `n`, worded as
/// the macOS Console words it.
pub fn diff(o: &DspState, n: &DspState) -> Vec<String> {
    let mut c = Vec::new();
    let ins = n.num_input_channels as usize;
    let outs = n.num_output_channels as usize;
    let labels = ["L", "R", "FC", "LFE", "BL", "BR", "SL", "SR"];

    if o.links != n.links {
        c.push("Channel links changed".into());
    }

    // Global
    for i in 0..ins.min(MAX_INPUTS) {
        if o.input_preamp_db[i] != n.input_preamp_db[i] {
            let l = labels.get(i).map(|s| s.to_string()).unwrap_or(format!("In {}", i + 1));
            c.push(format!("Preamp {l}: {} → {}", db(o.input_preamp_db[i]), db(n.input_preamp_db[i])));
        }
    }
    if o.bypass != n.bypass {
        c.push(format!("Master EQ bypass: {} → {}", if o.bypass { "on" } else { "off" }, if n.bypass { "on" } else { "off" }));
    }

    // Loudness
    if o.loudness_enabled != n.loudness_enabled { c.push(format!("Loudness: {}", on(n.loudness_enabled))); }
    if o.loudness_output_mask != n.loudness_output_mask {
        c.push(format!("Loudness outputs: 0x{:04X} → 0x{:04X}", o.loudness_output_mask, n.loudness_output_mask));
    }
    if o.loudness_ref_spl != n.loudness_ref_spl {
        c.push(format!("Loudness ref SPL: {} → {}", val(o.loudness_ref_spl), val(n.loudness_ref_spl)));
    }
    if o.loudness_treble != n.loudness_treble {
        let t = |b: bool| if b { "On" } else { "Off" };
        c.push(format!("Loudness treble: {} → {}", t(o.loudness_treble), t(n.loudness_treble)));
    }
    if o.loudness_intensity != n.loudness_intensity {
        c.push(format!("Loudness intensity: {}% → {}%", val(o.loudness_intensity), val(n.loudness_intensity)));
    }

    // Tone
    if o.tone_enabled != n.tone_enabled { c.push(format!("Tone: {}", on(n.tone_enabled))); }
    if o.tone_mode != n.tone_mode {
        let mode = |m: u8| ["Standard", "Quad 33", "Quad 34"][m.min(2) as usize];
        c.push(format!("Tone mode: {} → {}", mode(o.tone_mode), mode(n.tone_mode)));
    }
    if o.tone_output_mask != n.tone_output_mask {
        c.push(format!("Tone outputs: 0x{:04X} → 0x{:04X}", o.tone_output_mask, n.tone_output_mask));
    }
    let positions = o.tone_mode == TONE_MODE_QUAD34 && n.tone_mode == TONE_MODE_QUAD34;
    for (label, a, b) in [("bass", o.tone_bass_db, n.tone_bass_db), ("treble", o.tone_treble_db, n.tone_treble_db),
                          ("tilt", o.tone_tilt_db, n.tone_tilt_db)] {
        if a != b {
            let show = if positions && label == "bass" { bass_name } else { db };
            c.push(format!("Tone {label}: {} → {}", show(a), show(b)));
        }
    }

    // Crossfeed
    if o.crossfeed_enabled != n.crossfeed_enabled { c.push(format!("Crossfeed: {}", on(n.crossfeed_enabled))); }
    if o.crossfeed_preset != n.crossfeed_preset {
        c.push(format!("Crossfeed preset: {} → {}", o.crossfeed_preset, n.crossfeed_preset));
    }
    if o.crossfeed_freq != n.crossfeed_freq {
        c.push(format!("Crossfeed frequency: {} → {} Hz", val(o.crossfeed_freq), val(n.crossfeed_freq)));
    }
    if o.crossfeed_feed != n.crossfeed_feed {
        c.push(format!("Crossfeed feed: {} → {}", val(o.crossfeed_feed), val(n.crossfeed_feed)));
    }
    if o.crossfeed_itd != n.crossfeed_itd { c.push(format!("Crossfeed ITD: {}", on(n.crossfeed_itd))); }
    if o.crossfeed_output_pair_mask != n.crossfeed_output_pair_mask {
        c.push(format!("Crossfeed output pairs: 0x{:02X} → 0x{:02X}", o.crossfeed_output_pair_mask, n.crossfeed_output_pair_mask));
    }

    // Psychoacoustic bass
    if o.psybass_enabled != n.psybass_enabled { c.push(format!("Psychoacoustic Bass: {}", on(n.psybass_enabled))); }
    if o.psybass_output_mask != n.psybass_output_mask {
        c.push(format!("Psybass outputs: 0x{:04X} → 0x{:04X}", o.psybass_output_mask, n.psybass_output_mask));
    }
    for (name, a, b, unit) in [
        ("Psybass cutoff", o.psybass_cutoff_hz, n.psybass_cutoff_hz, " Hz"),
        ("Psybass harmonics", o.psybass_harmonics_db, n.psybass_harmonics_db, " dB"),
        ("Psybass drive", o.psybass_drive_db, n.psybass_drive_db, " dB"),
        ("Psybass character", o.psybass_character_pct, n.psybass_character_pct, "%"),
        ("Psybass original bass", o.psybass_original_db, n.psybass_original_db, " dB"),
    ] {
        if a != b { c.push(format!("{name}: {}{unit} → {}{unit}", val(a), val(b))); }
    }

    // Subharmonic synthesizer
    let sh = |i: u8| (o.subharm[i as usize], n.subharm[i as usize]);
    let (a, b) = sh(SUBHARM_PARAM_ENABLED);
    if a != b { c.push(format!("Subharmonic Synthesizer: {}", on(b != 0.0))); }
    let (a, b) = sh(SUBHARM_PARAM_MASK);
    if a != b { c.push(format!("Subharm outputs: 0x{:04X} → 0x{:04X}", a as u32, b as u32)); }
    let level = |v: f32| if v <= -30.0 { "off".to_string() } else { format!("{} dB", val(v)) };
    for (name, i) in [("Subharm 24-36 Hz", SUBHARM_PARAM_LOW), ("Subharm 36-56 Hz", SUBHARM_PARAM_HIGH),
                      ("Subharm 56-80 Hz", SUBHARM_PARAM_TOP)] {
        let (a, b) = sh(i);
        if a != b { c.push(format!("{name}: {} → {}", level(a), level(b))); }
    }
    let select = |v: f32| match v as i32 { 1 => "percussive", 2 => "sustained", _ => "all material" };
    let (a, b) = sh(SUBHARM_PARAM_SELECT);
    if a != b { c.push(format!("Subharm selectivity: {} → {}", select(a), select(b))); }
    let (a, b) = sh(SUBHARM_PARAM_DEPTH);
    if a != b { c.push(format!("Subharm selectivity depth: {}% → {}%", val(a), val(b))); }
    let (a, b) = sh(SUBHARM_PARAM_HOLD);
    if a != b { c.push(format!("Subharm selectivity hold: {} ms → {} ms", val(a), val(b))); }
    let ceiling = |v: f32| if v >= 0.0 { "off".to_string() } else { format!("{} dBFS", val(v)) };
    let (a, b) = sh(SUBHARM_PARAM_CEILING);
    if a != b { c.push(format!("Subharm sub ceiling: {} → {}", ceiling(a), ceiling(b))); }
    let (a, b) = sh(SUBHARM_PARAM_LINK);
    if a != b { c.push(format!("Subharm pair link: {}", if b != 0.0 { "linked" } else { "independent" })); }
    let (a, b) = sh(SUBHARM_PARAM_BOOST);
    if a != b { c.push(format!("Subharm LF boost: {} dB → {} dB", val(a), val(b))); }
    // Solo is for listening, not part of the sound: not a preset change (as on macOS)

    // Tube modeller
    let tb = |i: u8| (o.tube[i as usize], n.tube[i as usize]);
    let (a, b) = tb(TUBE_PARAM_ENABLED);
    if a != b { c.push(format!("Tube Modeller: {}", on(b != 0.0))); }
    let (a, b) = tb(TUBE_PARAM_MASK);
    if a != b { c.push(format!("Tube outputs: 0x{:04X} → 0x{:04X}", a as u32, b as u32)); }
    let tube_names = ["Custom", "12AX7", "5751", "12AT7", "12AY7", "12AU7", "6SN7", "6SL7", "6DJ8", "EF86", "6SJ7",
                      "EL84", "EL34", "6L6", "6V6", "KT88", "300B"];
    let tube = |v: f32| tube_names.get(v as usize).copied().unwrap_or("Custom");
    let (a, b) = tb(TUBE_PARAM_TYPE);
    if a != b { c.push(format!("Tube type: {} → {}", tube(a), tube(b))); }
    for (name, i, unit) in [("Tube drive", TUBE_PARAM_DRIVE, " dB"), ("Tube bias", TUBE_PARAM_BIAS, "%"),
                            ("Tube asymmetry", TUBE_PARAM_ASYM, " dB"), ("Tube knee hardness", TUBE_PARAM_HARDNESS, "%"),
                            ("Tube sag", TUBE_PARAM_SAG, "%")] {
        let (a, b) = tb(i);
        if a != b { c.push(format!("{name}: {}{unit} → {}{unit}", val(a), val(b))); }
    }
    let rect = |v: f32| match v as i32 { 0 => "Solid state", 2 => "Tube (slow)", 3 => "Tube (heavy)", _ => "Tube" };
    let (a, b) = tb(TUBE_PARAM_RECTIFIER);
    if a != b { c.push(format!("Tube rectifier: {} → {}", rect(a), rect(b))); }
    let (a, b) = tb(TUBE_PARAM_XFMR);
    if a != b { c.push(format!("Tube output stage: {}", on(b != 0.0))); }
    for (name, i, unit) in [("Tube damping factor", TUBE_PARAM_DAMPING, ""), ("Tube speaker resonance", TUBE_PARAM_RESONANCE, " Hz"),
                            ("Tube mix", TUBE_PARAM_MIX, "%"), ("Tube output trim", TUBE_PARAM_TRIM, " dB")] {
        let (a, b) = tb(i);
        if a != b {
            let sep = if unit == "%" { "%" } else { "" };
            let unit = if unit == "%" { "" } else { unit };
            c.push(format!("{name}: {}{sep}{unit} → {}{sep}{unit}", val(a), val(b)));
        }
    }

    // Stereo upmixer, both profiles; then the spatializer (macOS
    // `upmixProfileChanges`, `spatialChanges`)
    let (po, pn) = (crate::upmix::profiles(o), crate::upmix::profiles(n));
    for p in 0..po.len() {
        for d in upmix_profile_changes(&po[p], &pn[p]) {
            c.push(format!("Upmixer profile {}: {d}", p + 1));
        }
    }
    c.extend(spatial_changes(o, n));

    // Volume leveller
    if o.leveller_enabled != n.leveller_enabled { c.push(format!("Volume Leveller: {}", on(n.leveller_enabled))); }
    if o.leveller_amount != n.leveller_amount {
        c.push(format!("Leveller amount: {}% → {}%", val(o.leveller_amount), val(n.leveller_amount)));
    }
    if o.leveller_speed != n.leveller_speed {
        let sp = |v: u8| ["Slow", "Medium", "Fast"].get(v as usize).copied().unwrap_or("Medium");
        c.push(format!("Leveller speed: {} → {}", sp(o.leveller_speed), sp(n.leveller_speed)));
    }
    if o.leveller_max_gain_db != n.leveller_max_gain_db {
        c.push(format!("Leveller max gain: {} dB → {} dB", val(o.leveller_max_gain_db), val(n.leveller_max_gain_db)));
    }
    if o.leveller_lookahead != n.leveller_lookahead { c.push(format!("Leveller lookahead: {}", on(n.leveller_lookahead))); }
    if o.leveller_gate_db != n.leveller_gate_db {
        c.push(format!("Leveller gate: {} dB → {} dB", val(o.leveller_gate_db), val(n.leveller_gate_db)));
    }
    if o.leveller_detector_mask != n.leveller_detector_mask { c.push("Leveller detector channels changed".into()); }
    if o.leveller_apply_mask != n.leveller_apply_mask { c.push("Leveller apply channels changed".into()); }

    // Input channel delays (outputs have their own below)
    for w in 0..ins.min(MAX_CHANNELS) {
        if o.channel_delays[w] != n.channel_delays[w] {
            c.push(format!("{} delay: {} ms → {} ms", channel_label(n, w), ms(o.channel_delays[w]), ms(n.channel_delays[w])));
        }
    }

    // Matrix crosspoints
    let mut points = 0;
    for i in 0..ins.min(MAX_INPUTS) {
        for j in 0..outs.min(MAX_OUTPUTS) {
            if o.matrix_routing[i][j] != n.matrix_routing[i][j] || o.matrix_gain[i][j] != n.matrix_gain[i][j]
                || o.matrix_invert[i][j] != n.matrix_invert[i][j] {
                points += 1;
            }
        }
    }
    if points > 0 { c.push(format!("{points} crosspoint{} changed", if points == 1 { "" } else { "s" })); }

    // Outputs
    for i in 0..outs.min(MAX_OUTPUTS) {
        let name = channel_label(n, ins + i);
        if o.output_enabled[i] != n.output_enabled[i] { c.push(format!("{name} {}", on(n.output_enabled[i]))); }
        if o.output_muted[i] != n.output_muted[i] {
            c.push(format!("{name} {}", if n.output_muted[i] { "muted" } else { "unmuted" }));
        }
        if o.output_gain_db[i] != n.output_gain_db[i] {
            c.push(format!("{name} gain: {} → {}", db(o.output_gain_db[i]), db(n.output_gain_db[i])));
        }
        if o.output_delay_ms[i] != n.output_delay_ms[i] {
            c.push(format!("{name} delay: {} ms → {} ms", ms(o.output_delay_ms[i]), ms(n.output_delay_ms[i])));
        }
    }

    // EQ and crossover bands
    for w in 0..(ins + outs).min(MAX_CHANNELS) {
        let changed = (0..BANDS_PER_CHANNEL).filter(|&b| !same_filter(&o.filters[w][b], &n.filters[w][b])).count();
        if changed > 0 {
            c.push(format!("{changed} band{} changed on {}", if changed == 1 { "" } else { "s" }, channel_label(n, w)));
        }
    }
    for w in ins..(ins + outs).min(MAX_CHANNELS) {
        let changed = (0..MAX_XOVER_BANDS).filter(|&b| !same_filter(&o.xover[w][b], &n.xover[w][b])).count();
        if changed > 0 {
            c.push(format!("{changed} crossover band{} changed on {}", if changed == 1 { "" } else { "s" }, channel_label(n, w)));
        }
    }

    // Channel names. The firmware renames an output still at its default when
    // its type changes: a consequence, not an edit
    for w in 0..(ins + outs).min(MAX_CHANNELS) {
        let (a, b) = (name_from_bytes(&o.channel_names[w]), name_from_bytes(&n.channel_names[w]));
        let follows = w >= ins && a == default_output_name(o, w - ins) && b == default_output_name(n, w - ins);
        if a != b && !follows {
            c.push(format!("'{a}' → '{b}'"));
        }
    }

    if o.preset_recall != n.preset_recall {
        c.push("Preset options changed".into());
    }
    if o.preset_recall & n.preset_recall & PRESET_RECALL_WIRING != 0 && wiring_record(o) != wiring_record(n) {
        c.push("Inputs, outputs and pins of this preset changed".into());
    }
    // The input, which only a preset that recalls it stores
    if n.preset_recall & PRESET_RECALL_INPUT != 0 && o.input_source != n.input_source {
        // Named as the sidebar names them now (the user's source names)
        let src = |v: u8| n.source_title(v);
        c.push(format!("Input source: {} → {}", src(o.input_source), src(n.input_source)));
    }
    c
}

fn wiring_record(s: &DspState) -> Vec<u8> {
    encode_bulk(s)[OFF_WIRING..OFF_WIRING + wiring::SIZE].to_vec()
}

impl DspiCore {
    /// The live state now matches the active preset
    pub fn capture_baseline(&mut self) {
        self.baseline = Some(Box::new(self.state.clone()));
    }

    /// What differs from the active preset (empty before any baseline)
    pub fn preset_changes(&self) -> Vec<String> {
        match &self.baseline {
            Some(b) => diff(b, &self.state),
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_keep_their_decimals() {
        assert_eq!(ms(0.0), "0");
        assert_eq!(ms(10.0), "10");
        assert_eq!(ms(1.02), "1.02");
        assert_eq!(ms(1.2346), "1.2346");
    }

    /// Only what a preset stores is an unsaved change; its options decide
    /// about the input and the wiring.
    #[test]
    fn diff_reports_edits_and_respects_the_preset_options() {
        let mut a = DspState::default();
        a.num_input_channels = 2;
        a.num_output_channels = 4;
        a.preset_recall = 0;
        let mut b = a.clone();
        assert!(diff(&a, &b).is_empty());

        b.input_preamp_db[0] = -3.0;
        b.filters[2][1].gain = 4.0;
        b.output_muted[1] = true;
        b.master_volume_db = -10.0;
        b.limiter_enabled[0] = !a.limiter_enabled[0];
        b.decode_config = [0, 2, 0];
        b.output_pins[0] = 9;
        b.input_source = 1;
        let lines = diff(&a, &b);
        assert!(lines.contains(&"Preamp L: 0.0 dB → -3.0 dB".to_string()), "{lines:?}");
        assert!(lines.iter().any(|l| l == "1 band changed on Output 1"), "{lines:?}");
        assert!(lines.iter().any(|l| l == "Output 2 muted"), "{lines:?}");
        assert_eq!(lines.len(), 3, "device settings are not the preset's: {lines:?}");

        (a.preset_recall, b.preset_recall) = (PRESET_RECALL_WIRING, PRESET_RECALL_WIRING);
        let lines = diff(&a, &b);
        assert!(lines.iter().any(|l| l == "Inputs, outputs and pins of this preset changed"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("Input source")), "{lines:?}");
        b.preset_recall |= PRESET_RECALL_INPUT;
        let lines = diff(&a, &b);
        assert!(lines.iter().any(|l| l == "Preset options changed"), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("Input source: ")), "{lines:?}");
    }

    /// macOS ToneTests, ChannelLinksTests: the lines of the new sections.
    #[test]
    fn tone_treble_and_links_have_their_lines() {
        let a = DspState::default();
        let mut b = a.clone();
        b.loudness_treble = !a.loudness_treble;
        b.tone_enabled = true;
        b.tone_mode = TONE_MODE_QUAD34;
        b.tone_bass_db = 6.0;
        b.links[0] = ChannelLink { channels: 3, settings: LINK_S_GAIN, ..Default::default() };
        let lines = diff(&a, &b);
        assert_eq!(lines, ["Channel links changed", "Loudness treble: On → Off", "Tone: enabled",
                           "Tone mode: Standard → Quad 34", "Tone bass: 0.0 dB → 6.0 dB"]);
        let mut c = b.clone();
        c.tone_bass_db = 0.0;
        assert_eq!(diff(&b, &c), [format!("Tone bass: {} → {}", bass_name(6.0), bass_name(0.0))]);
    }

    /// macOS PresetSnapshot.diff: a rename that follows an output's type is
    /// no edit; the user's own is, also beside one.
    #[test]
    fn renames_that_follow_a_type_change_are_not_edits() {
        let mut a = DspState::default();
        (a.num_input_channels, a.num_output_channels) = (2, 4);
        for (w, n) in ["USB 1", "USB 2", "SPDIF 1 L", "SPDIF 1 R", "SPDIF 2 L", "SPDIF 2 R"].iter().enumerate() {
            a.channel_names[w] = name_to_bytes(n);
        }
        let mut b = a.clone();
        b.output_types[0] = 1;
        b.channel_names[2] = name_to_bytes("I2S 1 L");
        b.channel_names[3] = name_to_bytes("Woofer");
        b.channel_names[5] = name_to_bytes("Tweeter");
        assert_eq!(diff(&a, &b), ["'SPDIF 1 R' → 'Woofer'", "'SPDIF 2 R' → 'Tweeter'"]);
    }

    /// The subharm lines as macOS words them.
    #[test]
    fn subharm_levels_read_as_on_macos() {
        let mut a = DspState::default();
        a.subharm[SUBHARM_PARAM_LOW as usize] = -30.0;
        a.subharm[SUBHARM_PARAM_CEILING as usize] = 0.0;
        a.subharm[SUBHARM_PARAM_SELECT as usize] = 0.0;
        let mut b = a.clone();
        b.subharm[SUBHARM_PARAM_LOW as usize] = -12.0;
        b.subharm[SUBHARM_PARAM_CEILING as usize] = -1.5;
        b.subharm[SUBHARM_PARAM_SELECT as usize] = 1.0;
        assert_eq!(diff(&a, &b), ["Subharm 24-36 Hz: off → -12 dB", "Subharm selectivity: all material → percussive",
                                  "Subharm sub ceiling: off → -1.5 dBFS"]);
    }

    /// The 1.1.7 layout: 8 inputs and 8 outputs (RP2350), both upmix
    /// profiles and the spatializer, field by field as on macOS.
    #[test]
    fn diff_covers_eight_in_eight_out_and_the_new_sections() {
        let mut a = DspState::default();
        decode_bulk(include_bytes!("testdata/v42_rp2350.bin"), &mut a).unwrap();
        a.channel_names = [[0; CHANNEL_NAME_LEN]; MAX_CHANNELS];
        assert_eq!((a.num_input_channels, a.num_output_channels), (8, 8));
        let mut p = crate::upmix::profiles(&a);
        (p[1].src_a, p[1].src_b) = (2, 3);
        crate::upmix::set_profiles(&mut a, &p);
        let mut b = a.clone();
        assert!(diff(&a, &b).is_empty());
        b.input_preamp_db[7] = -2.0;
        b.filters[7][0].gain = 3.0;
        b.filters[15][9].freq = 5000.0;
        b.output_muted[7] = true;
        b.matrix_routing[7][7] = !a.matrix_routing[7][7];
        let mut p = crate::upmix::profiles(&b);
        (p[1].src_a, p[1].src_b) = (4, 3);
        p[1].routes[6].out_mask ^= 0x80;
        p[0].back_offset_ms = 5.0;
        crate::upmix::set_profiles(&mut b, &p);
        b.spatial_mode = 1;
        b.spatial[3] = 20.0;
        let lines = diff(&a, &b);
        eprintln!("{lines:#?}");
        let has = |s: &str| lines.iter().any(|l| l == s);
        assert!(has("Preamp SR: 0.0 dB → -2.0 dB") || lines.iter().any(|l| l.starts_with("Preamp") && l.ends_with("-2.0 dB")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("Input 8")), "{lines:?}");
        assert!(has("1 band changed on Output 8"), "{lines:?}");
        assert!(has("Output 8 muted"), "{lines:?}");
        assert!(has("Upmixer profile 2: sources 3/4 → 5/4"), "{lines:?}");
        assert!(has("Upmixer profile 2: Back B routing changed"), "{lines:?}");
        assert!(has(&format!("Upmixer profile 1: back offset {} ms → 5 ms", val(a.upmix_v2[4..8].try_into().map(f32::from_le_bytes).unwrap()))), "{lines:?}");
        assert!(has("Spatializer mode: Width → Crosstalk Cancellation"), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("Spatializer speaker span: ") && l.ends_with("→ 20°")), "{lines:?}");
    }
}
