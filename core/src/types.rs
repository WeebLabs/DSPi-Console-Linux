//! Shared types with C-compatible representations for FFI.
//!
//! Channel indices everywhere in the core are firmware *wire* indices
//! (unified channel model, wire format V16+):
//! `[ inputs 0..num_input_channels-1 ][ outputs num_input_channels.. ]`.
//! RP2040 has 2 inputs + 4 outputs (6 channels), RP2350 8 inputs + 8 outputs
//! (16 channels). Output-relative commands (matrix, output gain/mute/delay,
//! limiter) take an output index 0..num_output_channels-1 instead.

// ── Filter types (firmware config.h `enum FilterType`) ─────────────────
//
// Value space: 0..13 PEQ types, 14..31 reserved, 32..63 crossover types
// (only valid in crossover bands), 64+ reserved.

pub const FILTER_FLAT: u8 = 0;
pub const FILTER_PEAKING: u8 = 1;
pub const FILTER_LOWSHELF: u8 = 2;
pub const FILTER_HIGHSHELF: u8 = 3;
pub const FILTER_LOWPASS: u8 = 4;
pub const FILTER_HIGHPASS: u8 = 5;
pub const FILTER_NOTCH: u8 = 6;
/// Second-order (RBJ) all-pass.
pub const FILTER_ALLPASS: u8 = 7;
/// First-order all-pass: frequency only.
pub const FILTER_ALLPASS1: u8 = 8;
/// First-order low shelf: frequency + gain, no Q.
pub const FILTER_LOWSHELF1: u8 = 9;
/// First-order high shelf: frequency + gain, no Q.
pub const FILTER_HIGHSHELF1: u8 = 10;
/// Linkwitz Transform: freq = f0, q = Q0, gain carries fp in Hz, qp = target Q.
pub const FILTER_LINKWITZ_TRANSFORM: u8 = 11;
/// First-order low pass (6 dB/oct): frequency only.
pub const FILTER_LOWPASS1: u8 = 12;
/// First-order high pass (6 dB/oct): frequency only.
pub const FILTER_HIGHPASS1: u8 = 13;

/// First crossover type (LR2 LP). Crossover types run 32..=63:
/// LR2/4/6/8 = 32..39, Butterworth 1..8 = 40..55, Bessel 2/4/6/8 = 56..63,
/// each pair LP = even, HP = odd.
pub const FILTER_XOVER_FIRST: u8 = 32;
pub const FILTER_XOVER_LAST: u8 = 63;

/// True for a PEQ filter type (anything below the crossover block).
pub fn filter_is_peq(t: u8) -> bool {
    t < FILTER_XOVER_FIRST
}

/// True for a crossover filter type (32..=63).
pub fn filter_is_crossover(t: u8) -> bool {
    (FILTER_XOVER_FIRST..=FILTER_XOVER_LAST).contains(&t)
}

/// Crossover family, matching firmware `XoverFamily`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XoverFamily {
    LinkwitzRiley,
    Butterworth,
    Bessel,
}

/// Decode a crossover type into (family, order, is_high_pass).
pub fn crossover_meta(t: u8) -> Option<(XoverFamily, u8, bool)> {
    if !filter_is_crossover(t) {
        return None;
    }
    let rel = t - FILTER_XOVER_FIRST;
    let hp = rel & 1 == 1;
    let pair = rel / 2;
    Some(match pair {
        0..=3 => (XoverFamily::LinkwitzRiley, (pair + 1) * 2, hp),
        4..=11 => (XoverFamily::Butterworth, pair - 3, hp),
        _ => (XoverFamily::Bessel, (pair - 11) * 2, hp),
    })
}

/// Default Q (Butterworth), also the Linkwitz Transform target-Q default.
pub const DEFAULT_Q: f32 = 0.707;

/// Parameters for a single filter band (PEQ or crossover).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FilterParams {
    /// Firmware filter type (`FILTER_*`).
    pub filter_type: u8,
    /// User bypass: the band keeps its settings but is not processed.
    pub bypass: bool,
    pub freq: f32,
    pub q: f32,
    /// Gain in dB; for the Linkwitz Transform, the target frequency fp in Hz.
    pub gain: f32,
    /// Linkwitz Transform target Q (ignored by every other type).
    pub qp: f32,
}

impl Default for FilterParams {
    fn default() -> Self {
        Self {
            filter_type: FILTER_FLAT,
            bypass: false,
            freq: 1000.0,
            q: DEFAULT_Q,
            gain: 0.0,
            qp: DEFAULT_Q,
        }
    }
}

impl PartialEq for FilterParams {
    fn eq(&self, other: &Self) -> bool {
        self.filter_type == other.filter_type
            && self.bypass == other.bypass
            && self.freq == other.freq
            && self.q == other.q
            && self.gain == other.gain
            && (self.filter_type != FILTER_LINKWITZ_TRANSFORM || self.qp == other.qp)
    }
}

impl FilterParams {
    /// Wire encoding of the LT target Q: round(qp × 512), 0 for every other type.
    pub fn qp_x512(&self) -> u16 {
        if self.filter_type == FILTER_LINKWITZ_TRANSFORM {
            (self.qp.clamp(0.1, 20.0) * 512.0).round() as u16
        } else {
            0
        }
    }

    /// Decode a wire `qp_x512`; 0 selects the 0.707 default.
    pub fn decode_qp(raw: u16) -> f32 {
        if raw == 0 {
            DEFAULT_Q
        } else {
            raw as f32 / 512.0
        }
    }
}

/// External-clock lock of the I2S input in slave mode, or of the ADAT input.
/// state: I2S 0 inactive, 1 acquiring, 2 relocking, 3 locked;
///        ADAT 0 inactive, 1 acquiring, 2 syncing, 3 locked, 4 relocking.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InputLockStatus {
    pub state: u8,
    /// 0 = master (DSPi drives the clock), 1 = slave.
    pub clock_mode: u8,
    /// Rate locked to (Hz, 0 until locked) and the raw measurement.
    pub detected_rate: u32,
    pub measured_hz: u32,
    /// ADAT: the rate is supported (44.1/48 kHz).
    pub rate_ok: bool,
    /// Locks and lock losses since the input started (saturate at 255).
    pub lock_count: u8,
    pub loss_count: u8,
}

/// ADAT bulk output state (OUTPUT.ADAT_TX_STATUS, RP2350).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AdatOutStatus {
    pub enabled: bool,
    /// Streaming now (suspended above 48 kHz).
    pub active: bool,
    pub pin: u8,
    pub rate_ok: bool,
    pub resync_count: u16,
    pub slip_count: u16,
}

/// LG Sound Sync live state (INPUT.LG_SOUND_SYNC_STATUS).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LgStatus {
    pub enabled: bool,
    /// An LG TV's volume signalling is being decoded.
    pub present: bool,
    /// TV volume 0..100; 0xFF until one has been decoded.
    pub volume: u8,
    pub muted: bool,
}

/// UART control interface config (XPORT.UART_CONFIG). Device-level,
/// stored in the flash directory, not in the bulk image.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UartConfig {
    pub enabled: bool,
    pub tx_pin: u8,
    pub rx_pin: u8,
    /// Push change notifications to the controller.
    pub notify: bool,
    pub baud: u32,
}

impl Default for UartConfig {
    fn default() -> Self {
        Self { enabled: false, tx_pin: 16, rx_pin: 17, notify: false, baud: 115_200 }
    }
}

impl UartConfig {
    pub fn parse(d: &[u8]) -> Option<Self> {
        (d.len() >= 8).then(|| Self {
            enabled: d[0] != 0, tx_pin: d[1], rx_pin: d[2], notify: d[3] != 0, baud: u32::from_le_bytes([d[4], d[5], d[6], d[7]]),
        })
    }
    pub fn encode(&self) -> [u8; 8] {
        let b = self.baud.to_le_bytes();
        [self.enabled as u8, self.tx_pin, self.rx_pin, self.notify as u8, b[0], b[1], b[2], b[3]]
    }
}

/// I2C target control interface config (XPORT.I2C_CONFIG).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct I2cConfig {
    pub enabled: bool,
    pub sda_pin: u8,
    pub scl_pin: u8,
    /// 7-bit target address, 0x08..0x77.
    pub address: u8,
}

impl Default for I2cConfig {
    fn default() -> Self {
        Self { enabled: false, sda_pin: 18, scl_pin: 19, address: 0x42 }
    }
}

impl I2cConfig {
    pub fn parse(d: &[u8]) -> Option<Self> {
        (d.len() >= 4).then(|| Self { enabled: d[0] != 0, sda_pin: d[1], scl_pin: d[2], address: d[3] })
    }
    pub fn encode(&self) -> [u8; 8] {
        [self.enabled as u8, self.sda_pin, self.scl_pin, self.address, 0, 0, 0, 0]
    }
}

/// Control interface outcome and run state (XPORT.STATUS).
/// `*_last_status`: 0 OK, 1 invalid pin, 2 pin in use, 5 invalid parameter.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CtrlIfaceStatus {
    pub uart_last_status: u8,
    pub uart_live: bool,
    pub i2c_last_status: u8,
    pub i2c_live: bool,
    pub protocol_version: u8,
}

/// Live upmixer state (FX.UPMIX_STATUS).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UpmixStatus {
    /// True while the upmixer is processing audio.
    pub active: bool,
    /// Why it is idle (firmware upmix.h): 0 active, 1 disabled, 2 no profile
    /// serves this input count, 3 rate above 48 kHz, 4 source absent, 5 fading
    /// out, 6 nothing routed.
    pub parked_reason: u8,
    /// Running L/R correlation, -1..1 (0 with a passive centre).
    pub correlation: f32,
    pub balance: f32,
    /// Current gains of the derived channels, 0..1.
    pub center_gain: f32,
    pub ls_gain: f32,
    pub rs_gain: f32,
    /// The profile running (wire V35+), -1 for none.
    pub active_profile: i8,
    /// Bit g: generated channel g passed 0 dBFS before its trim in the last second.
    pub gen_clip: u8,
    /// Peak of each generated channel in the last packet, 0..1.
    pub gen_peak: [f32; 7],
}

/// One upmixer profile as the GUI sees it (both v1 and v2 parts).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UpmixProfileInfo {
    /// By `UPMIX_PARAM_*` id, 0..17 (14/15 sources, 16 counts mask, 17 back offset ms).
    pub params: [f32; 18],
    /// Per generated channel (Front A, Front B, Centre, Side A, Side B, Back A, Back B).
    pub route_mask: [u16; 7],
    pub route_trim_db: [f32; 7],
    pub route_invert: [bool; 7],
}

/// INPUT.SPDIF_RX_BITSTREAM_STATUS: the S/PDIF receiver's IEC 61937 view.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpdifBitstreamStatus {
    /// `SPDIF_FORMAT_*`.
    pub format: u8,
    /// IEC 61937 data type, 0xFF none.
    pub data_type: u8,
    pub muted: bool,
    /// `SPDIF_BS_FLAG_*`.
    pub flags: u8,
    pub burst_length: u16,
    pub burst_period: u16,
    pub burst_count: u32,
    pub decode_cpu_pct: u8,
    /// AC-3: the stream's dialnorm field (0 = -31 dB, n = -n dB); DTS: attenuation in dB.
    pub dialnorm: u8,
    /// liba52 acmod (low nibble) plus 0x10 for LFE.
    pub acmod_flags: u8,
    pub late_blocks: u8,
}

impl Default for SpdifBitstreamStatus {
    fn default() -> Self {
        Self {
            format: 0, data_type: 0xFF, muted: false, flags: 0, burst_length: 0, burst_period: 0,
            burst_count: 0, decode_cpu_pct: 0, dialnorm: 0, acmod_flags: 0, late_blocks: 0,
        }
    }
}

impl SpdifBitstreamStatus {
    pub fn parse(d: &[u8]) -> Option<Self> {
        if d.len() < 16 {
            return None;
        }
        let u16_at = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]);
        Some(Self {
            format: d[0],
            data_type: d[1],
            muted: d[2] != 0,
            flags: d[3],
            burst_length: u16_at(4),
            burst_period: u16_at(6),
            burst_count: u32::from_le_bytes([d[8], d[9], d[10], d[11]]),
            decode_cpu_pct: d[12],
            dialnorm: d[13],
            acmod_flags: d[14],
            late_blocks: d[15],
        })
    }

    /// Fold in a SPDIF_FORMAT notification's four state bytes. A return to
    /// PCM also clears the codec fields, which the firmware zeroes when the
    /// decoder resets (macOS `SpdifBitstreamStatus.apply`).
    pub fn apply(&mut self, format: u8, data_type: u8, muted: bool, flags: u8) {
        self.format = format;
        self.data_type = data_type;
        self.muted = muted;
        self.flags = flags;
        if format == 0 && !muted {
            self.decode_cpu_pct = 0;
            self.dialnorm = 0;
            self.acmod_flags = 0;
            self.late_blocks = 0;
        }
    }

    /// Inputs 1-6 carry decoded audio.
    pub fn is_decoding(&self) -> bool {
        self.flags & 0x04 != 0
    }
}

/// System status from the device (MEAS.LEVELS).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SystemStatus {
    /// Peak level per wire channel, 0.0..1.0.
    pub peaks: [f32; MAX_CHANNELS],
    pub cpu0: u8,
    pub cpu1: u8,
    /// Sticky clip flags, one bit per wire channel.
    pub clip_flags: u32,
    /// Live active input channel count (source-aware).
    pub active_input_channels: u8,
    pub num_channels: u8,
}

impl Default for SystemStatus {
    fn default() -> Self {
        Self {
            peaks: [0.0; MAX_CHANNELS],
            cpu0: 0,
            cpu1: 0,
            clip_flags: 0,
            active_input_channels: 0,
            num_channels: 0,
        }
    }
}

/// Information about a discovered DSPi device.
#[repr(C)]
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    /// NUL-terminated ASCII serial number.
    pub serial: [u8; 64],
    pub serial_len: u32,
    pub location_id: u32,
}

impl DeviceInfo {
    pub fn serial_str(&self) -> &str {
        let len = self.serial_len as usize;
        std::str::from_utf8(&self.serial[..len]).unwrap_or("")
    }
}

/// Platform and firmware identification (SYS.PLATFORM, 7-byte reply).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlatformInfo {
    /// 0 = RP2040, 1 = RP2350.
    pub platform_id: u8,
    pub num_output_channels: u8,
    pub fw_major: u8,
    pub fw_minor: u8,
    pub fw_patch: u8,
    /// Pre-release ordinal: 0 = final release, N = beta N.
    pub fw_beta: u8,
}

/// Preset directory (STORE.DIRECTORY, 5-byte reply).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct PresetDirectory {
    /// Bitmask of occupied preset slots (10 slots).
    pub occupied_mask: u16,
    /// 0 = load the specified default slot, 1 = load the last active slot.
    pub startup_mode: u8,
    pub default_slot: u8,
    pub last_active: u8,
}

/// Rows of RADIO.WL_SOURCES.
pub const WIRELESS_SOURCE_BLUETOOTH: u8 = 0;
pub const WIRELESS_SOURCE_AIRPLAY: u8 = 1;
pub const WIRELESS_SOURCE_VBAN: u8 = 2;
pub const WIRELESS_SOURCE_COUNT: usize = 3;

// `WirelessSource.settings` and `.stored`
pub const WIRELESS_ENABLED: u8 = 1;
/// Discoverable and connectable: Bluetooth only.
pub const WIRELESS_DISCOVERABLE: u8 = 2;
pub const WIRELESS_CONNECTABLE: u8 = 4;
/// Reachable whatever the input; a sender starting a stream takes the input.
pub const WIRELESS_AUTO_SWITCH: u8 = 8;

// `WirelessSource.caps`
pub const WIRELESS_CAP_BUILT: u8 = 1;
pub const WIRELESS_CAP_AUTO_SWITCH: u8 = 2;
pub const WIRELESS_CAP_DISCOVERABLE: u8 = 4;
/// An input on this platform.
pub const WIRELESS_CAP_INPUT: u8 = 8;

/// One input the radio provides (RADIO.WL_SOURCES).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WirelessSource {
    /// `WIRELESS_*` in effect, a queued change included.
    pub settings: u8,
    /// `WIRELESS_*` in flash.
    pub stored: u8,
    /// `WIRELESS_CAP_*`.
    pub caps: u8,
    /// 1 the input, 2 reachable or advertised, 4 a stream plays, 8 a return is
    /// armed, 16 a sender waits for the input switch.
    pub live: u8,
    /// A write of this row is still queued.
    pub queued: bool,
}

impl WirelessSource {
    pub(crate) const OFF: WirelessSource = WirelessSource { settings: 0, stored: 0, caps: 0, live: 0, queued: false };

    /// The rows of a WL_SOURCES reply (count, row size, flags, queued bits,
    /// then the rows); None for a reply this app cannot read.
    pub fn table(d: &[u8]) -> Option<[WirelessSource; WIRELESS_SOURCE_COUNT]> {
        let (rows, size) = (*d.first()? as usize, *d.get(1)? as usize);
        if size < 4 || d.len() < 4 + rows * size {
            return None;
        }
        let mut out = [Self::OFF; WIRELESS_SOURCE_COUNT];
        for (k, w) in out.iter_mut().enumerate().take(rows) {
            let r = &d[4 + k * size..];
            *w = WirelessSource { settings: r[0], stored: r[1], caps: r[2], live: r[3], queued: d[3] & (1 << k) != 0 };
        }
        Some(out)
    }

    pub fn is_input(&self) -> bool {
        self.caps & (WIRELESS_CAP_BUILT | WIRELESS_CAP_INPUT) == WIRELESS_CAP_BUILT | WIRELESS_CAP_INPUT
    }
}

/// OUTPUT.LATENCY_STATUS (12 bytes): the requested and effective output
/// latency option, and the ring target and stream batch it runs with now.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LatencyStatus {
    /// The stored option id (1..7; 0 never valid).
    pub requested_id: u8,
    /// The option the outputs run as now (source, rate and PWM applied).
    pub effective_id: u8,
    pub effective_us: u16,
    pub target_frames: u16,
    pub batch_frames: u16,
    /// A new option is stored but not yet applied.
    pub pending: bool,
    pub option_count: u8,
}

impl LatencyStatus {
    pub fn parse(d: &[u8]) -> Option<Self> {
        if d.len() < 12 {
            return None;
        }
        Some(Self {
            requested_id: d[0],
            effective_id: d[1],
            effective_us: u16::from_le_bytes([d[2], d[3]]),
            target_frames: u16::from_le_bytes([d[4], d[5]]),
            batch_frames: u16::from_le_bytes([d[6], d[7]]),
            pending: d[8] != 0,
            option_count: d[9],
        })
    }
}

/// Option needs a sample-stream input (USB runs it as a higher one).
pub const LATENCY_FLAG_STREAM_ONLY: u8 = 0x01;
/// Option refused while any output slot is PWM.
pub const LATENCY_FLAG_NOT_PWM: u8 = 0x02;
/// Option runs as itself on the active source.
pub const LATENCY_FLAG_AVAILABLE: u8 = 0x80;
/// The firmware's default option (4 ms).
pub const LATENCY_DEFAULT_ID: u8 = 5;
/// Room for the option table (the firmware has 7).
pub const MAX_LATENCY_OPTIONS: usize = 8;

/// One OUTPUT.LATENCY_OPTIONS entry (8 bytes on the wire).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LatencyOption {
    pub id: u8,
    /// `LATENCY_FLAG_*`.
    pub flags: u8,
    /// Nominal ring fill target.
    pub latency_us: u16,
    pub batch_us: u16,
    /// What selecting it gives now (source and rate applied).
    pub effective_us: u16,
}

impl LatencyOption {
    /// The table in an OUTPUT.LATENCY_OPTIONS reply, at most `MAX_LATENCY_OPTIONS`.
    pub fn table(d: &[u8]) -> Vec<Self> {
        d.chunks_exact(8)
            .take(MAX_LATENCY_OPTIONS)
            .map(|c| Self {
                id: c[0],
                flags: c[1],
                latency_us: u16::from_le_bytes([c[2], c[3]]),
                batch_us: u16::from_le_bytes([c[4], c[5]]),
                effective_us: u16::from_le_bytes([c[6], c[7]]),
            })
            .collect()
    }
}

/// Stored name size (device and input source names), NUL padded.
pub const NAME_LEN: usize = 32;
/// Input source name slots (sources 0..7; 7 is Bluetooth on radio builds).
pub const SOURCE_NAME_SLOTS: usize = 8;

/// What the device can store and the front panel can draw: printable ASCII,
/// at most 31 characters (macOS `sanitizeInputSourceName`).
pub fn sanitize_name(name: &str) -> String {
    name.chars().filter(|c| (' '..='~').contains(c)).take(NAME_LEN - 1).collect()
}

/// A stored 32-byte name: up to the first NUL, ASCII only.
pub fn decode_name(d: &[u8]) -> [u8; NAME_LEN] {
    let mut out = [0u8; NAME_LEN];
    for (o, &b) in out.iter_mut().zip(d.iter().take(NAME_LEN - 1).take_while(|&&b| b != 0)) {
        *o = if (32..127).contains(&b) { b } else { b'?' };
    }
    out
}

/// Maximum channels in the wire format (inputs + outputs, RP2350).
pub const MAX_CHANNELS: usize = 16;
/// Maximum input channels (RP2350).
pub const MAX_INPUTS: usize = 8;
/// Maximum output channels (RP2350).
pub const MAX_OUTPUTS: usize = 8;
/// PEQ bands per channel that the firmware processes.
pub const BANDS_PER_CHANNEL: usize = 10;
/// PEQ band storage per channel in the wire layout.
pub const FIRMWARE_BANDS_PER_CHANNEL: usize = 12;
/// Crossover bands per output channel.
pub const MAX_XOVER_BANDS: usize = 4;
/// Wire band index of crossover band 0 (crossover bands are 20..23).
pub const XOVER_BAND_BASE: u8 = 20;
/// Maximum preset slots.
pub const MAX_PRESETS: usize = 10;
/// Channel / preset name buffer size.
pub const CHANNEL_NAME_LEN: usize = 32;
/// Physical output pin slots (4 on RP2350, 2 on RP2040), each a stereo
/// S/PDIF, I2S or PWM output.
pub const MAX_PHYSICAL_OUTPUTS: usize = 4;

/// Master volume mute sentinel (true −∞).
pub const MASTER_VOL_MUTE_DB: f32 = -128.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_status_and_options_decode() {
        let s = LatencyStatus::parse(&[5, 4, 0xB8, 0x0B, 192, 0, 16, 0, 1, 7, 0, 0]).unwrap();
        assert_eq!((s.requested_id, s.effective_id, s.effective_us, s.target_frames, s.batch_frames, s.pending, s.option_count),
                   (5, 4, 3000, 192, 16, true, 7));
        assert!(LatencyStatus::parse(&[0; 11]).is_none());
        let t = LatencyOption::table(&[1, 0x83, 0x9E, 0x02, 0x4D, 0x01, 0xA0, 0x0F, 5, 0x80, 0xA0, 0x0F, 0xE8, 0x03, 0xA0, 0x0F, 9]);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0], LatencyOption { id: 1, flags: 0x83, latency_us: 670, batch_us: 333, effective_us: 4000 });
        assert_eq!(t[1].id, 5);
    }

    #[test]
    fn names_are_sanitized_and_decoded() {
        assert_eq!(sanitize_name("Büro\tTV"), "BroTV");
        assert_eq!(sanitize_name(&"x".repeat(40)).len(), 31);
        let mut d = [0u8; 32];
        d[..3].copy_from_slice(b"Den");
        assert_eq!(&decode_name(&d)[..4], b"Den\0");
        assert_eq!(decode_name(&[0xFF, b'a', 0, b'b'])[..3], [b'?', b'a', 0]);
    }

    #[test]
    fn crossover_meta_decodes_table() {
        assert_eq!(crossover_meta(32), Some((XoverFamily::LinkwitzRiley, 2, false)));
        assert_eq!(crossover_meta(39), Some((XoverFamily::LinkwitzRiley, 8, true)));
        assert_eq!(crossover_meta(40), Some((XoverFamily::Butterworth, 1, false)));
        assert_eq!(crossover_meta(55), Some((XoverFamily::Butterworth, 8, true)));
        assert_eq!(crossover_meta(56), Some((XoverFamily::Bessel, 2, false)));
        assert_eq!(crossover_meta(63), Some((XoverFamily::Bessel, 8, true)));
        assert_eq!(crossover_meta(13), None);
        assert_eq!(crossover_meta(64), None);
    }
}

// ═══════════════════════════════════════════════════════════════════
// Channel links (firmware channel_links.h)
// ═══════════════════════════════════════════════════════════════════

pub const MAX_CHANNEL_LINKS: usize = 12;
pub const LINK_NAME_LEN: usize = 16;

/// Settings a link shares.
pub const LINK_S_EQ: u8 = 0x01;
pub const LINK_S_XOVER: u8 = 0x02;
pub const LINK_S_GAIN: u8 = 0x04;
pub const LINK_S_MUTE: u8 = 0x08;
pub const LINK_S_DELAY: u8 = 0x10;
/// What input channels can share.
pub const LINK_S_INPUTS: u8 = LINK_S_EQ | LINK_S_GAIN;
pub const LINK_S_OUTPUTS: u8 = LINK_S_INPUTS | LINK_S_XOVER | LINK_S_MUTE | LINK_S_DELAY;
/// Settings that may keep their differences and move together.
pub const LINK_S_KEEPABLE: u8 = LINK_S_GAIN | LINK_S_DELAY;

/// One link; `channels == 0` is an empty entry.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelLink {
    /// Bit c = wire channel c (inputs first).
    pub channels: u16,
    /// `LINK_S_*`.
    pub settings: u8,
    /// `LINK_S_KEEPABLE` bits that move together instead of matching.
    pub keep: u8,
    /// Bit b = PEQ band b; 0 without `LINK_S_EQ`.
    pub eq_bands: u16,
    pub reserved: u16,
    /// NUL padded; empty lets the app name the link from its channels.
    pub name: [u8; LINK_NAME_LEN],
}

impl ChannelLink {
    /// Decode a 24-byte record (`r` must hold at least that).
    pub fn parse(r: &[u8]) -> Self {
        let u16_at = |o: usize| u16::from_le_bytes([r[o], r[o + 1]]);
        let mut name = [0u8; LINK_NAME_LEN];
        name.copy_from_slice(&r[8..8 + LINK_NAME_LEN]);
        Self { channels: u16_at(0), settings: r[2], keep: r[3], eq_bands: u16_at(4), reserved: u16_at(6), name }
    }

    pub fn record(&self) -> [u8; 24] {
        let mut r = [0u8; 24];
        r[0..2].copy_from_slice(&self.channels.to_le_bytes());
        r[2] = self.settings;
        r[3] = self.keep;
        r[4..6].copy_from_slice(&self.eq_bands.to_le_bytes());
        r[6..8].copy_from_slice(&self.reserved.to_le_bytes());
        r[8..].copy_from_slice(&self.name);
        r
    }
}
