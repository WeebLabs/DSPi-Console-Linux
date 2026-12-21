//! Stereo upmixer v2 profiles (wire V35+): the v1 parameters plus sources,
//! activation counts, back-pair offset and seven routes, two profiles. The
//! state keeps profile 0's v1 part in `DspState::upmix` and the rest raw in
//! `DspState::upmix_v2` (the bulk section); this module converts between
//! those and whole profiles, and to and from the preset-file JSON the macOS
//! Console writes (`PresetDocument.UpmixBlock`, `ToolParameters.UpmixProfile`).

use serde_json::{json, Value};

use crate::protocol::*;
use crate::state::DspState;

pub const UPMIX_NUM_GEN: usize = 7;
pub const UPMIX_NUM_PROFILES: usize = 2;
pub const UPMIX_TRIM_MIN_Q1: i32 = -80;
pub const UPMIX_TRIM_MAX_Q1: i32 = 12;
pub const UPMIX_COUNTS_MASK: u8 = 0x0F;
const EXT_SIZE: usize = 36;
const BASE_SIZE: usize = 44;
/// Matrix inputs (sources are input channels).
const MAX_SOURCES: i64 = 8;

/// JSON keys of the v1 fields, by `UPMIX_PARAM_*` id (3..=12 floats, 13 presence).
pub const UPMIX_FLOAT_KEYS: [(usize, &str); 11] = [
    (3, "strengthPct"),
    (4, "centerWidthPct"),
    (5, "thresholdPct"),
    (6, "attackMs"),
    (7, "releaseMs"),
    (8, "detectorHpfHz"),
    (9, "surroundDelayMs"),
    (10, "surroundHpfHz"),
    (11, "surroundLpfHz"),
    (12, "decorrPct"),
    (13, "presenceDb"),
];

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UpmixRoute {
    pub out_mask: u16,
    /// dB x 2, UPMIX_TRIM_MIN_Q1..=UPMIX_TRIM_MAX_Q1.
    pub trim_q1: i32,
    pub invert: bool,
}

impl UpmixRoute {
    pub fn trim_db(&self) -> f32 {
        self.trim_q1 as f32 / 2.0
    }
    pub fn q1_from_db(db: f32) -> i32 {
        ((db * 2.0).round() as i32).clamp(UPMIX_TRIM_MIN_Q1, UPMIX_TRIM_MAX_Q1)
    }
}

/// One complete profile. Defaults are the firmware's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UpmixProfile {
    /// By `UPMIX_PARAM_*` id, as `DspState::upmix` (13 = presence dB).
    pub base: [f32; UPMIX_PARAM_COUNT],
    pub src_a: u8,
    pub src_b: u8,
    /// Bit k = this profile serves 2(k+1) active input channels.
    pub active_counts: u8,
    pub back_offset_ms: f32,
    pub routes: [UpmixRoute; UPMIX_NUM_GEN],
}

impl Default for UpmixProfile {
    fn default() -> Self {
        Self {
            base: UPMIX_DEFAULTS,
            src_a: 0,
            src_b: 1,
            active_counts: 0x01,
            back_offset_ms: 2.0,
            routes: [UpmixRoute::default(); UPMIX_NUM_GEN],
        }
    }
}

fn f32_at(d: &[u8], o: usize) -> f32 {
    f32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}

impl UpmixProfile {
    fn decode_ext(&mut self, d: &[u8]) {
        self.src_a = d[0];
        self.src_b = d[1];
        self.active_counts = d[2] & UPMIX_COUNTS_MASK;
        self.back_offset_ms = f32_at(d, 4);
        for (g, r) in self.routes.iter_mut().enumerate() {
            let o = 8 + 4 * g;
            *r = UpmixRoute {
                out_mask: u16::from_le_bytes([d[o], d[o + 1]]),
                trim_q1: d[o + 2] as i8 as i32,
                invert: d[o + 3] & 1 != 0,
            };
        }
    }

    fn encode_ext(&self, d: &mut [u8]) {
        d[0] = self.src_a;
        d[1] = self.src_b;
        d[2] = self.active_counts & UPMIX_COUNTS_MASK;
        d[3] = 0;
        d[4..8].copy_from_slice(&self.back_offset_ms.to_le_bytes());
        for (g, r) in self.routes.iter().enumerate() {
            let o = 8 + 4 * g;
            d[o..o + 2].copy_from_slice(&r.out_mask.to_le_bytes());
            d[o + 2] = r.trim_q1.clamp(-128, 127) as i8 as u8;
            d[o + 3] = r.invert as u8;
        }
    }

    fn decode_base(&mut self, d: &[u8]) {
        self.base[0] = d[0] as f32;
        self.base[1] = d[1] as f32;
        self.base[2] = d[2] as f32;
        self.base[13] = (d[3] as i8).clamp(-24, 24) as f32 * 0.5;
        for id in 3..13 {
            self.base[id] = f32_at(d, 4 + (id - 3) * 4);
        }
    }

    fn encode_base(&self, d: &mut [u8]) {
        d[0] = self.base[0] as u8;
        d[1] = self.base[1] as u8;
        d[2] = self.base[2] as u8;
        d[3] = ((self.base[13] * 2.0).round() as i32).clamp(-24, 24) as i8 as u8;
        for id in 3..13 {
            let o = 4 + (id - 3) * 4;
            d[o..o + 4].copy_from_slice(&self.base[id].to_le_bytes());
        }
    }

    /// A profile from the GUI's view of it.
    pub fn from_info(i: &crate::types::UpmixProfileInfo) -> Self {
        let mut p = Self::default();
        p.base.copy_from_slice(&i.params[..UPMIX_PARAM_COUNT]);
        p.src_a = i.params[UPMIX_PARAM_SOURCE_A as usize].round().clamp(0.0, 7.0) as u8;
        p.src_b = i.params[UPMIX_PARAM_SOURCE_B as usize].round().clamp(0.0, 7.0) as u8;
        p.active_counts = i.params[UPMIX_PARAM_ACTIVE_COUNTS as usize].round().clamp(0.0, 15.0) as u8;
        p.back_offset_ms = i.params[UPMIX_PARAM_BACK_OFFSET as usize];
        for g in 0..UPMIX_NUM_GEN {
            p.routes[g] = UpmixRoute {
                out_mask: i.route_mask[g],
                trim_q1: UpmixRoute::q1_from_db(i.route_trim_db[g]),
                invert: i.route_invert[g],
            };
        }
        p
    }

    /// The FX.UPMIX_CONFIG (44 bytes) and UPMIX_CONFIG_EXT (36 bytes) payloads.
    pub fn packets(&self) -> ([u8; BASE_SIZE], [u8; EXT_SIZE]) {
        let (mut base, mut ext) = ([0u8; BASE_SIZE], [0u8; EXT_SIZE]);
        self.encode_base(&mut base);
        self.encode_ext(&mut ext);
        (base, ext)
    }

    /// A profile from its FX.UPMIX_CONFIG and UPMIX_CONFIG_EXT replies.
    pub fn decode_packets(&mut self, base: &[u8], ext: &[u8]) {
        self.decode_base(base);
        self.decode_ext(ext);
    }

    /// The JSON block macOS writes (`UpmixBlock(profile)`), without
    /// `additionalProfiles`.
    pub fn to_json(&self) -> Value {
        let b = &self.base;
        let mut v = json!({
            "enabled": b[0] != 0.0, "centerMode": b[1] as i64, "surroundMode": b[2] as i64,
            "sourceA": self.src_a, "sourceB": self.src_b, "activeCounts": self.active_counts,
            "backOffsetMs": self.back_offset_ms,
            "routes": self.routes.iter().map(|r| json!({
                "outputMask": r.out_mask, "trimDb": r.trim_db(), "invert": r.invert,
            })).collect::<Vec<_>>(),
        });
        for (id, key) in UPMIX_FLOAT_KEYS {
            v[key] = json!(b[id]);
        }
        v
    }

    /// A profile from a block (macOS `UpmixBlock.profile`): fields left out
    /// keep their defaults; routes left out come back empty (see `is_v1`).
    pub fn from_json(v: &Value) -> Self {
        let mut p = Self::default();
        let num = |k: &str| v.get(k).and_then(Value::as_f64);
        let int = |k: &str| v.get(k).and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)));
        p.base[0] = v.get("enabled").and_then(Value::as_bool).unwrap_or(false) as u8 as f32;
        p.base[1] = int("centerMode").unwrap_or(1) as f32;
        p.base[2] = int("surroundMode").unwrap_or(2) as f32;
        for (id, key) in UPMIX_FLOAT_KEYS {
            if let Some(x) = num(key) {
                p.base[id] = x as f32;
            }
        }
        if let Some(a) = int("sourceA") {
            p.src_a = a.clamp(0, MAX_SOURCES - 1) as u8;
        }
        if let Some(b) = int("sourceB") {
            p.src_b = b.clamp(0, MAX_SOURCES - 1) as u8;
        }
        if let Some(m) = int("activeCounts") {
            p.active_counts = (m as u8) & UPMIX_COUNTS_MASK;
        }
        if let Some(o) = num("backOffsetMs") {
            p.back_offset_ms = o as f32;
        }
        if let Some(routes) = v.get("routes").and_then(Value::as_array) {
            for (g, r) in routes.iter().take(UPMIX_NUM_GEN).enumerate() {
                p.routes[g] = UpmixRoute {
                    out_mask: r.get("outputMask").and_then(Value::as_i64).unwrap_or(0) as u16,
                    trim_q1: UpmixRoute::q1_from_db(r.get("trimDb").and_then(Value::as_f64).unwrap_or(0.0) as f32),
                    invert: r.get("invert").and_then(Value::as_bool).unwrap_or(false),
                };
            }
        }
        p
    }

    /// Written by a v1 device, which routed through the matrix.
    pub fn is_v1(v: &Value) -> bool {
        v.get("routes").map_or(true, Value::is_null)
    }
}

/// Both profiles from the state.
pub fn profiles(s: &DspState) -> [UpmixProfile; UPMIX_NUM_PROFILES] {
    let v2 = &s.upmix_v2;
    let mut p0 = UpmixProfile { base: s.upmix, ..Default::default() };
    p0.decode_ext(&v2[..EXT_SIZE]);
    let mut p1 = UpmixProfile::default();
    p1.decode_base(&v2[EXT_SIZE..EXT_SIZE + BASE_SIZE]);
    p1.decode_ext(&v2[EXT_SIZE + BASE_SIZE..]);
    [p0, p1]
}

/// Store both profiles in the state. Route masks are cut to the outputs this
/// device has (macOS `applyUpmixProfile`).
pub fn set_profiles(s: &mut DspState, profiles: &[UpmixProfile; UPMIX_NUM_PROFILES]) {
    let mask = ((1u32 << s.num_output_channels.min(16)) - 1) as u16;
    let mut p = *profiles;
    for prof in p.iter_mut() {
        for r in prof.routes.iter_mut() {
            r.out_mask &= mask;
        }
    }
    s.upmix = p[0].base;
    p[0].encode_ext(&mut s.upmix_v2[..EXT_SIZE]);
    p[1].encode_base(&mut s.upmix_v2[EXT_SIZE..EXT_SIZE + BASE_SIZE]);
    p[1].encode_ext(&mut s.upmix_v2[EXT_SIZE + BASE_SIZE..]);
}

/// A crosspoint of a document's matrix, for the v1 migration.
pub struct MigrationCrosspoint {
    pub input: usize,
    pub output: usize,
    pub enabled: bool,
    pub gain_db: f32,
    pub invert: bool,
}

/// A v1 device routed through matrix rows 0-4: derive the routes from the
/// matrix as the firmware does for an old preset slot (v2 spec §8.1, macOS
/// `UpmixProfile.migratedRoutes`). An output fed by exactly one of rows 0-4
/// is routed from that generator; the loudest feed sets its trim and polarity.
pub fn migrated_routes(matrix: &[MigrationCrosspoint], outputs: usize) -> [UpmixRoute; UPMIX_NUM_GEN] {
    let mut routes = [UpmixRoute::default(); UPMIX_NUM_GEN];
    let mut best = [f32::NEG_INFINITY; UPMIX_NUM_GEN];
    for out in 0..outputs.min(16) {
        let feeds: Vec<&MigrationCrosspoint> =
            matrix.iter().filter(|c| c.output == out && c.input < 5 && c.enabled && c.gain_db > -120.0).collect();
        if feeds.len() != 1 {
            continue;
        }
        let cp = feeds[0];
        let g = cp.input;
        routes[g].out_mask |= 1 << out;
        if cp.gain_db > best[g] {
            best[g] = cp.gain_db;
            routes[g].trim_q1 = UpmixRoute::q1_from_db(cp.gain_db);
            routes[g].invert = cp.invert;
        }
    }
    routes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_round_trip_through_the_state() {
        let mut s = DspState::default();
        s.num_output_channels = 8;
        let mut p0 = UpmixProfile::default();
        p0.base[0] = 1.0;
        p0.base[13] = -3.5;
        p0.src_a = 2;
        p0.src_b = 3;
        p0.active_counts = 0x03;
        p0.back_offset_ms = 4.5;
        p0.routes[2] = UpmixRoute { out_mask: 0x0C, trim_q1: -6, invert: true };
        let mut p1 = UpmixProfile::default();
        p1.base[3] = 55.0;
        p1.base[13] = 1.5;
        p1.routes[0] = UpmixRoute { out_mask: 0x01, trim_q1: 4, invert: false };
        set_profiles(&mut s, &[p0, p1]);
        assert_eq!(profiles(&s), [p0, p1]);
        // Masks are cut to the outputs present
        s.num_output_channels = 2;
        set_profiles(&mut s, &[p0, p1]);
        assert_eq!(profiles(&s)[0].routes[2].out_mask, 0);
    }

    #[test]
    fn json_round_trip_and_v1_detection() {
        let mut p = UpmixProfile::default();
        p.src_a = 4;
        p.routes[6] = UpmixRoute { out_mask: 0xC0, trim_q1: -12, invert: true };
        let v = p.to_json();
        assert!(!UpmixProfile::is_v1(&v));
        assert_eq!(UpmixProfile::from_json(&v), p);
        let v1 = json!({ "enabled": true, "strengthPct": 80 });
        assert!(UpmixProfile::is_v1(&v1));
        let q = UpmixProfile::from_json(&v1);
        assert_eq!((q.base[0], q.base[3], q.src_b, q.active_counts), (1.0, 80.0, 1, 0x01));
    }

    #[test]
    fn v1_routes_migrate_from_the_matrix() {
        let cp = |input, output, gain_db| MigrationCrosspoint { input, output, enabled: true, gain_db, invert: false };
        // Out 0 from input 0, out 1 from input 1, out 2 from both (ambiguous), out 3 from input 2
        let m = vec![cp(0, 0, 0.0), cp(1, 1, -3.0), cp(0, 2, 0.0), cp(1, 2, 0.0), cp(2, 3, -6.0), cp(5, 4, 0.0)];
        let r = migrated_routes(&m, 8);
        assert_eq!((r[0].out_mask, r[1].out_mask, r[2].out_mask), (0x01, 0x02, 0x08));
        assert_eq!((r[1].trim_q1, r[2].trim_q1), (-6, -12));
        assert_eq!(r[5].out_mask, 0, "rows past 4 are not generators");
    }
}
