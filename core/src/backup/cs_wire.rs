//! The Control Surfaces wire records a backup reads, plans and writes: a port
//! of the Windows Console's `ControlSurfaceModels.cs` (the parts a backup
//! uses). Kept here rather than in `cs.rs` because a backup needs every field
//! of every record, strict parsing, and wire-level equality, where the editor
//! in `cs.rs` works on JSON.

#![allow(dead_code)]

// ── Types, nouns, actions ───────────────────────────────────────────

pub mod ty {
    pub const NONE: u8 = 0;
    pub const BUTTON: u8 = 1;
    pub const SWITCH: u8 = 2;
    pub const POT: u8 = 3;
    pub const ENCODER: u8 = 4;
    pub const LED: u8 = 5;
    pub const LED_PWM: u8 = 6;
    pub const IR: u8 = 7;
    pub const DISPLAY: u8 = 8;
    pub const AUX_OUT: u8 = 9;
    pub const AUX_PWM: u8 = 10;
}

pub mod aux_extras {
    pub const BOOT_ON: u8 = 0x01;
    pub const BOOT_SAVED: u8 = 0x02;
    pub const LINEAR: u8 = 0x04;
}

pub mod noun {
    pub const USER_VOLUME: u8 = 0;
    pub const MASTER_VOLUME: u8 = 1;
    pub const USER_MUTE: u8 = 2;
    pub const PRESET: u8 = 6;
    pub const INPUT_SOURCE: u8 = 7;
    pub const CROSSFEED_PRESET: u8 = 11;
    pub const LEVELLER_SPEED: u8 = 14;
    pub const OUTPUT_GAIN: u8 = 17;
    pub const OUTPUT_MUTE: u8 = 18;
    pub const FILTER_TYPE: u8 = 23;
    pub const SAMPLE_RATE: u8 = 30;
    pub const UPMIX_CENTER_MODE: u8 = 36;
    pub const UPMIX_SURROUND_MODE: u8 = 37;
    pub const OUTPUT_DELAY: u8 = 47;
    pub const MACRO: u8 = 52;
    pub const DISPLAY_PAGE: u8 = 54;
    pub const DISPLAY_EDIT: u8 = 55;
    pub const PAGE_VALUE: u8 = 56;
    pub const SUBHARM_SELECT: u8 = 62;
    pub const AUX: u8 = 68;
    pub const AUX_LEVEL: u8 = 69;
    pub const TUBE_TYPE: u8 = 72;
    pub const LIMITER_LINK: u8 = 77;
    pub const OUTPUT_LATENCY: u8 = 80;
    pub const BT_PROGRESS: u8 = 91;
    pub const BT_NOW_PLAYING: u8 = 92;
}

pub mod action {
    pub const ADJUST: u8 = 0;
    pub const STEP: u8 = 1;
    pub const INC: u8 = 2;
    pub const DEC: u8 = 3;
    pub const TOGGLE: u8 = 4;
    pub const SET: u8 = 5;
    pub const FOLLOW: u8 = 6;
    pub const TRIGGER: u8 = 7;
    pub const IND_EQUALS: u8 = 8;
    pub const MOMENTARY: u8 = 9;
    pub const IND_ABOVE: u8 = 10;
    pub const IND_LEVEL: u8 = 11;
}

pub mod flags {
    pub const INVERT: u8 = 0x01;
    pub const REVERSE: u8 = 0x02;
    pub const WRAP: u8 = 0x04;
    pub const ACCEL: u8 = 0x08;
    pub const REPEAT: u8 = 0x10;
    pub const GROUP: u8 = 0x20;
    pub const LINK_ABS: u8 = 0x40;
    pub const GROUP_ALL: u8 = 0x80;
}

pub mod kind {
    pub const CONTINUOUS: u8 = 0;
    pub const BOOL: u8 = 1;
    pub const ENUM: u8 = 2;
    pub const TEXT: u8 = 3;
}

pub mod unit {
    pub const NONE: u8 = 0;
    pub const DB: u8 = 1;
    pub const HZ: u8 = 2;
    pub const Q: u8 = 3;
    pub const PERCENT: u8 = 4;
    pub const MS: u8 = 5;
    pub const MS_LOG: u8 = 6;
}

pub mod target {
    pub const NONE: u8 = 0;
    pub const INPUT_CH: u8 = 1;
    pub const OUTPUT_CH: u8 = 2;
    pub const DSP_CH: u8 = 3;
    pub const DSP_BAND: u8 = 4;
    pub const AUX: u8 = 5;
}

pub mod ir_proto {
    pub const NONE: u8 = 0;
    pub const NEC: u8 = 1;
}

pub mod status {
    pub const SUCCESS: u8 = 0x00;
    pub const PENDING: u8 = 0x16;
    pub const BUSY: u8 = 0x1B;
}

pub const MAX_BINDINGS: usize = 16;
pub const MAX_IR_COMMANDS: usize = 16;
pub const MAX_GROUPS: usize = 8;
pub const MAX_MACROS: usize = 8;
pub const MAX_MACRO_STEPS: usize = 8;
pub const MAX_DISPLAY_PAGES: usize = 16;
pub const NAME_LEN: usize = 32;
pub const GPIO_UNUSED: u8 = 0xFF;
pub const CAPS_ALL: u16 = 0xFFFF;
pub const LAST_SLOT_SAVE: u8 = 0xFF;
pub const LAST_SLOT_IR_FLAG: u8 = 0x80;
pub const LAST_SLOT_GROUP_FLAG: u8 = 0x40;
pub const LAST_SLOT_MACRO_FLAG: u8 = 0x60;
pub const LAST_SLOT_DISPLAY_FLAG: u8 = 0x50;
pub const NDF_DISPLAY: u8 = 0x02;
pub const MACRO_DELAY_UNIT_SECONDS: f64 = 0.01;
pub const INDICATOR_DELAY_UNIT_SECONDS: f64 = 0.1;

/// The firmware's message for a CS status code (`CsStatus.Message`).
pub fn status_message(code: u8) -> String {
    match code {
        0x00 => "OK".into(),
        0x01 => "Invalid pin (or encoder pins are equal)".into(),
        0x02 => "Pin already in use by another peripheral".into(),
        0x10 => "Invalid slot".into(),
        0x11 => "Invalid component type".into(),
        0x12 => "Parameter not available on this device".into(),
        0x13 => "Action not valid for this parameter".into(),
        0x14 => "Invalid value".into(),
        0x15 => "This control needs an ADC pin (GPIO 26\u{2013}28)".into(),
        0x16 => "Applying\u{2026}".into(),
        0x17 => "Invalid channel/band target".into(),
        0x18 => "Invalid button event".into(),
        0x19 => "PWM slice already driven by another LED".into(),
        0x1A => "That button gesture is already bound on this pin".into(),
        0x1B => "Device busy \u{2014} try again".into(),
        0x1C => "Flash write failed".into(),
        0x1D => "An IR receiver is already configured".into(),
        0x1E => "No IR receiver is active".into(),
        0x1F => "Group is empty or doesn't match this parameter's channels".into(),
        0x20 => "Invalid macro".into(),
        0x21 => "Invalid macro step".into(),
        0x22 => "A display is already configured".into(),
        0x23 => "Those pins aren't an I2C pair \u{2014} SDA must be an even GPIO".into(),
        0x24 => "That I2C bus belongs to the external control interface".into(),
        0x25 => "Invalid display setting or page".into(),
        0x26 => "That slot does not hold an aux output of this kind".into(),
        c => format!("Error 0x{c:02X}"),
    }
}

// ── Fixed-point encoding (CsWire) ───────────────────────────────────

/// .NET's `Math.Round`: to the nearest, ties to even.
pub fn round_even(v: f64) -> f64 {
    v.round_ties_even()
}

/// C#'s `(short)` of a double already checked to fit.
fn to_i16(v: f64) -> i16 {
    v.clamp(i16::MIN as f64, i16::MAX as f64) as i16
}

pub fn unit_is_fixed_point(u: u8) -> bool {
    matches!(u, unit::DB | unit::Q | unit::PERCENT | unit::MS)
}

pub fn unit_steps_in_octaves(u: u8) -> bool {
    matches!(u, unit::HZ | unit::Q | unit::MS_LOG)
}

pub fn encode_value(v: f64, u: u8) -> i16 {
    to_i16(round_even(if unit_is_fixed_point(u) { v * 256.0 } else { v }))
}

pub fn decode_value(raw: i16, u: u8) -> f64 {
    if unit_is_fixed_point(u) {
        raw as f64 / 256.0
    } else {
        raw as f64
    }
}

pub fn encode_step(v: f64, u: u8) -> i16 {
    to_i16(round_even(if u == unit::NONE { v } else { v * 256.0 }))
}

pub fn decode_step(raw: i16, u: u8) -> f64 {
    if u == unit::NONE {
        raw as f64
    } else {
        raw as f64 / 256.0
    }
}

pub fn write_name(name: &str, dest: &mut [u8]) {
    let raw = name.as_bytes();
    let len = raw.len().min(NAME_LEN - 1);
    dest[..len].copy_from_slice(&raw[..len]);
}

pub fn read_name(src: &[u8]) -> String {
    let limit = src.len().min(NAME_LEN);
    let end = src[..limit].iter().position(|&b| b == 0).unwrap_or(limit);
    String::from_utf8_lossy(&src[..end]).into_owned()
}

fn i16_at(b: &[u8], o: usize) -> i16 {
    i16::from_le_bytes([b[o], b[o + 1]])
}
fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

// ── Noun names and labels (CsNounInfo) ──────────────────────────────

const NOUN_NAMES: [&str; 94] = [
    "User Volume", "Master Volume", "User Mute", "Loudness", "Crossfeed",
    "Volume Leveller", "Preset", "Input Source", "Clip", "EQ Bypass",
    "LG Sound Sync", "Crossfeed Preset", "Crossfeed ITD", "Leveller Amount",
    "Leveller Speed", "Leveller Lookahead", "Preamp", "Output Gain",
    "Output Mute", "Output Enable", "Filter Frequency", "Filter Gain",
    "Filter Q", "Filter Type", "Filter Bypass", "Signal Generator",
    "DAC Mute Test", "Clip (Channel)", "Level", "S/PDIF Lock", "Sample Rate",
    "USB Streaming", "ADAT Active", "LG Present", "LG Muted",
    "Stereo Upmixer", "Upmix Centre Mode", "Upmix Surround Mode",
    "Upmix Strength", "Upmix Centre Width", "Upmix Centre Presence",
    "Psychoacoustic Bass", "Bass Cutoff Frequency", "Bass Harmonics",
    "Bass Drive", "Bass Character", "Original Bass Level",
    "Output Delay", "Reload Preset",
    "Loudness Reference SPL", "Loudness Intensity",
    "Input Level (Loudest)", "Macro",
    "CPU Load", "Show Page", "Allow Editing", "Browse/Adjust",
    "Subharmonic Synthesizer", "Subharm 24-36 Hz Level", "Subharm 36-56 Hz Level",
    "Subharm LF Boost", "Subharm 56-80 Hz Level", "Subharm Selectivity",
    "Subharm Selectivity Depth", "Subharm Selectivity Hold", "Subharm Sub Ceiling",
    "Subharm Pair Link", "Subharm Solo",
    "Aux Switch", "Aux Level",
    "Tube Modeller", "Tube Drive", "Tube Type", "Tube Mix",
    "Output Limiter", "Limiter Threshold", "Limiter Release", "Limiter Link Group",
    "Limiter Gain Reduction",
    "Save Preset", "Target Latency",
    "Bluetooth Play", "Bluetooth Pause", "Bluetooth Stop", "Bluetooth Next Track",
    "Bluetooth Previous Track", "Bluetooth Play/Pause",
    "Bluetooth Title", "Bluetooth Artist", "Bluetooth Album", "Bluetooth Playing State",
    "Bluetooth Track Progress", "Bluetooth Now Playing", "Bluetooth Track",
];

pub fn noun_name(n: i64) -> String {
    if n >= 0 && (n as usize) < NOUN_NAMES.len() {
        NOUN_NAMES[n as usize].to_string()
    } else {
        format!("Noun {n}")
    }
}

const TUBE_TYPE_NAMES: [&str; 17] = [
    "Custom", "12AX7 / ECC83", "5751", "12AT7 / ECC81", "12AY7", "12AU7 / ECC82", "6SN7", "6SL7",
    "6DJ8 / ECC88 / 6922", "EF86 / 6267", "6SJ7", "EL84 / 6BQ5", "EL34", "6L6 / 5881", "6V6", "KT88 / 6550",
    "300B / 2A3",
];

/// The label of an enum noun's value (`CsNounInfo.EnumLabel`).
pub fn enum_label(n: i64, value: i64) -> String {
    let table: Option<Vec<String>> = {
        let s = |a: &[&str]| Some(a.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        match n {
            6 => s(&["Preset 1", "Preset 2", "Preset 3", "Preset 4", "Preset 5", "Preset 6", "Preset 7", "Preset 8",
                     "Preset 9", "Preset 10"]),
            7 => s(&["USB", "S/PDIF", "I2S", "ADAT", "S/PDIF 2", "S/PDIF 3", "S/PDIF 4", "Bluetooth"]),
            11 => s(&["Default", "Chu Moy", "Jan Meier", "Custom"]),
            14 => s(&["Slow", "Medium", "Fast"]),
            23 => s(&["Flat", "Peaking", "Low Shelf", "High Shelf", "High Cut 12dB", "Low Cut 12dB", "Notch",
                      "All Pass", "All Pass (1st)", "Low Shelf (1st)", "High Shelf (1st)", "Linkwitz Transform",
                      "High Cut 6dB", "Low Cut 6dB"]),
            30 => s(&["44.1 kHz", "48 kHz", "96 kHz"]),
            36 => s(&["Sinner", "Logician", "Off"]),
            37 => s(&["Off", "Sinner", "Logician"]),
            62 => s(&["All", "Percussive", "Sustained"]),
            72 => s(&TUBE_TYPE_NAMES),
            77 => Some((0..=4).map(|g| if g == 0 { "Unlinked".to_string() } else { format!("Group {g}") }).collect()),
            80 => s(&["0.67 ms", "1 ms", "2 ms", "3 ms", "4 ms", "6 ms", "8 ms"]),
            _ => None,
        }
    };
    match table {
        Some(t) if value >= 0 && (value as usize) < t.len() => t[value as usize].clone(),
        _ => value.to_string(),
    }
}

// ── Descriptors ─────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TypeDesc {
    pub actions: u16,
    pub pin_count: u8,
    pub pin_class: u8,
}

impl TypeDesc {
    pub fn supports_action(&self, a: u8) -> bool {
        a < 16 && self.actions & (1 << a) != 0
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CapsHeader {
    pub caps_version: u8,
    pub max_bindings: u8,
    pub type_count: u8,
    pub noun_count: u8,
    pub types: Vec<TypeDesc>,
    pub max_ir_commands: u8,
    pub max_groups: u8,
    pub max_macros: u8,
    pub max_macro_steps: u8,
}

impl CapsHeader {
    pub fn is_valid(&self) -> bool {
        self.type_count > 0 && self.noun_count > 0
    }
    pub fn has_groups_and_macros(&self) -> bool {
        self.max_groups > 0 && self.max_macros > 0
    }
    pub fn has_display(&self) -> bool {
        self.type_count > ty::DISPLAY
    }
    pub fn has_aux(&self) -> bool {
        self.type_count > ty::AUX_PWM
    }

    pub fn from_bytes(d: &[u8]) -> Option<Self> {
        if d.len() < 4 {
            return None;
        }
        let mut h = CapsHeader { caps_version: d[0], max_bindings: d[1], type_count: d[2], noun_count: d[3], ..Default::default() };
        let count = (h.type_count as usize).min((d.len() - 4) / 4);
        h.types = (0..count)
            .map(|i| {
                let off = 4 + i * 4;
                TypeDesc { actions: u16_at(d, off), pin_count: d[off + 2], pin_class: d[off + 3] }
            })
            .collect();
        let ir = 4 + h.type_count as usize * 4;
        let at = |o: usize| d.get(o).copied().unwrap_or(0);
        h.max_ir_commands = at(ir);
        h.max_groups = at(ir + 1);
        h.max_macros = at(ir + 2);
        h.max_macro_steps = at(ir + 3);
        Some(h)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NounDesc {
    pub kind: u8,
    pub enum_count: u8,
    pub actions: u16,
    pub min_q: i16,
    pub max_q: i16,
    pub unit: u8,
    pub target_kind: u8,
    pub target_count: u8,
    pub dflags: u8,
}

impl NounDesc {
    pub const WIRE_SIZE: usize = 12;
    pub fn is_available(&self) -> bool {
        self.actions != 0
    }
    pub fn is_bindable(&self) -> bool {
        self.actions != 0 && self.kind != kind::TEXT
    }
    pub fn is_displayable(&self) -> bool {
        self.actions != 0 || self.dflags & NDF_DISPLAY != 0
    }
    pub fn is_targeted(&self) -> bool {
        self.target_kind != target::NONE && self.target_count > 0
    }
    pub fn supports_action(&self, a: u8) -> bool {
        a < 16 && self.actions & (1 << a) != 0
    }
    pub fn min(&self) -> f64 {
        decode_value(self.min_q, self.unit)
    }
    pub fn max(&self) -> f64 {
        decode_value(self.max_q, self.unit)
    }
    pub fn from_bytes(d: &[u8]) -> Option<Self> {
        if d.len() < Self::WIRE_SIZE {
            return None;
        }
        Some(NounDesc {
            kind: d[0],
            enum_count: d[1],
            actions: u16_at(d, 2),
            min_q: i16_at(d, 4),
            max_q: i16_at(d, 6),
            unit: d[8],
            target_kind: d[9],
            target_count: d[10],
            dflags: d[11],
        })
    }
}

pub const TRIGGER_ONLY: u16 = 1 << action::TRIGGER;

/// `CsNounInfo.BarNoun`.
pub fn bar_noun(n: i64, descs: &[Option<NounDesc>]) -> i64 {
    if n == noun::BT_NOW_PLAYING as i64
        && (n as usize) < descs.len()
        && descs[n as usize].as_ref().is_some_and(|d| d.kind == kind::TEXT && d.is_displayable())
    {
        noun::BT_PROGRESS as i64
    } else {
        n
    }
}

/// `CsNounInfo.BarAllowed`.
pub fn bar_allowed(n: i64, descs: &[Option<NounDesc>], bar_supported: bool) -> bool {
    if !bar_supported {
        return false;
    }
    let bar = bar_noun(n, descs);
    if bar < 0 || bar as usize >= descs.len() {
        return false;
    }
    match &descs[bar as usize] {
        Some(nd) => nd.kind == kind::CONTINUOUS && nd.max() > nd.min(),
        None => false,
    }
}

// ── Records ─────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    pub ty: u8,
    pub noun: u8,
    pub action: u8,
    pub flags: u8,
    pub gpio0: u8,
    pub gpio1: u8,
    pub event: u8,
    pub target: u8,
    pub index: u8,
    pub base_bright: u8,
    pub value: i16,
    pub step: i16,
    pub range_min: i16,
    pub range_max: i16,
    pub on_delay: u16,
    pub off_delay: u16,
    pub extras: u8,
}

impl Default for Binding {
    /// A new record (`new CsBinding()`): the second pin unused.
    fn default() -> Self {
        Binding {
            ty: 0, noun: 0, action: 0, flags: 0, gpio0: 0, gpio1: GPIO_UNUSED, event: 0, target: 0, index: 0,
            base_bright: 0, value: 0, step: 0, range_min: 0, range_max: 0, on_delay: 0, off_delay: 0, extras: 0,
        }
    }
}

impl Binding {
    pub const WIRE_SIZE: usize = 24;

    /// An empty slot as the device holds one (`CsBinding.Cleared`).
    pub fn cleared() -> Self {
        Binding { gpio1: 0, ..Default::default() }
    }
    pub fn is_aux(&self) -> bool {
        matches!(self.ty, ty::AUX_OUT | ty::AUX_PWM)
    }
    pub fn is_configured(&self) -> bool {
        self.ty != ty::NONE
    }
    pub fn is_grouped(&self) -> bool {
        self.flags & flags::GROUP != 0
    }
    pub fn to_bytes(&self) -> [u8; 24] {
        let mut b = [0u8; 24];
        b[0] = self.ty;
        b[1] = self.noun;
        b[2] = self.action;
        b[3] = self.flags;
        b[4] = self.gpio0;
        b[5] = self.gpio1;
        b[6] = self.event;
        b[7] = self.target;
        b[8] = self.index;
        b[9] = self.base_bright;
        b[10..12].copy_from_slice(&self.value.to_le_bytes());
        b[12..14].copy_from_slice(&self.step.to_le_bytes());
        b[14..16].copy_from_slice(&self.range_min.to_le_bytes());
        b[16..18].copy_from_slice(&self.range_max.to_le_bytes());
        b[18..20].copy_from_slice(&self.on_delay.to_le_bytes());
        b[20..22].copy_from_slice(&self.off_delay.to_le_bytes());
        b[22] = self.extras;
        b
    }
    pub fn from_bytes(d: &[u8]) -> Option<Self> {
        if d.len() < Self::WIRE_SIZE {
            return None;
        }
        Some(Binding {
            ty: d[0],
            noun: d[1],
            action: d[2],
            flags: d[3],
            gpio0: d[4],
            gpio1: d[5],
            event: d[6],
            target: d[7],
            index: d[8],
            base_bright: d[9],
            value: i16_at(d, 10),
            step: i16_at(d, 12),
            range_min: i16_at(d, 14),
            range_max: i16_at(d, 16),
            on_delay: u16_at(d, 18),
            off_delay: u16_at(d, 20),
            extras: d[22],
        })
    }
    pub fn wire_equals(&self, o: &Binding) -> bool {
        self.to_bytes() == o.to_bytes()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IrCommand {
    pub noun: u8,
    pub action: u8,
    pub flags: u8,
    pub target: u8,
    pub index: u8,
    pub proto: u8,
    pub value: i16,
    pub step: i16,
    pub code: u32,
}

impl IrCommand {
    pub const WIRE_SIZE: usize = 16;
    pub fn is_configured(&self) -> bool {
        self.proto != ir_proto::NONE
    }
    pub fn is_grouped(&self) -> bool {
        self.flags & flags::GROUP != 0
    }
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = self.noun;
        b[1] = self.action;
        b[2] = self.flags;
        b[3] = self.target;
        b[4] = self.index;
        b[5] = self.proto;
        b[6..8].copy_from_slice(&self.value.to_le_bytes());
        b[8..10].copy_from_slice(&self.step.to_le_bytes());
        b[12..16].copy_from_slice(&self.code.to_le_bytes());
        b
    }
    pub fn from_bytes(d: &[u8]) -> Option<Self> {
        if d.len() < Self::WIRE_SIZE {
            return None;
        }
        Some(IrCommand {
            noun: d[0],
            action: d[1],
            flags: d[2],
            target: d[3],
            index: d[4],
            proto: d[5],
            value: i16_at(d, 6),
            step: i16_at(d, 8),
            code: u32_at(d, 12),
        })
    }
    pub fn wire_equals(&self, o: &IrCommand) -> bool {
        self.to_bytes() == o.to_bytes()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    pub kind: u8,
    pub member_mask: u32,
    pub name: String,
}

impl Group {
    pub const WIRE_SIZE: usize = 40;
    pub fn cleared() -> Self {
        Group::default()
    }
    pub fn is_configured(&self) -> bool {
        self.kind != target::NONE && self.member_mask != 0
    }
    pub fn to_bytes(&self) -> [u8; 40] {
        let mut b = [0u8; 40];
        b[0] = self.kind;
        b[4..8].copy_from_slice(&self.member_mask.to_le_bytes());
        write_name(&self.name, &mut b[8..40]);
        b
    }
    pub fn from_bytes(d: &[u8]) -> Option<Self> {
        if d.len() < Self::WIRE_SIZE {
            return None;
        }
        Some(Group { kind: d[0], member_mask: u32_at(d, 4), name: read_name(&d[8..40]) })
    }
    pub fn wire_equals(&self, o: &Group) -> bool {
        self.to_bytes() == o.to_bytes()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MacroStep {
    pub noun: u8,
    pub action: u8,
    pub flags: u8,
    pub target: u8,
    pub index: u8,
    pub value: i16,
    pub step: i16,
    pub pre_delay: u16,
}

impl MacroStep {
    pub const WIRE_SIZE: usize = 12;
    pub fn is_configured(&self) -> bool {
        *self != MacroStep::default()
    }
    pub fn is_grouped(&self) -> bool {
        self.flags & flags::GROUP != 0
    }
    pub fn to_bytes(&self) -> [u8; 12] {
        let mut b = [0u8; 12];
        b[0] = self.noun;
        b[1] = self.action;
        b[2] = self.flags;
        b[3] = self.target;
        b[4] = self.index;
        b[6..8].copy_from_slice(&self.value.to_le_bytes());
        b[8..10].copy_from_slice(&self.step.to_le_bytes());
        b[10..12].copy_from_slice(&self.pre_delay.to_le_bytes());
        b
    }
    pub fn from_bytes(d: &[u8]) -> Option<Self> {
        if d.len() < Self::WIRE_SIZE {
            return None;
        }
        Some(MacroStep {
            noun: d[0],
            action: d[1],
            flags: d[2],
            target: d[3],
            index: d[4],
            value: i16_at(d, 6),
            step: i16_at(d, 8),
            pre_delay: u16_at(d, 10),
        })
    }
    pub fn wire_equals(&self, o: &MacroStep) -> bool {
        self.to_bytes() == o.to_bytes()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Macro {
    pub name: String,
    pub step_count: u8,
    pub steps: Vec<MacroStep>,
}

impl Default for Macro {
    fn default() -> Self {
        Macro { name: String::new(), step_count: 0, steps: vec![MacroStep::default(); MAX_MACRO_STEPS] }
    }
}

impl Macro {
    pub const WIRE_SIZE: usize = 132;
    pub const HEADER_WIRE_SIZE: usize = 36;
    pub fn is_configured(&self) -> bool {
        self.step_count > 0 || !self.name.is_empty()
    }
    pub fn header_to_bytes(&self) -> [u8; 36] {
        let mut b = [0u8; 36];
        write_name(&self.name, &mut b[0..32]);
        b[32] = self.step_count;
        b
    }
    pub fn from_bytes(d: &[u8]) -> Option<Self> {
        if d.len() < Self::WIRE_SIZE {
            return None;
        }
        let steps = (0..MAX_MACRO_STEPS)
            .map(|i| MacroStep::from_bytes(&d[36 + i * MacroStep::WIRE_SIZE..]).unwrap_or_default())
            .collect();
        Some(Macro { name: read_name(&d[0..32]), step_count: d[32], steps })
    }
    pub fn wire_equals(&self, o: &Macro) -> bool {
        self.name == o.name
            && self.step_count == o.step_count
            && self.steps.len() == o.steps.len()
            && self.steps.iter().zip(&o.steps).all(|(a, b)| a.wire_equals(b))
    }
}

pub mod display_mode {
    pub const FIXED: u8 = 0;
    pub const CYCLE_SELECTED: u8 = 1;
    pub const CYCLE_ALL: u8 = 2;
}

pub mod display_cfg_flags {
    pub const OVERLAY_ANY: u8 = 0x01;
    pub const EDIT_GATED: u8 = 0x02;
    pub const LABEL_ALIGN_MASK: u8 = 0x0C;
    pub const VALUE_ALIGN_MASK: u8 = 0x30;
}

pub mod page_flags {
    pub const ACTIVE: u8 = 0x01;
    pub const GROUP: u8 = 0x02;
    pub const LARGE: u8 = 0x04;
    pub const BAR: u8 = 0x08;
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayCfg {
    pub mode: u8,
    pub home_page: u8,
    pub dwell: u16,
    pub overlay_hold: u16,
    pub brightness: u8,
    pub flags: u8,
    pub edit_timeout: u16,
    pub scroll_step: u8,
}

impl Default for DisplayCfg {
    fn default() -> Self {
        DisplayCfg { mode: 0, home_page: 0, dwell: 30, overlay_hold: 20, brightness: 0, flags: 0, edit_timeout: 100, scroll_step: 0 }
    }
}

impl DisplayCfg {
    pub const WIRE_SIZE: usize = 12;
    pub const GET_WIRE_SIZE: usize = 16;

    pub fn label_align(&self) -> u8 {
        (self.flags & display_cfg_flags::LABEL_ALIGN_MASK) >> 2
    }
    pub fn value_align(&self) -> u8 {
        (self.flags & display_cfg_flags::VALUE_ALIGN_MASK) >> 4
    }
    pub fn set_label_align(&mut self, v: u8) {
        self.flags = (self.flags & !display_cfg_flags::LABEL_ALIGN_MASK) | ((v << 2) & display_cfg_flags::LABEL_ALIGN_MASK);
    }
    pub fn set_value_align(&mut self, v: u8) {
        self.flags = (self.flags & !display_cfg_flags::VALUE_ALIGN_MASK) | ((v << 4) & display_cfg_flags::VALUE_ALIGN_MASK);
    }
    pub fn has_flag(&self, f: u8) -> bool {
        self.flags & f != 0
    }
    pub fn set_flag(&mut self, f: u8, on: bool) {
        if on {
            self.flags |= f;
        } else {
            self.flags &= !f;
        }
    }
    pub fn to_bytes(&self) -> [u8; 12] {
        let mut b = [0u8; 12];
        b[0] = self.mode;
        b[1] = self.home_page;
        b[2..4].copy_from_slice(&self.dwell.to_le_bytes());
        b[4..6].copy_from_slice(&self.overlay_hold.to_le_bytes());
        b[6] = self.brightness;
        b[7] = self.flags;
        b[8..10].copy_from_slice(&self.edit_timeout.to_le_bytes());
        b[10] = self.scroll_step;
        b
    }
    pub fn from_bytes(d: &[u8], offset: usize) -> Option<Self> {
        if d.len() < offset + Self::WIRE_SIZE {
            return None;
        }
        let d = &d[offset..];
        Some(DisplayCfg {
            mode: d[0],
            home_page: d[1],
            dwell: u16_at(d, 2),
            overlay_hold: u16_at(d, 4),
            brightness: d[6],
            flags: d[7],
            edit_timeout: u16_at(d, 8),
            scroll_step: d[10],
        })
    }
    /// What a firmware of `caps_version` holds of this (`ForCapsVersion`).
    pub fn for_caps_version(&self, caps_version: i64) -> DisplayCfg {
        let mut c = self.clone();
        if caps_version < 24 {
            c.scroll_step = 0;
        }
        c
    }
    pub fn wire_equals(&self, o: &DisplayCfg) -> bool {
        self.to_bytes() == o.to_bytes()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayPage {
    pub noun: u8,
    pub target: u8,
    pub index: u8,
    pub flags: u8,
}

impl DisplayPage {
    pub const WIRE_SIZE: usize = 4;
    pub fn is_active(&self) -> bool {
        self.flags & page_flags::ACTIVE != 0
    }
    pub fn is_grouped(&self) -> bool {
        self.flags & page_flags::GROUP != 0
    }
    pub fn is_large(&self) -> bool {
        self.flags & page_flags::LARGE != 0
    }
    pub fn has_bar(&self) -> bool {
        self.flags & page_flags::BAR != 0
    }
    pub fn set_flag(&mut self, f: u8, on: bool) {
        if on {
            self.flags |= f;
        } else {
            self.flags &= !f;
        }
    }
    pub fn to_bytes(&self) -> [u8; 4] {
        [self.noun, self.target, self.index, self.flags]
    }
    pub fn from_bytes(d: &[u8]) -> Option<Self> {
        if d.len() < Self::WIRE_SIZE {
            return None;
        }
        Some(DisplayPage { noun: d[0], target: d[1], index: d[2], flags: d[3] })
    }
    pub fn wire_equals(&self, o: &DisplayPage) -> bool {
        self == o
    }
}

/// `CsStatusPacket`: the parts a backup uses.
#[derive(Clone, Debug, Default)]
pub struct StatusPacket {
    pub last_status: u8,
    pub last_slot: u8,
    pub max_bindings: u8,
    pub dirty: bool,
    /// Bit N: binding N is live.
    pub active_mask: u16,
}

impl StatusPacket {
    pub fn is_slot_active(&self, slot: usize) -> bool {
        slot < 16 && self.active_mask & (1 << slot) != 0
    }

    pub fn from_bytes(d: &[u8]) -> Option<Self> {
        if d.len() < 22 {
            return None;
        }
        Some(StatusPacket {
            last_status: d[0],
            last_slot: d[1],
            max_bindings: d[2],
            dirty: d[3] != 0,
            active_mask: u16::from_le_bytes([d[4], d[5]]),
        })
    }
}

/// `CsDisplayCfgRead`: the display config GET (max pages, model count, cfg).
#[derive(Clone, Debug, Default)]
pub struct DisplayCfgRead {
    pub max_pages: u8,
    pub model_count: u8,
    pub cfg: DisplayCfg,
}

impl DisplayCfgRead {
    pub fn from_bytes(d: &[u8]) -> Option<Self> {
        if d.len() < DisplayCfg::GET_WIRE_SIZE {
            return None;
        }
        let cfg = DisplayCfg::from_bytes(d, 4)?;
        Some(DisplayCfgRead { max_pages: d[0], model_count: d[1], cfg })
    }
}

/// `ChannelNameLimit.Fit`: the name as a device holds it, at most 31 UTF-8
/// bytes, cut between characters. (.NET cuts between text elements; for the
/// names people type the two agree.)
pub fn fit_name(name: &str) -> String {
    const MAX: usize = 31;
    if name.len() <= MAX {
        return name.to_string();
    }
    let mut end = 0;
    for (i, c) in name.char_indices() {
        if i + c.len_utf8() > MAX {
            break;
        }
        end = i + c.len_utf8();
    }
    name[..end].to_string()
}
