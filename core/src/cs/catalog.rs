//! The Control Surfaces noun catalogue: names, the families the pickers
//! group nouns into, fixed enum labels, and the rules that decide which
//! picker offers a noun (macOS `ControlSurfaceCatalog.swift`, caps v30).
//! Ranges, kinds and action masks always come from the device (`NounDesc`);
//! only presentation lives here. The GUI reads it once through the
//! `catalog` operation, and the per-noun rules ride in the snapshot.

use serde_json::{json, Value};

use super::NounDesc;

/// Firmware noun numbers (control_surfaces.h `CsNoun`), as far as caps v30.
pub mod noun {
    pub const USER_VOLUME: u8 = 0;
    pub const MASTER_VOLUME: u8 = 1;
    pub const USER_MUTE: u8 = 2;
    pub const LOUDNESS: u8 = 3;
    pub const CROSSFEED: u8 = 4;
    pub const LEVELLER: u8 = 5;
    pub const PRESET: u8 = 6;
    pub const INPUT_SOURCE: u8 = 7;
    pub const CLIP: u8 = 8;
    pub const EQ_BYPASS: u8 = 9;
    pub const LG_SYNC: u8 = 10;
    pub const CROSSFEED_PRESET: u8 = 11;
    pub const CROSSFEED_ITD: u8 = 12;
    pub const LEVELLER_AMOUNT: u8 = 13;
    pub const LEVELLER_SPEED: u8 = 14;
    pub const LEVELLER_LOOKAHEAD: u8 = 15;
    pub const PREAMP: u8 = 16;
    pub const OUTPUT_GAIN: u8 = 17;
    pub const OUTPUT_MUTE: u8 = 18;
    pub const OUTPUT_ENABLE: u8 = 19;
    pub const FILTER_FREQ: u8 = 20;
    pub const FILTER_GAIN: u8 = 21;
    pub const FILTER_Q: u8 = 22;
    pub const FILTER_TYPE: u8 = 23;
    pub const FILTER_BYPASS: u8 = 24;
    pub const SIGGEN: u8 = 25;
    pub const DAC_MUTE_TEST: u8 = 26;
    pub const CLIP_CH: u8 = 27;
    pub const LEVEL: u8 = 28;
    pub const SPDIF_LOCK: u8 = 29;
    pub const SAMPLE_RATE: u8 = 30;
    pub const USB_STREAMING: u8 = 31;
    pub const ADAT_ACTIVE: u8 = 32;
    pub const LG_PRESENT: u8 = 33;
    pub const LG_MUTED: u8 = 34;
    pub const UPMIX: u8 = 35;
    pub const UPMIX_CENTER_MODE: u8 = 36;
    pub const UPMIX_SURROUND_MODE: u8 = 37;
    pub const UPMIX_STRENGTH: u8 = 38;
    pub const UPMIX_WIDTH: u8 = 39;
    pub const UPMIX_PRESENCE: u8 = 40;
    pub const PSYBASS: u8 = 41;
    pub const PSYBASS_CUTOFF: u8 = 42;
    pub const PSYBASS_HARMONICS: u8 = 43;
    pub const PSYBASS_DRIVE: u8 = 44;
    pub const PSYBASS_CHARACTER: u8 = 45;
    pub const PSYBASS_ORIGINAL: u8 = 46;
    pub const OUTPUT_DELAY: u8 = 47;
    pub const PRESET_RELOAD: u8 = 48;
    pub const LOUDNESS_SPL: u8 = 49;
    pub const LOUDNESS_INTENSITY: u8 = 50;
    pub const INPUT_LEVEL_MAX: u8 = 51;
    pub const MACRO: u8 = 52;
    pub const CPU_LOAD: u8 = 53;
    pub const DISPLAY_PAGE: u8 = 54;
    pub const DISPLAY_EDIT: u8 = 55;
    pub const PAGE_VALUE: u8 = 56;
    pub const SUBHARM: u8 = 57;
    pub const SUBHARM_LOW: u8 = 58;
    pub const SUBHARM_HIGH: u8 = 59;
    pub const SUBHARM_BOOST: u8 = 60;
    pub const SUBHARM_TOP: u8 = 61;
    pub const SUBHARM_SELECT: u8 = 62;
    pub const SUBHARM_DEPTH: u8 = 63;
    pub const SUBHARM_HOLD: u8 = 64;
    pub const SUBHARM_CEILING: u8 = 65;
    pub const SUBHARM_LINK: u8 = 66;
    pub const SUBHARM_SOLO: u8 = 67;
    pub const AUX: u8 = 68;
    pub const AUX_LEVEL: u8 = 69;
    pub const TUBE: u8 = 70;
    pub const TUBE_DRIVE: u8 = 71;
    pub const TUBE_TYPE: u8 = 72;
    pub const TUBE_MIX: u8 = 73;
    pub const LIMITER: u8 = 74;
    pub const LIMITER_THRESHOLD: u8 = 75;
    pub const LIMITER_RELEASE: u8 = 76;
    pub const LIMITER_LINK: u8 = 77;
    pub const LIMITER_GR: u8 = 78;
    // Caps v21
    pub const PRESET_SAVE: u8 = 79;
    // Caps v22: deferred enum over the output latency options (value = id - 1)
    pub const OUTPUT_LATENCY: u8 = 80;
    // Caps v23: Bluetooth transport triggers (radio builds only)
    pub const BT_PLAY: u8 = 81;
    pub const BT_PAUSE: u8 = 82;
    pub const BT_STOP: u8 = 83;
    pub const BT_NEXT: u8 = 84;
    pub const BT_PREV: u8 = 85;
    pub const BT_PLAY_PAUSE: u8 = 86;
    // Caps v24: now playing (radio builds only); text nouns are display pages only
    pub const BT_TITLE: u8 = 87;
    pub const BT_ARTIST: u8 = 88;
    pub const BT_ALBUM: u8 = 89;
    pub const BT_PLAYING: u8 = 90;
    pub const BT_PROGRESS: u8 = 91;
    pub const BT_NOW_PLAYING: u8 = 92;
    pub const BT_TRACK: u8 = 93;
    // Caps v25-v30: wireless status and switches, the S/PDIF format, preset
    // and automation triggers, tone
    pub const WIFI_STATUS: u8 = 94;
    pub const WIFI_IP: u8 = 95;
    pub const WIFI_RSSI: u8 = 96;
    pub const WIFI_CONNECTED: u8 = 97;
    pub const WIFI_ENABLE: u8 = 98;
    pub const BT_ENABLE: u8 = 99;
    pub const AIRPLAY_ENABLE: u8 = 100;
    pub const BT_STREAM: u8 = 101;
    pub const BT_BITRATE: u8 = 102;
    pub const BT_SIGNAL: u8 = 103;
    pub const BT_BUFFER: u8 = 104;
    pub const AIRPLAY_STREAM: u8 = 105;
    pub const AIRPLAY_BITRATE: u8 = 106;
    pub const SPDIF_FORMAT: u8 = 107;
    pub const BT_CONNECTED: u8 = 108;
    pub const PRESET_PREVIOUS: u8 = 109;
    pub const AUTOMATION_ARM: u8 = 110;
    pub const TONE: u8 = 111;
    pub const TONE_BASS: u8 = 112;
    pub const TONE_TREBLE: u8 = 113;
    pub const TONE_TILT: u8 = 114;
    pub const TONE_MODE: u8 = 115;
    /// Nouns caps v30 defines.
    pub const COUNT: usize = 116;
}

use noun::*;

pub const KIND_CONTINUOUS: u8 = 0;
pub const KIND_ENUM: u8 = 2;
/// Caps v24: text with no value, display pages only.
pub const KIND_TEXT: u8 = 3;
/// Caps v24: a display page may show the noun although no action applies.
pub const NDF_DISPLAY: u8 = 0x02;
pub const ACT_TRIGGER: u8 = 7;
const UNIT_DB: u8 = 1;
const UNIT_Q: u8 = 3;
const UNIT_PERCENT: u8 = 4;
const UNIT_MS: u8 = 5;

/// The nouns the Bluetooth family holds, in picker order.
pub const BLUETOOTH: &[u8] = &[
    BT_ENABLE, BT_PLAY_PAUSE, BT_PLAY, BT_PAUSE, BT_STOP, BT_NEXT, BT_PREV, BT_CONNECTED, BT_PLAYING, BT_PROGRESS,
    BT_NOW_PLAYING, BT_TRACK, BT_TITLE, BT_ARTIST, BT_ALBUM, BT_STREAM, BT_BITRATE, BT_SIGNAL, BT_BUFFER,
];

impl NounDesc {
    /// A control, indicator or macro step may drive it. Text never
    /// qualifies: the value editors assume a number.
    pub fn is_bindable(&self) -> bool {
        self.actions != 0 && self.kind != KIND_TEXT
    }
    /// A display page may show it.
    pub fn is_displayable(&self) -> bool {
        self.actions != 0 || self.dflags & NDF_DISPLAY != 0
    }
    /// The range decoded from its unit (8.8 fixed point for dB, Q, percent
    /// and ms; plain integers otherwise).
    fn span(&self) -> (f64, f64) {
        let fixed = matches!(self.unit, UNIT_DB | UNIT_Q | UNIT_PERCENT | UNIT_MS);
        let d = |q: i16| if fixed { q as f64 / 256.0 } else { q as f64 };
        (d(self.min), d(self.max))
    }
}

/// One submenu of the noun pickers.
pub struct Category {
    pub name: &'static str,
    pub nouns: &'static [u8],
    /// Name prefixes dropped from an item inside this submenu ("Crossfeed >
    /// Preset", not "Crossfeed > Crossfeed Preset").
    pub strip: &'static [&'static str],
    /// The family's on/off noun: inside the submenu it reads Enable/Disable
    /// (Enabled on an LED or a display page).
    pub enable: Option<u8>,
}

const fn cat(name: &'static str, nouns: &'static [u8]) -> Category {
    Category { name, nouns, strip: &[], enable: None }
}
const fn family(name: &'static str, nouns: &'static [u8], strip: &'static [&'static str], enable: Option<u8>) -> Category {
    Category { name, nouns, strip, enable }
}

/// The picker families, in order. A noun named nowhere (a later firmware's)
/// still appears, under "Other".
pub const CATEGORIES: &[Category] = &[
    cat("Volume & Mute", &[USER_VOLUME, MASTER_VOLUME, USER_MUTE]),
    family("Loudness", &[LOUDNESS, LOUDNESS_SPL, LOUDNESS_INTENSITY], &["Loudness"], Some(LOUDNESS)),
    family("Tone", &[TONE, TONE_MODE, TONE_BASS, TONE_TREBLE, TONE_TILT], &["Tone"], Some(TONE)),
    family("Crossfeed", &[CROSSFEED, CROSSFEED_PRESET, CROSSFEED_ITD], &["Crossfeed"], Some(CROSSFEED)),
    family("Volume Leveller", &[LEVELLER, LEVELLER_AMOUNT, LEVELLER_SPEED, LEVELLER_LOOKAHEAD],
           &["Leveller"], Some(LEVELLER)),
    family("Psychoacoustic Bass", &[PSYBASS, PSYBASS_CUTOFF, PSYBASS_HARMONICS, PSYBASS_DRIVE,
                                    PSYBASS_CHARACTER, PSYBASS_ORIGINAL], &["Psych Bass"], Some(PSYBASS)),
    family("Subharmonic Synth", &[SUBHARM, SUBHARM_LOW, SUBHARM_HIGH, SUBHARM_TOP, SUBHARM_BOOST, SUBHARM_SELECT,
                                  SUBHARM_DEPTH, SUBHARM_HOLD, SUBHARM_CEILING, SUBHARM_LINK, SUBHARM_SOLO],
           &["Subharm"], Some(SUBHARM)),
    family("Tube Modeller", &[TUBE, TUBE_TYPE, TUBE_DRIVE, TUBE_MIX], &["Tube"], Some(TUBE)),
    family("Upmixer", &[UPMIX, UPMIX_CENTER_MODE, UPMIX_SURROUND_MODE, UPMIX_STRENGTH, UPMIX_WIDTH, UPMIX_PRESENCE],
           &["Upmixer"], Some(UPMIX)),
    family("Output Limiter", &[LIMITER, LIMITER_THRESHOLD, LIMITER_RELEASE, LIMITER_LINK, LIMITER_GR],
           &["Limiter"], Some(LIMITER)),
    cat("Device", &[PRESET, PRESET_PREVIOUS, PRESET_RELOAD, PRESET_SAVE, INPUT_SOURCE, LG_SYNC, OUTPUT_LATENCY]),
    family("Bluetooth", BLUETOOTH, &["Bluetooth"], Some(BT_ENABLE)),
    family("AirPlay", &[AIRPLAY_ENABLE, AIRPLAY_STREAM, AIRPLAY_BITRATE], &["AirPlay"], Some(AIRPLAY_ENABLE)),
    family("Wi-Fi", &[WIFI_ENABLE, WIFI_STATUS, WIFI_IP, WIFI_RSSI, WIFI_CONNECTED], &["Wi-Fi"], Some(WIFI_ENABLE)),
    cat("Channels", &[PREAMP, OUTPUT_GAIN, OUTPUT_MUTE, OUTPUT_ENABLE, OUTPUT_DELAY]),
    family("Filters", &[EQ_BYPASS, FILTER_FREQ, FILTER_GAIN, FILTER_Q, FILTER_TYPE, FILTER_BYPASS], &["Filter"], None),
    cat("Tools", &[MACRO, AUTOMATION_ARM, SIGGEN, DAC_MUTE_TEST, CLIP]),
    family("Display", &[DISPLAY_PAGE, PAGE_VALUE, DISPLAY_EDIT], &["Display"], None),
    family("Auxiliary Outputs", &[AUX, AUX_LEVEL], &["Aux"], Some(AUX)),
    cat("Status", &[CPU_LOAD, CLIP_CH, LEVEL, INPUT_LEVEL_MAX, SPDIF_LOCK, SPDIF_FORMAT, SAMPLE_RATE, USB_STREAMING,
                    ADAT_ACTIVE, LG_PRESENT, LG_MUTED]),
];

/// Full display name. `indicator` is true for an LED, which shows a state
/// where a control performs an action.
pub fn noun_name(n: usize, indicator: bool) -> String {
    if !indicator {
        match n as u8 {
            CLIP => return "Clear Clipping".into(),
            DAC_MUTE_TEST => return "Test DAC Mute".into(),
            PRESET_RELOAD => return "Reload Preset".into(),
            _ => {}
        }
    }
    let name = match n {
        n if n > u8::MAX as usize => return format!("Parameter {n}"),
        n => match n as u8 {
            // Trigger only, so it never shows as an indicator
            PRESET_SAVE => "Save Preset",
            USER_VOLUME => "Volume",
            MASTER_VOLUME => "Master Volume",
            USER_MUTE => "Mute",
            LOUDNESS => "Loudness",
            CROSSFEED => "Crossfeed",
            LEVELLER => "Volume Leveller",
            PRESET => "Preset",
            INPUT_SOURCE => "Input Source",
            CLIP => "Clipping",
            EQ_BYPASS => "EQ Bypass",
            LG_SYNC => "LG Sound Sync",
            CROSSFEED_PRESET => "Crossfeed Preset",
            CROSSFEED_ITD => "Crossfeed ITD",
            LEVELLER_AMOUNT => "Leveller Amount",
            LEVELLER_SPEED => "Leveller Speed",
            LEVELLER_LOOKAHEAD => "Leveller Lookahead",
            PREAMP => "Input Preamp",
            OUTPUT_GAIN => "Output Gain",
            OUTPUT_MUTE => "Output Mute",
            OUTPUT_ENABLE => "Output Enable",
            FILTER_FREQ => "Filter Frequency",
            FILTER_GAIN => "Filter Gain",
            FILTER_Q => "Filter Q",
            FILTER_TYPE => "Filter Type",
            FILTER_BYPASS => "Filter Bypass",
            SIGGEN => "Signal Generator",
            DAC_MUTE_TEST => "DAC Mute Test",
            CLIP_CH => "Channel Clipping",
            LEVEL => "Channel Level",
            SPDIF_LOCK => "S/PDIF Lock",
            SAMPLE_RATE => "Sample Rate",
            USB_STREAMING => "USB Streaming",
            ADAT_ACTIVE => "ADAT Active",
            LG_PRESENT => "LG Source Present",
            LG_MUTED => "LG Muted",
            UPMIX => "Upmixer",
            UPMIX_CENTER_MODE => "Upmixer Centre Mode",
            UPMIX_SURROUND_MODE => "Upmixer Surround Mode",
            UPMIX_STRENGTH => "Upmixer Strength",
            UPMIX_WIDTH => "Upmixer Width",
            UPMIX_PRESENCE => "Upmixer Presence",
            PSYBASS => "Psychoacoustic Bass",
            PSYBASS_CUTOFF => "Psych Bass Cutoff Frequency",
            PSYBASS_HARMONICS => "Psych Bass Harmonics",
            PSYBASS_DRIVE => "Psych Bass Drive",
            PSYBASS_CHARACTER => "Psych Bass Character",
            PSYBASS_ORIGINAL => "Psych Bass Original Level",
            SUBHARM => "Subharmonic Synthesizer",
            SUBHARM_LOW => "Subharm 24-36 Hz Level",
            SUBHARM_HIGH => "Subharm 36-56 Hz Level",
            SUBHARM_TOP => "Subharm 56-80 Hz Level",
            SUBHARM_BOOST => "Subharm LF Boost",
            SUBHARM_SELECT => "Subharm Selectivity",
            SUBHARM_DEPTH => "Subharm Selectivity Depth",
            SUBHARM_HOLD => "Subharm Selectivity Hold",
            SUBHARM_CEILING => "Subharm Sub Ceiling",
            SUBHARM_LINK => "Subharm Pair Link",
            SUBHARM_SOLO => "Subharm Solo",
            TUBE => "Tube Modeller",
            TUBE_DRIVE => "Tube Drive",
            TUBE_TYPE => "Tube Type",
            TUBE_MIX => "Tube Mix",
            LIMITER => "Output Limiter",
            LIMITER_THRESHOLD => "Limiter Threshold",
            LIMITER_RELEASE => "Limiter Release",
            LIMITER_LINK => "Limiter Link Group",
            LIMITER_GR => "Limiter Gain Reduction",
            OUTPUT_DELAY => "Output Delay",
            OUTPUT_LATENCY => "Target Latency",
            PRESET_RELOAD => "Preset Reload",
            LOUDNESS_SPL => "Loudness Reference SPL",
            LOUDNESS_INTENSITY => "Loudness Intensity",
            INPUT_LEVEL_MAX => "Input Signal Level",
            MACRO => if indicator { "Running Automation" } else { "Run Automation" },
            CPU_LOAD => "CPU Load",
            DISPLAY_PAGE => "Show Page",
            DISPLAY_EDIT => "Allow Editing",
            PAGE_VALUE => "Browse/Adjust",
            // Named after what they do: "Aux Output" would repeat the target
            AUX => "Aux Switch",
            AUX_LEVEL => "Aux Level",
            BT_PLAY => "Bluetooth Play",
            BT_PAUSE => "Bluetooth Pause",
            BT_STOP => "Bluetooth Stop",
            BT_NEXT => "Bluetooth Next Track",
            BT_PREV => "Bluetooth Previous Track",
            BT_PLAY_PAUSE => "Bluetooth Play/Pause",
            BT_TITLE => "Bluetooth Title",
            BT_ARTIST => "Bluetooth Artist",
            BT_ALBUM => "Bluetooth Album",
            BT_PLAYING => "Bluetooth Playing State",
            BT_PROGRESS => "Bluetooth Track Progress",
            BT_NOW_PLAYING => "Bluetooth Now Playing",
            BT_TRACK => "Bluetooth Track",
            // The switches carry the family name, like Loudness
            WIFI_ENABLE => "Wi-Fi",
            BT_ENABLE => "Bluetooth",
            AIRPLAY_ENABLE => "AirPlay",
            WIFI_STATUS => "Wi-Fi Status",
            WIFI_IP => "Wi-Fi IP Address",
            WIFI_RSSI => "Wi-Fi Signal",
            WIFI_CONNECTED => "Wi-Fi Connected",
            BT_STREAM => "Bluetooth Stream",
            BT_BITRATE => "Bluetooth Bitrate",
            BT_SIGNAL => "Bluetooth Signal",
            BT_BUFFER => "Bluetooth Buffer",
            AIRPLAY_STREAM => "AirPlay Stream",
            AIRPLAY_BITRATE => "AirPlay Bitrate",
            SPDIF_FORMAT => "S/PDIF Format",
            BT_CONNECTED => "Bluetooth Connected",
            PRESET_PREVIOUS => "Previous Preset",
            // Beside "Run Automation", so not "Automations"
            AUTOMATION_ARM => "Automatic Runs",
            TONE => "Tone",
            TONE_BASS => "Tone Bass",
            TONE_TREBLE => "Tone Treble",
            TONE_TILT => "Tone Tilt",
            TONE_MODE => "Tone Mode",
            n => return format!("Parameter {n}"),
        },
    };
    name.into()
}

/// What a Bluetooth transport trigger sends, for the summaries ("Press to
/// send Next Track to the Bluetooth device.").
pub fn bt_transport_command(n: u8) -> Option<&'static str> {
    Some(match n {
        BT_PLAY => "Play",
        BT_PAUSE => "Pause",
        BT_STOP => "Stop",
        BT_NEXT => "Next Track",
        BT_PREV => "Previous Track",
        BT_PLAY_PAUSE => "Play/Pause",
        _ => return None,
    })
}

pub const TUBE_NAMES: &[&str] = &["Custom", "12AX7 / ECC83", "5751", "12AT7 / ECC81", "12AY7", "12AU7 / ECC82",
    "6SN7", "6SL7", "6DJ8 / ECC88 / 6922", "EF86 / 6267", "6SJ7", "EL84 / 6BQ5", "EL34", "6L6 / 5881", "6V6",
    "KT88 / 6550", "300B / 2A3"];

/// Fixed labels for an enum noun's values, where they don't come from the
/// device or the user (presets, sources, macros, pages and the latency
/// table do). The latency labels are the fallback for a device that has
/// not sent its option table.
pub fn enum_labels(n: u8) -> Option<&'static [&'static str]> {
    Some(match n {
        SAMPLE_RATE => &["44.1 kHz", "48 kHz", "96 kHz"],
        LEVELLER_SPEED => &["Slow", "Medium", "Fast"],
        CROSSFEED_PRESET => &["Default", "Chu Moy", "Meier", "Custom"],
        // Caps v5 appended Off as value 2 (the surround enum puts Off first)
        UPMIX_CENTER_MODE => &["Sinner", "Logician", "Off"],
        UPMIX_SURROUND_MODE => &["Off", "Sinner", "Logician"],
        SUBHARM_SELECT => &["All material", "Percussive", "Sustained"],
        TUBE_TYPE => TUBE_NAMES,
        FILTER_TYPE => &["Flat", "Peaking", "Low Shelf", "High Shelf", "High Cut", "Low Cut", "Notch", "All Pass",
                         "All Pass (1st)", "Low Shelf (1st)", "High Shelf (1st)"],
        SPDIF_FORMAT => &["PCM", "AC-3", "DTS", "Other Bitstream"],
        TONE_MODE => &["Standard", "Quad 33", "Quad 34"],
        OUTPUT_LATENCY => &["0.67 ms", "1 ms", "2 ms", "3 ms", "4 ms", "6 ms", "8 ms"],
        _ => return None,
    })
}

/// Nouns a display page can show: every displayable noun but the three
/// display nouns and the trigger-only ones, which have no value to show.
/// MACRO stays (its live read is the running macro).
pub fn is_page_noun(n: usize, descs: &[NounDesc]) -> bool {
    let Some(d) = descs.get(n) else { return false };
    d.is_displayable() && d.actions != 1 << ACT_TRIGGER
        && !matches!(n as u8, DISPLAY_PAGE | DISPLAY_EDIT | PAGE_VALUE)
}

/// The noun whose range a page's bar plots. Now Playing borrows the track
/// progress (firmware `disp_bar_noun()`); its descriptor cannot say so.
pub fn bar_noun(n: usize, descs: &[NounDesc]) -> usize {
    match descs.get(n) {
        Some(d) if n == BT_NOW_PLAYING as usize && d.kind == KIND_TEXT && d.is_displayable() => BT_PROGRESS as usize,
        _ => n,
    }
}

/// Whether a page may carry a level bar (caps v13): the firmware accepts it
/// only when the bar noun is continuous with a non-empty range.
pub fn bar_allowed(n: usize, descs: &[NounDesc], bar_supported: bool) -> bool {
    match descs.get(bar_noun(n, descs)) {
        Some(d) if bar_supported && d.kind == KIND_CONTINUOUS => {
            let (lo, hi) = d.span();
            hi > lo
        }
        _ => false,
    }
}

/// The display has pages to scroll (caps v24, and a build serving text).
pub fn scroll_supported(caps_version: u8, descs: &[NounDesc]) -> bool {
    caps_version >= 24 && descs.iter().any(|d| d.kind == KIND_TEXT && d.is_displayable())
}

/// The text scroll speed choices, 10 ms a column; 0 keeps the firmware's
/// 350 ms (macOS `CsDisplayCfg.scrollStepChoices`). The firmware takes 0 or
/// 10..250.
pub const SCROLL_STEP_CHOICES: &[u8] = &[0, 10, 15, 20, 25, 30, 40, 50, 75, 100, 150, 200, 250];
pub const SCROLL_DEFAULT_MS: u32 = 350;

/// "Default (350 ms)", "150 ms", "1.5 s" (macOS `scrollStepLabel`).
pub fn scroll_step_label(step: u8) -> String {
    if step == 0 {
        return format!("Default ({SCROLL_DEFAULT_MS} ms)");
    }
    let ms = step as u32 * 10;
    if ms < 1000 {
        return format!("{ms} ms");
    }
    let s = ms as f64 / 1000.0;
    if s == s.round() { format!("{s:.0} s") } else { format!("{} s", g2(s)) }
}

/// `%.2g` for 1 <= s < 10: two significant digits, trailing zeros dropped.
fn g2(s: f64) -> String {
    let t = format!("{s:.1}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The device's short noun names, which a display page without a label of its
/// own is titled from (firmware `s_noun_label`), by noun.
pub const PAGE_LABELS: [&str; noun::COUNT] = [
    "Volume", "Max Volume", "Mute", "Loudness", "Crossfeed", "Leveller", "Preset", "Input",
    "Clip", "EQ Bypass", "LG Sync", "XF Preset", "XF ITD", "Lev Amount", "Lev Speed", "Lev Look",
    "Preamp", "Gain", "Mute", "Enable", "Freq", "Flt Gain", "Q", "Flt Type",
    "Flt Byp", "Generator", "DAC Mute", "Clip", "Level", "SPDIF Lock", "Rate", "USB Stream",
    "ADAT Out", "LG Source", "LG Muted", "Upmix", "Centre Md", "Surr Mode", "Upmix Str", "Centre Wid",
    "Presence", "PsyBass", "PB Cutoff", "PB Harm", "PB Drive", "PB Char", "PB Orig", "Delay",
    "Reload", "Ref SPL", "Loud Amt", "In Level", "Macro", "CPU", "Page", "Edit",
    "Value", "Subharm", "Sub 24-36", "Sub 36-56", "LF Boost", "Sub 56-80", "Sub Select", "Sub Depth",
    "Sub Hold", "Sub Ceil", "Sub Link", "Sub Solo", "Aux", "Aux", "Tube", "Tube Drive",
    "Tube Type", "Tube Mix", "Limiter", "Lim Thr", "Lim Rel", "Lim Link", "Lim GR", "Save",
    "Latency", "BT Play", "BT Pause", "BT Stop", "BT Next", "BT Prev", "BT Toggle", "BT Title",
    "BT Artist", "BT Album", "BT Playing", "BT Progress", "Now Playing", "BT Track", "Wi-Fi", "IP Address",
    "Wi-Fi Signal", "Wi-Fi Link", "Wi-Fi Enable", "Bluetooth", "AirPlay", "Bluetooth", "BT Bitrate", "BT Signal",
    "BT Buffer", "AirPlay", "AirPlay Bitrate", "SPDIF Format", "BT Link", "Previous", "Automations", "Tone",
    "Bass", "Treble", "Tilt", "Tone Mode",
];

/// Nouns an automation can watch: those an indicator can show, less the
/// running macro, which the firmware refuses in a term.
pub fn is_watchable(n: usize, descs: &[NounDesc]) -> bool {
    const READABLE: u16 = 1 << 8 | 1 << 10 | 1 << 11;     // indicate, indicate above, show level
    descs.get(n).is_some_and(|d| d.is_bindable() && d.actions & READABLE != 0) && n != MACRO as usize
}

/// The static catalogue for the GUI.
pub fn catalog_json() -> Value {
    let names: Vec<String> = (0..noun::COUNT).map(|n| noun_name(n, false)).collect();
    let indicator: Vec<String> = (0..noun::COUNT).map(|n| noun_name(n, true)).collect();
    let categories: Vec<Value> = CATEGORIES.iter().map(|c| json!({
        "name": c.name, "nouns": c.nouns, "strip": c.strip,
        "enable": c.enable.map_or(-1, |n| n as i64),
    })).collect();
    let mut labels = serde_json::Map::new();
    let mut commands = serde_json::Map::new();
    for n in 0..=u8::MAX {
        if let Some(l) = enum_labels(n) {
            labels.insert(n.to_string(), json!(l));
        }
        if let Some(c) = bt_transport_command(n) {
            commands.insert(n.to_string(), json!(c));
        }
    }
    json!({
        "names": names,
        "indicatorNames": indicator,
        "categories": categories,
        "bluetooth": BLUETOOTH,
        "enumLabels": labels,
        "btCommands": commands,
        "pageLabels": PAGE_LABELS.to_vec(),
        "scrollSteps": SCROLL_STEP_CHOICES.iter()
            .map(|&s| json!({ "value": s, "text": scroll_step_label(s) })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A firmware noun table (testdata/cs_nouns, made by gen.sh from the
    /// firmware's own `cs_noun_table`).
    fn table(text: &str) -> Vec<NounDesc> {
        let mut out = Vec::new();
        for line in text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
            let f: Vec<&str> = line.split_whitespace().collect();
            let num = |i: usize| -> i64 {
                let s = f[i];
                s.strip_prefix("0x").map_or_else(|| s.parse().unwrap(), |h| i64::from_str_radix(h, 16).unwrap())
            };
            assert_eq!(num(0) as usize, out.len(), "rows in noun order");
            out.push(NounDesc { kind: num(1) as u8, enum_count: num(2) as u8, actions: num(3) as u16,
                                min: num(4) as i16, max: num(5) as i16, unit: num(6) as u8,
                                target_kind: num(7) as u8, target_count: num(8) as u8, dflags: num(9) as u8 });
        }
        out
    }
    fn radio() -> Vec<NounDesc> { table(include_str!("../testdata/cs_nouns/rp2350_radio.txt")) }
    fn plain() -> Vec<NounDesc> { table(include_str!("../testdata/cs_nouns/rp2350.txt")) }
    fn rp2040() -> Vec<NounDesc> { table(include_str!("../testdata/cs_nouns/rp2040_radio.txt")) }

    #[test]
    fn every_firmware_noun_is_named_and_filed_once() {
        let t = radio();
        assert_eq!(t.len(), noun::COUNT, "caps v30 defines nouns 0-115");
        let mut seen = vec![0; t.len()];
        for c in CATEGORIES {
            for &n in c.nouns {
                assert!((n as usize) < t.len(), "{} lists unknown noun {n}", c.name);
                seen[n as usize] += 1;
            }
            if let Some(e) = c.enable {
                assert!(c.nouns.contains(&e), "{}: enable noun outside the family", c.name);
                assert_eq!(t[e as usize].kind, 1, "{}: the on/off noun is a bool", c.name);
            }
        }
        for n in 0..t.len() {
            assert!(!noun_name(n, false).starts_with("Parameter"), "noun {n} has no name");
            assert!(!noun_name(n, true).starts_with("Parameter"), "noun {n} has no indicator name");
            assert_eq!(seen[n], 1, "noun {n} ({}) is in {} families", noun_name(n, false), seen[n]);
        }
        assert_eq!(noun_name(116, false), "Parameter 116");
    }

    #[test]
    fn v21_to_v24_names_and_families() {
        let expect = [
            (79, "Save Preset"), (80, "Target Latency"), (81, "Bluetooth Play"), (82, "Bluetooth Pause"),
            (83, "Bluetooth Stop"), (84, "Bluetooth Next Track"), (85, "Bluetooth Previous Track"),
            (86, "Bluetooth Play/Pause"), (87, "Bluetooth Title"), (88, "Bluetooth Artist"),
            (89, "Bluetooth Album"), (90, "Bluetooth Playing State"), (91, "Bluetooth Track Progress"),
            (92, "Bluetooth Now Playing"), (93, "Bluetooth Track"),
        ];
        for (n, name) in expect {
            assert_eq!(noun_name(n, false), name);
            assert_eq!(noun_name(n, true), name);
        }
        let device = CATEGORIES.iter().find(|c| c.name == "Device").unwrap();
        assert_eq!(device.nouns, &[6, 109, 48, 79, 7, 10, 80]);
        assert!(CATEGORIES.iter().all(|c| c.name != "Input & Presets"));
        let bt = CATEGORIES.iter().find(|c| c.name == "Bluetooth").unwrap();
        assert_eq!(bt.nouns, &[99, 86, 81, 82, 83, 84, 85, 108, 90, 91, 92, 93, 87, 88, 89, 101, 102, 103, 104]);
        assert_eq!(bt.strip, &["Bluetooth"]);
        assert_eq!(bt.nouns, BLUETOOTH);
        for n in 81..=86 {
            assert!(bt_transport_command(n).is_some());
        }
        assert_eq!(bt_transport_command(BT_NEXT), Some("Next Track"));
        assert_eq!(bt_transport_command(BT_PLAYING), None);
    }

    /// Caps v25-v30 (macOS `testNewNounNames` and the family order).
    #[test]
    fn v30_names_and_families() {
        let expect = [
            (94, "Wi-Fi Status"), (95, "Wi-Fi IP Address"), (96, "Wi-Fi Signal"), (97, "Wi-Fi Connected"),
            (98, "Wi-Fi"), (99, "Bluetooth"), (100, "AirPlay"), (101, "Bluetooth Stream"),
            (102, "Bluetooth Bitrate"), (103, "Bluetooth Signal"), (104, "Bluetooth Buffer"),
            (105, "AirPlay Stream"), (106, "AirPlay Bitrate"), (107, "S/PDIF Format"), (108, "Bluetooth Connected"),
            (109, "Previous Preset"), (110, "Automatic Runs"), (111, "Tone"), (112, "Tone Bass"),
            (113, "Tone Treble"), (114, "Tone Tilt"), (115, "Tone Mode"),
        ];
        for (n, name) in expect {
            assert_eq!((noun_name(n, false).as_str(), noun_name(n, true).as_str()), (name, name));
        }
        assert_eq!((noun_name(52, false).as_str(), noun_name(52, true).as_str()), ("Run Automation", "Running Automation"));
        let names: Vec<&str> = CATEGORIES.iter().map(|c| c.name).collect();
        assert_eq!(names, ["Volume & Mute", "Loudness", "Tone", "Crossfeed", "Volume Leveller", "Psychoacoustic Bass",
                           "Subharmonic Synth", "Tube Modeller", "Upmixer", "Output Limiter", "Device", "Bluetooth",
                           "AirPlay", "Wi-Fi", "Channels", "Filters", "Tools", "Display", "Auxiliary Outputs", "Status"]);
        let t = radio();
        assert_eq!(enum_labels(TONE_MODE).unwrap(), ["Standard", "Quad 33", "Quad 34"]);
        assert!(is_page_noun(WIFI_STATUS as usize, &t) && !t[WIFI_STATUS as usize].is_bindable());
        assert!(!is_page_noun(PRESET_PREVIOUS as usize, &t) && t[PRESET_PREVIOUS as usize].is_bindable());
        assert!(bar_allowed(TONE_BASS as usize, &t, true) && bar_allowed(BT_BITRATE as usize, &t, true));
    }

    #[test]
    fn enum_labels_match_the_firmware_counts() {
        for t in [radio(), plain(), rp2040()] {
            for n in 0..t.len() as u8 {
                if let Some(l) = enum_labels(n) {
                    assert_eq!(t[n as usize].kind, KIND_ENUM, "noun {n} is an enum");
                    assert_eq!(l.len(), t[n as usize].enum_count as usize, "labels for noun {n}");
                }
            }
        }
        // The input source reaches Bluetooth (7) on radio builds
        assert_eq!(radio()[INPUT_SOURCE as usize].enum_count, 8);
        assert_eq!(plain()[INPUT_SOURCE as usize].enum_count, 7);
    }

    #[test]
    fn caps_v24_rules_on_a_radio_build() {
        let t = radio();
        // Text never binds; the triggers do; the progress meter and playing
        // state are read-only indicators
        for n in [BT_TITLE, BT_ARTIST, BT_ALBUM, BT_NOW_PLAYING, BT_TRACK] {
            let d = &t[n as usize];
            assert!(!d.is_bindable() && d.is_displayable() && is_page_noun(n as usize, &t), "text noun {n}");
            assert!(!bar_allowed(n as usize, &t, true) || n == BT_NOW_PLAYING);
        }
        for n in 81..=86u8 {
            assert!(t[n as usize].is_bindable(), "trigger {n} binds");
            assert!(!is_page_noun(n as usize, &t), "trigger {n} is no page");
        }
        assert!(!is_page_noun(PRESET_SAVE as usize, &t) && !is_page_noun(PRESET_RELOAD as usize, &t));
        assert!(!is_page_noun(DAC_MUTE_TEST as usize, &t));
        // Clear Clipping also indicates, so it stays a page; so does a macro
        assert!(is_page_noun(CLIP as usize, &t) && is_page_noun(MACRO as usize, &t));
        for n in [DISPLAY_PAGE, DISPLAY_EDIT, PAGE_VALUE] {
            assert!(!is_page_noun(n as usize, &t));
        }
        assert!(is_page_noun(BT_PLAYING as usize, &t) && is_page_noun(BT_PROGRESS as usize, &t));
        assert!(is_page_noun(OUTPUT_LATENCY as usize, &t));
        // Bars: Now Playing plots the progress; the playing state can't
        assert_eq!(bar_noun(BT_NOW_PLAYING as usize, &t), BT_PROGRESS as usize);
        assert!(bar_allowed(BT_NOW_PLAYING as usize, &t, true));
        assert!(!bar_allowed(BT_NOW_PLAYING as usize, &t, false));
        assert!(bar_allowed(BT_PROGRESS as usize, &t, true));
        assert!(!bar_allowed(BT_PLAYING as usize, &t, true));
        assert!(!bar_allowed(BT_TRACK as usize, &t, true));
        assert!(!bar_allowed(OUTPUT_LATENCY as usize, &t, true));
        assert!(bar_allowed(FILTER_FREQ as usize, &t, true) && bar_allowed(LIMITER_RELEASE as usize, &t, true));
        assert!(scroll_supported(24, &t) && !scroll_supported(23, &t));
    }

    #[test]
    fn bluetooth_is_absent_without_the_radio() {
        let t = plain();
        for &n in BLUETOOTH {
            let d = &t[n as usize];
            assert!(!d.is_bindable() && !d.is_displayable() && !is_page_noun(n as usize, &t), "noun {n}");
        }
        assert!(!bar_allowed(BT_NOW_PLAYING as usize, &t, true));
        assert_eq!(bar_noun(BT_NOW_PLAYING as usize, &t), BT_NOW_PLAYING as usize);
        assert!(!scroll_supported(24, &t));
        // Save Preset and Target Latency are on every build
        assert!(t[PRESET_SAVE as usize].is_bindable() && t[OUTPUT_LATENCY as usize].is_bindable());
    }

    #[test]
    fn rp2040_marks_upmixer_and_adat_unavailable() {
        let t = rp2040();
        for n in [ADAT_ACTIVE, UPMIX, UPMIX_PRESENCE] {
            assert!(!t[n as usize].is_bindable() && !is_page_noun(n as usize, &t));
        }
        assert!(t[BT_NEXT as usize].is_bindable());
    }

    #[test]
    fn scroll_step_labels() {
        assert_eq!(scroll_step_label(0), "Default (350 ms)");
        assert_eq!(scroll_step_label(15), "150 ms");
        assert_eq!(scroll_step_label(100), "1 s");
        assert_eq!(scroll_step_label(150), "1.5 s");
        assert_eq!(scroll_step_label(250), "2.5 s");
        assert_eq!(scroll_step_label(125), "1.2 s");
        assert!(SCROLL_STEP_CHOICES.iter().all(|&s| s == 0 || (10..=250).contains(&s)));
    }

    /// The rules reach the GUI with each descriptor in the snapshot.
    #[test]
    fn snapshot_carries_the_rules() {
        let mut core = crate::DspiCore::new();
        core.cs.supported = true;
        core.cs.caps_version = 24;
        core.cs.types = vec![(0, 0, 0); 11];
        core.cs.nouns = radio();
        let s = core.cs_snapshot();
        assert_eq!(s["nouns"][92]["pageNoun"], true);
        assert_eq!(s["nouns"][92]["barAllowed"], true);
        assert_eq!(s["nouns"][92]["bindable"], false);
        assert_eq!(s["nouns"][84]["bindable"], true);
        assert_eq!(s["nouns"][84]["pageNoun"], false);
        assert_eq!(s["displayBar"], true);
        assert_eq!(s["displayScroll"], true);
        core.cs.nouns = plain();
        let s = core.cs_snapshot();
        assert_eq!(s["displayScroll"], false);
        assert_eq!(s["nouns"][92]["pageNoun"], false);
        // No display type below v14's type table: no bar, no scroll
        core.cs.nouns = radio();
        core.cs.types.truncate(8);
        let s = core.cs_snapshot();
        assert_eq!((s["displayBar"].as_bool(), s["displayScroll"].as_bool()), (Some(false), Some(false)));
    }

    /// macOS `testTermNounsHaveAReadableValue`.
    #[test]
    fn automations_watch_what_an_indicator_shows() {
        let t = radio();
        for n in [107, 108, 110, 2, 28, 7, 6] {
            assert!(is_watchable(n, &t), "noun {n}");
        }
        for n in [52, 109, 48, 81, 87, 56, 200] {
            assert!(!is_watchable(n, &t), "noun {n}");
        }
    }

    #[test]
    fn catalog_json_shape() {
        let c = catalog_json();
        assert_eq!(c["names"].as_array().unwrap().len(), noun::COUNT);
        assert_eq!(c["names"][8], "Clear Clipping");
        assert_eq!(c["indicatorNames"][8], "Clipping");
        assert_eq!(c["indicatorNames"][52], "Running Automation");
        assert_eq!(c["enumLabels"]["80"][0], "0.67 ms");
        assert_eq!(c["btCommands"]["86"], "Play/Pause");
        let fams = c["categories"].as_array().unwrap();
        assert_eq!(fams[10]["name"], "Device");
        assert_eq!(fams[11]["name"], "Bluetooth");
        assert_eq!((fams[11]["enable"].clone(), fams[10]["enable"].clone()), (json!(99), json!(-1)));
        assert_eq!(fams[1]["enable"], 3);
        assert_eq!((c["pageLabels"][1].clone(), c["pageLabels"][115].clone()), (json!("Max Volume"), json!("Tone Mode")));
    }
}
