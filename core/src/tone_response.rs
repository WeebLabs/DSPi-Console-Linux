//! The response the tone filters give an output, for the graph of the Tone
//! window. Follows `tone_curves()` and `tone_cut_db()` in the firmware's
//! tone.c (macOS ToneResponse.swift), so the graph includes the filters' own
//! error; see tone_control_spec.md 3.2 there.

use std::f64::consts::PI;

use crate::protocol::{TONE_MODE_QUAD33, TONE_MODE_QUAD34, TONE_RANGE_DB};
use crate::tone_tables::{QUAD33, QUAD34};

/// How far Bass goes either way in `mode`. In Quad 34 mode the value is the
/// position of a switch, 3 dB apart, not a level.
pub fn bass_range(mode: u8) -> f32 {
    if mode == TONE_MODE_QUAD34 { 9.0 } else { TONE_RANGE_DB }
}

pub fn tilt_range(mode: u8) -> f32 {
    if mode == TONE_MODE_QUAD34 { 3.0 } else { TONE_RANGE_DB }
}

/// The Quad 34's Bass switch: value, label on the switch, name.
pub const BASS_POSITIONS: [(f32, &str, &str); 7] = [
    (-9.0, "300", "Step 300 Hz"),
    (-6.0, "170", "Step 170 Hz"),
    (-3.0, "100", "Step 100 Hz"),
    (0.0, "Off", "Off"),
    (3.0, "+3", "Lift +3 dB"),
    (6.0, "+6", "Lift +6 dB"),
    (9.0, "+9", "Lift +9 dB"),
];

/// The position a Bass value plays, or None between two of them, where a knob
/// on the device or another mode can leave it.
pub fn bass_position(value: f32) -> Option<usize> {
    let v = value.clamp(-9.0, 9.0);
    BASS_POSITIONS.iter().position(|p| (p.0 - v).abs() < 0.05)
}

pub fn bass_name(value: f32) -> String {
    if let Some(at) = bass_position(value) {
        return BASS_POSITIONS[at].2.into();
    }
    match BASS_POSITIONS.iter().position(|p| p.0 > value) {
        Some(above) if above > 0 => format!("{} to {}", BASS_POSITIONS[above - 1].2, BASS_POSITIONS[above].2),
        _ => String::new(),
    }
}

/// One end of the range: its knob's steep shelf and Tilt's gentle one, in a
/// single filter.
struct End {
    shelf_hz: f64,
    /// Tilt's two steps: corners in Hz, and their shares of the dB.
    hz: [f64; 2],
    weight: [f64; 2],
    /// The firmware's `tone_blend`: corrections for the roots' product and sum.
    product: [f64; 7],
    sum: [f64; 7],
}

const BASS: End = End {
    shelf_hz: 105.0,
    hz: [36.5, 246.5],
    weight: [0.594, 0.544],
    product: [-1.1513, 0.2680, 2.2405, -0.5671, 0.1362, 0.4654, 0.0235],
    sum: [-1.0895, 0.9324, 0.9394, -0.0288, 0.1905, 0.2337, -0.5033],
};

/// Tilt's treble corners sit close enough to the Nyquist limit to need their
/// own fit per rate.
fn treble_end(fs: f64) -> End {
    let (hz, weight) = if fs < 46000.0 {
        ([1654.0, 8969.0], [0.560, 0.434])
    } else if fs < 72000.0 {
        ([1627.0, 8913.0], [0.549, 0.456])
    } else {
        ([1611.0, 10038.0], [0.540, 0.549])
    };
    End {
        shelf_hz: 3500.0,
        hz,
        weight,
        product: [-0.8826, 0.1623, 2.4518, -0.3320, 0.0548, 0.2788, 0.1214],
        sum: [-1.0095, 0.9913, 1.0921, -0.1449, 0.1809, 0.2788, -0.5647],
    }
}

/// (S^2 + n1 S + n0) / (S^2 + d1 S + d0), with S = s / w0 for bass and w0 / s
/// for treble.
#[derive(Clone, Copy)]
struct Section {
    n0: f64,
    n1: f64,
    d0: f64,
    d1: f64,
    w0: f64,
    treble: bool,
}

impl Section {
    fn new(end: &End, b: f64, t: f64, treble: bool, fs: f64) -> Self {
        let warp = |hz: f64| (PI * hz / fs).tan();
        let gain = |db: f64| 10f64.powf(db / 40.0);
        let w0 = warp(end.shelf_hz);
        let corner = |hz: f64| if treble { w0 / warp(hz) } else { warp(hz) / w0 };
        let c = end.hz.map(corner);
        let r = end.weight.map(|w| gain(t * w));
        let square = b * b + t * t;
        let (u, w) = if square > 0.0 { (b * b / square, b * t / square) } else { (0.0, 0.0) };
        let blend = |m: &[f64; 7], sign: f64| {
            let odd = (m[3] + u * m[5]) * b + (m[4] + u * m[6]) * t;
            (w * (m[0] + u * m[1] + w * m[2] + sign * odd / 12.0)).exp()
        };
        let product = (c[0] * c[1]).powf(1.0 - u);
        let sum = (2f64.sqrt() / (c[0] + c[1])).powf(u);
        Section {
            n0: product * gain(b) * r[0] * r[1] * blend(&end.product, 1.0),
            d0: product / (gain(b) * r[0] * r[1]) * blend(&end.product, -1.0),
            n1: sum * gain(b / 2.0) * (c[0] * r[0] + c[1] * r[1]) * blend(&end.sum, 1.0),
            d1: sum / gain(b / 2.0) * (c[0] / r[0] + c[1] / r[1]) * blend(&end.sum, -1.0),
            w0,
            treble,
        }
    }

    /// The squared gain at the warped frequency `w`.
    fn power(&self, w: f64) -> f64 {
        let x = (if self.treble { self.w0 / w } else { w / self.w0 }).powi(2);
        ((self.n0 - x).powi(2) + self.n1 * self.n1 * x) / ((self.d0 - x).powi(2) + self.d1 * self.d1 * x)
    }
}

/// The firmware's `tone_quad_curves()`: `a` and `b` are places in the table, 0 to 6.
fn quad(table: &[i16; 392], a: f64, b: f64, fs: f64) -> [Section; 2] {
    let (a, b) = (a.clamp(0.0, 6.0), b.clamp(0.0, 6.0));
    let (i, j) = ((a as usize).min(5), (b as usize).min(5));
    let (u, v) = (a - i as f64, b - j as f64);
    let value = |q: usize| {
        let at = |i: usize, j: usize| table[(i * 7 + j) * 8 + q] as f64;
        let lo = at(i, j) + (at(i, j + 1) - at(i, j)) * v;
        let hi = at(i + 1, j) + (at(i + 1, j + 1) - at(i + 1, j)) * v;
        ((lo + (hi - lo) * u) / 2048.0).exp()
    };
    let section = |first: usize, end: End, treble: bool| Section {
        n0: value(first),
        n1: value(first + 1),
        d0: value(first + 2),
        d1: value(first + 3),
        w0: (PI * end.shelf_hz / fs).tan(),
        treble,
    };
    [section(0, BASS, false), section(4, treble_end(fs), true)]
}

pub struct ToneResponse {
    sections: [Section; 2],
    fs: f64,
    /// The level the device takes off so that the loudest frequency sits at 0 dB.
    pub level_db: f64,
}

impl ToneResponse {
    /// `sample_rate` 0 (not known) counts as 48 kHz.
    pub fn new(mode: u8, bass_db: f32, treble_db: f32, tilt_db: f32, sample_rate: f64) -> Self {
        let fs = if sample_rate > 0.0 { sample_rate } else { 48000.0 };
        let bass = bass_db.clamp(-bass_range(mode), bass_range(mode)) as f64;
        let treble = treble_db.clamp(-TONE_RANGE_DB, TONE_RANGE_DB) as f64;
        let tilt = tilt_db.clamp(-tilt_range(mode), tilt_range(mode)) as f64;
        let is_quad = mode == TONE_MODE_QUAD33 || mode == TONE_MODE_QUAD34;
        let sections = match mode {
            TONE_MODE_QUAD33 => quad(&QUAD33, 3.0 + bass / 4.0, 3.0 + treble / 4.0, fs),
            TONE_MODE_QUAD34 => quad(&QUAD34, 3.0 + bass / 3.0, 3.0 + tilt, fs),
            _ => [Section::new(&BASS, bass, -tilt, false, fs), Section::new(&treble_end(fs), treble, tilt, true, fs)],
        };
        // The device's own search: 20 points up from 20 Hz, and two below for
        // the Quad modes. Then it looks halfway to each neighbour of the
        // highest and fits a parabola over the best three.
        let x: Vec<f64> = (if is_quad { -2 } else { 0 }..20)
            .map(|i| (PI * 20.0 * 1000f64.powf(i as f64 / 19.0) / fs).tan().powi(2))
            .collect();
        let power = |x: f64| sections.iter().map(|s| s.power(x.sqrt())).product::<f64>();
        let y: Vec<f64> = x.iter().map(|&x| power(x)).collect();
        let top = (1..y.len()).fold(0, |m, i| if y[i] > y[m] { i } else { m });
        let mut peak = y[top];
        if top > 0 && top + 1 < y.len() {
            let z = [y[top - 1], power((x[top - 1] * x[top]).sqrt()), peak, power((x[top] * x[top + 1]).sqrt()), y[top + 1]];
            let m = (2..4).fold(1, |m, i| if z[i] > z[m] { i } else { m });
            let (slope, bend) = (z[m - 1] - z[m + 1], 2.0 * z[m] - z[m - 1] - z[m + 1]);
            peak = z[m] + if bend > 0.0 { slope * slope / (8.0 * bend) } else { 0.0 };
        }
        ToneResponse { sections, fs, level_db: if peak > 1.0 { -10.0 * peak.log10() } else { 0.0 } }
    }

    pub fn db(&self, hz: f64) -> f64 {
        let w = (PI * hz / self.fs).tan();
        10.0 * self.sections.iter().map(|s| s.power(w)).product::<f64>().log10() + self.level_db
    }
}

/// macOS ToneTests, the response part.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::TONE_MODE_STANDARD;

    const MODES: [u8; 3] = [TONE_MODE_STANDARD, TONE_MODE_QUAD33, TONE_MODE_QUAD34];

    /// What the firmware's own `tone_design()` gives, from its host build: the
    /// cut, then the gain in dB.
    #[test]
    fn matches_the_firmware() {
        let hz = [20.0, 60.0, 150.0, 630.0, 2000.0, 5000.0, 10000.0, 20000.0];
        #[rustfmt::skip]
        let cases: [(f64, u8, f32, f32, f32, f64, [f64; 8]); 19] = [
            (44100.0, TONE_MODE_STANDARD, 6.0, 0.0, 0.0, -5.991, [0.000, -0.603, -4.785, -5.986, -5.991, -5.991, -5.991, -5.991]),
            (48000.0, TONE_MODE_STANDARD, 0.0, 6.0, 0.0, -6.000, [-6.000, -6.000, -6.000, -5.994, -5.414, -1.137, -0.055, 0.000]),
            (96000.0, TONE_MODE_STANDARD, -9.0, 12.0, 0.0, -11.992, [-20.978, -20.012, -13.881, -11.983, -10.584, -2.617, -0.200, 0.000]),
            (44100.0, TONE_MODE_STANDARD, 0.0, 0.0, -12.0, -11.889, [0.000, -3.770, -6.803, -11.865, -15.947, -19.003, -21.452, -23.749]),
            (48000.0, TONE_MODE_STANDARD, 6.0, 0.0, 3.0, -3.464, [0.000, -0.576, -3.027, -3.373, -2.433, -1.681, -1.063, -0.492]),
            (48000.0, TONE_MODE_STANDARD, -4.5, -7.0, 5.0, -0.472, [-9.775, -7.948, -3.603, -0.507, -0.199, -2.467, -3.364, -3.606]),
            (96000.0, TONE_MODE_STANDARD, 12.0, -12.0, 12.0, -2.302, [0.000, -1.390, -3.952, -2.495, -0.989, -2.376, -3.418, -3.805]),
            (44100.0, TONE_MODE_STANDARD, 3.0, 3.0, -1.5, -4.446, [0.000, -0.674, -3.167, -4.441, -4.449, -3.066, -2.691, -2.616]),
            (44100.0, TONE_MODE_QUAD33, 6.0, 0.0, 0.0, -6.757, [-0.049, -1.707, -4.873, -7.003, -6.925, -6.807, -6.782, -6.776]),
            (48000.0, TONE_MODE_QUAD33, -4.0, 8.0, 0.0, -8.439, [-12.874, -11.816, -9.826, -7.980, -5.326, -1.916, -0.467, 0.000]),
            (48000.0, TONE_MODE_QUAD33, 12.0, 12.0, 0.0, -13.860, [-0.967, -3.295, -8.766, -14.076, -11.032, -5.402, -1.748, 0.000]),
            (96000.0, TONE_MODE_QUAD33, 2.5, -9.3, 0.0, -2.870, [-0.061, -0.630, -1.919, -3.413, -6.544, -10.416, -12.065, -12.644]),
            (48000.0, TONE_MODE_QUAD33, -12.0, -12.0, 0.0, -0.490, [-13.818, -10.984, -5.491, -0.002, -3.966, -9.609, -12.592, -13.788]),
            (44100.0, TONE_MODE_QUAD34, 3.0, 0.0, 0.0, -11.814, [-0.006, -7.810, -10.823, -11.739, -11.946, -11.974, -11.978, -11.979]),
            (48000.0, TONE_MODE_QUAD34, 9.0, 0.0, 3.0, -13.828, [-2.789, -4.286, -11.209, -13.958, -12.259, -11.292, -11.087, -11.036]),
            (48000.0, TONE_MODE_QUAD34, -3.0, 0.0, 0.0, -0.102, [-5.261, -4.281, -2.026, -0.271, -0.048, -0.008, -0.002, 0.000]),
            (96000.0, TONE_MODE_QUAD34, -9.0, 0.0, -2.0, 0.000, [-4.416, -3.934, -2.890, -1.334, -1.418, -2.128, -2.337, -2.398]),
            (48000.0, TONE_MODE_QUAD34, 0.0, 0.0, -3.0, -3.014, [-0.437, 0.000, -0.412, -2.199, -4.546, -5.494, -5.680, -5.726]),
            (48000.0, TONE_MODE_QUAD34, 4.5, 0.0, 1.4, -11.731, [-0.020, -7.200, -11.287, -11.853, -10.887, -10.649, -10.610, -10.600]),
        ];
        for (fs, mode, bass, treble, tilt, level, want) in cases {
            let r = ToneResponse::new(mode, bass, treble, tilt, fs);
            assert!((r.level_db - level).abs() < 0.005, "{mode} {bass} {treble} {tilt} {fs}: level {}", r.level_db);
            for (hz, want) in hz.into_iter().zip(want) {
                assert!((r.db(hz) - want).abs() < 0.005, "{mode} {bass} {treble} {tilt} {fs}: {} at {hz}", r.db(hz));
            }
        }
    }

    /// The spec's table in section 2, +6 dB at 48 kHz.
    #[test]
    fn bass_and_treble_shapes() {
        let hz = [20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 20000.0];
        let bass = [0.0, -0.3, -2.7, -5.5, -6.0, -6.0, -6.0, -6.0, -6.0, -6.0];
        let treble = [-6.0, -6.0, -6.0, -6.0, -6.0, -6.0, -5.4, -1.1, -0.1, 0.0];
        let (b, t) = (ToneResponse::new(0, 6.0, 0.0, 0.0, 48000.0), ToneResponse::new(0, 0.0, 6.0, 0.0, 48000.0));
        for i in 0..hz.len() {
            assert!((b.db(hz[i]) - bass[i]).abs() < 0.06, "bass at {}", hz[i]);
            assert!((t.db(hz[i]) - treble[i]).abs() < 0.06, "treble at {}", hz[i]);
        }
    }

    /// Tilt is a straight line on a log axis, within the spec's published error.
    #[test]
    fn tilt_is_straight() {
        for (fs, limit) in [(44100.0, 0.074), (48000.0, 0.064), (96000.0, 0.057)] {
            let r = ToneResponse::new(0, 0.0, 0.0, 6.0, fs);
            let d: Vec<f64> = (0..=500).map(|i| i as f64 / 500.0).map(|x| r.db(20.0 * 1000f64.powf(x)) - (-12.0 + 12.0 * x)).collect();
            let mean = (d.iter().cloned().fold(f64::MIN, f64::max) + d.iter().cloned().fold(f64::MAX, f64::min)) / 2.0;
            assert!(d.iter().all(|v| (v - mean).abs() < limit + 0.03), "{fs}");
        }
    }

    #[test]
    fn nothing_rises_above_zero() {
        let settings = [-12.0f32, -5.0, 0.0, 5.0, 12.0];
        for fs in [44100.0, 48000.0, 88200.0, 96000.0] {
            for mode in MODES {
                for b in settings {
                    for t in settings {
                        for tilt in settings {
                            let r = ToneResponse::new(mode, b, t, tilt, fs);
                            for i in 0..=60 {
                                let db = r.db(20.0 * 1000f64.powf(i as f64 / 60.0));
                                assert!(db <= 0.05, "{mode} {b} {t} {tilt} {fs}: {db}");
                            }
                        }
                    }
                }
            }
        }
    }

    /// A mode ignores the knob it lacks, and stops at the ends of its own ranges.
    #[test]
    fn mode_ranges() {
        let curve = |mode, b, t, tilt| {
            let r = ToneResponse::new(mode, b, t, tilt, 48000.0);
            [20.0, 300.0, 5000.0, 20000.0].map(|hz| r.db(hz))
        };
        assert_eq!(curve(TONE_MODE_QUAD33, 4.0, -3.0, 9.0), curve(TONE_MODE_QUAD33, 4.0, -3.0, 0.0));
        assert_eq!(curve(TONE_MODE_QUAD34, 3.0, 7.0, -2.0), curve(TONE_MODE_QUAD34, 3.0, 0.0, -2.0));
        assert_eq!(curve(TONE_MODE_QUAD34, 12.0, 0.0, -12.0), curve(TONE_MODE_QUAD34, 9.0, 0.0, -3.0));
        for mode in MODES {
            assert!(curve(mode, 0.0, 0.0, 0.0).iter().all(|db| db.abs() < 1e-9));
        }
    }

    #[test]
    fn tilt_up_is_brighter() {
        for mode in [TONE_MODE_STANDARD, TONE_MODE_QUAD34] {
            for tilt in [-3.0f32, 3.0] {
                let r = ToneResponse::new(mode, 0.0, 0.0, tilt, 48000.0);
                assert!((r.db(10000.0) - r.db(50.0)) * tilt as f64 > 0.0);
            }
        }
    }

    #[test]
    fn bass_switch_positions() {
        for (i, p) in BASS_POSITIONS.iter().enumerate() {
            assert_eq!(bass_position(p.0), Some(i));
        }
        assert_eq!(bass_name(-9.0), "Step 300 Hz");
        assert_eq!(bass_name(12.0), "Lift +9 dB", "past the end plays the end");
        assert_eq!(bass_position(5.0), None);
        assert_eq!(bass_name(5.0), "Lift +3 dB to Lift +6 dB");
    }

    #[test]
    fn flat_and_level() {
        let r = ToneResponse::new(0, 0.0, 0.0, 0.0, 48000.0);
        assert!([20.0, 1000.0, 20000.0].iter().all(|&hz| r.db(hz).abs() < 1e-9));
        let level = |b, t, tilt| ToneResponse::new(0, b, t, tilt, 0.0).level_db;
        assert!((level(12.0, 0.0, -12.0) + 23.336).abs() < 0.005, "Bass and Tilt add up, from the firmware");
        assert!(level(-6.0, 0.0, 0.0).abs() < 0.01);
        assert!(level(-6.0, -6.0, 0.0).abs() < 0.01, "loudest in the middle");
    }
}
