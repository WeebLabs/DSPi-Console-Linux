//! Device ids, parameter ids, the bulk parameter wire format, and packet
//! encoding. The vendor commands themselves are in `registry` (generated
//! from `protocol/dspi_commands.json`).
//!
//! Mirrors firmware `config.h` and `bulk_params.h` (wire format V38,
//! firmware 1.1.7). All multi-byte fields are little-endian.

use crate::registry::{vc, VendorCommand};
use crate::state::DspState;
use crate::types::*;

// ── USB Device IDs ──────────────────────────────────────────────────

/// DSPi vendor ID. Firmware moved from 0x2E8A (Raspberry Pi's, still used by
/// the RP2040/RP2350 ROM bootloader) to 0x2E8B in May 2026.
pub const VENDOR_ID: u16 = 0x2e8b;
/// Vendor ID used by firmware before the change; still recognised so an old
/// device shows up and can be told it needs a firmware update.
pub const LEGACY_VENDOR_ID: u16 = 0x2e8a;
pub const PRODUCT_ID: u16 = 0xfeaa;

/// Vendor interface number (WinUSB / WCID interface).
pub const VENDOR_INTERFACE: u8 = 2;

// ── bmRequestType ───────────────────────────────────────────────────

/// Host→Device | Vendor | Interface
pub const REQ_TYPE_OUT: u8 = 0x41;
/// Device→Host | Vendor | Interface
pub const REQ_TYPE_IN: u8 = 0xC1;

// ── Parameter ids ───────────────────────────────────────────────────

/// Psybass parameter ids for `set_psybass_param` (host-side, not wire values).
pub const PSYBASS_PARAM_CUTOFF: u8 = 0;
pub const PSYBASS_PARAM_HARMONICS: u8 = 1;
pub const PSYBASS_PARAM_DRIVE: u8 = 2;
pub const PSYBASS_PARAM_CHARACTER: u8 = 3;
pub const PSYBASS_PARAM_ORIGINAL: u8 = 4;

/// Tube parameter indices (the firmware's own; one FX.TUBE_* command each).
/// Every value travels as a float, enums and flags included.
pub const TUBE_PARAM_ENABLED: u8 = 0;
pub const TUBE_PARAM_MASK: u8 = 1;
pub const TUBE_PARAM_TYPE: u8 = 2;
pub const TUBE_PARAM_DRIVE: u8 = 3;
pub const TUBE_PARAM_BIAS: u8 = 4;
pub const TUBE_PARAM_ASYM: u8 = 5;
pub const TUBE_PARAM_HARDNESS: u8 = 6;
pub const TUBE_PARAM_SAG: u8 = 7;
pub const TUBE_PARAM_RECTIFIER: u8 = 8;
pub const TUBE_PARAM_XFMR: u8 = 9;
pub const TUBE_PARAM_DAMPING: u8 = 10;
pub const TUBE_PARAM_RESONANCE: u8 = 11;
pub const TUBE_PARAM_MIX: u8 = 12;
pub const TUBE_PARAM_TRIM: u8 = 13;
pub const TUBE_PARAM_COUNT: usize = 14;
pub(crate) const TUBE_LIMITS: [(f32, f32); TUBE_PARAM_COUNT] = [
    (0.0, 1.0), (0.0, 65535.0), (0.0, 16.0), (-30.0, 24.0), (-100.0, 100.0), (-12.0, 12.0),
    (0.0, 100.0), (0.0, 100.0), (0.0, 3.0), (0.0, 1.0), (1.0, 20.0), (30.0, 150.0),
    (0.0, 100.0), (-12.0, 12.0),
];
pub(crate) const TUBE_DEFAULTS: [f32; TUBE_PARAM_COUNT] =
    [0.0, 65535.0, 1.0, -12.0, 10.0, 3.0, 40.0, 15.0, 1.0, 1.0, 2.0, 95.0, 100.0, 0.0];
/// Bias, asymmetry, knee hardness and sag of tube types 1..16 (type 0 is
/// Custom). Choosing a type copies its row; editing one of them makes it Custom.
pub(crate) const TUBE_ROWS: [[f32; 4]; 16] = [
    [10.0, 3.0, 40.0, 15.0], [8.0, 3.0, 35.0, 12.0], [5.0, 2.0, 55.0, 10.0], [7.0, 4.0, 25.0, 15.0],
    [5.0, 5.0, 20.0, 8.0], [7.0, 6.0, 15.0, 10.0], [10.0, 3.0, 30.0, 15.0], [3.0, 2.0, 60.0, 5.0],
    [2.0, 0.0, 75.0, 12.0], [3.0, 1.0, 65.0, 15.0], [0.0, 0.0, 50.0, 25.0], [0.0, 0.0, 60.0, 30.0],
    [0.0, 0.0, 55.0, 18.0], [0.0, 0.0, 35.0, 30.0], [0.0, 0.0, 45.0, 10.0], [12.0, 6.0, 10.0, 12.0],
];

/// The FX.TUBE_* command of each `TUBE_PARAM_*` index.
pub(crate) const TUBE_COMMANDS: [VendorCommand; TUBE_PARAM_COUNT] = [
    vc::FX::TUBE_ENABLE, vc::FX::TUBE_OUTPUT_MASK, vc::FX::TUBE_TYPE, vc::FX::TUBE_DRIVE,
    vc::FX::TUBE_BIAS, vc::FX::TUBE_ASYM, vc::FX::TUBE_HARDNESS, vc::FX::TUBE_SAG,
    vc::FX::TUBE_RECTIFIER, vc::FX::TUBE_XFMR_ENABLE, vc::FX::TUBE_XFMR_DAMPING,
    vc::FX::TUBE_XFMR_RES, vc::FX::TUBE_MIX, vc::FX::TUBE_TRIM,
];

/// Subharmonic synth parameter ids for `set_subharm_param` (host-side; each
/// field has its own request).
pub const SUBHARM_PARAM_ENABLED: u8 = 0;
pub const SUBHARM_PARAM_MASK: u8 = 1;
pub const SUBHARM_PARAM_LOW: u8 = 2;
pub const SUBHARM_PARAM_HIGH: u8 = 3;
pub const SUBHARM_PARAM_TOP: u8 = 4;
pub const SUBHARM_PARAM_BOOST: u8 = 5;
pub const SUBHARM_PARAM_SELECT: u8 = 6;
pub const SUBHARM_PARAM_DEPTH: u8 = 7;
pub const SUBHARM_PARAM_HOLD: u8 = 8;
pub const SUBHARM_PARAM_CEILING: u8 = 9;
pub const SUBHARM_PARAM_LINK: u8 = 10;
pub const SUBHARM_PARAM_COUNT: usize = 11;
pub(crate) const SUBHARM_COMMANDS: [VendorCommand; SUBHARM_PARAM_COUNT] = [
    vc::FX::SUBHARM_ENABLE, vc::FX::SUBHARM_MASK, vc::FX::SUBHARM_LOW, vc::FX::SUBHARM_HIGH,
    vc::FX::SUBHARM_TOP, vc::FX::SUBHARM_BOOST, vc::FX::SUBHARM_SELECT, vc::FX::SUBHARM_DEPTH,
    vc::FX::SUBHARM_HOLD, vc::FX::SUBHARM_CEILING, vc::FX::SUBHARM_LINK,
];
pub(crate) const SUBHARM_LIMITS: [(f32, f32); SUBHARM_PARAM_COUNT] = [
    (0.0, 1.0), (0.0, 65535.0), (-30.0, 12.0), (-30.0, 12.0), (-30.0, 12.0), (0.0, 6.0),
    (0.0, 2.0), (0.0, 100.0), (50.0, 400.0), (-40.0, 0.0), (0.0, 1.0),
];
pub(crate) const SUBHARM_DEFAULTS: [f32; SUBHARM_PARAM_COUNT] =
    [0.0, 65535.0, 0.0, 0.0, -30.0, 0.0, 0.0, 100.0, 150.0, 0.0, 1.0];

/// Upmixer parameter ids (the firmware's own; one FX.UPMIX_* command each, wValue = profile).
/// Centre mode: 0 passive, 1 adaptive, 2 off. Surround: 0 off, 1 passive, 2 adaptive.
pub const UPMIX_PARAM_ENABLED: u8 = 0;
pub const UPMIX_PARAM_CENTER_MODE: u8 = 1;
pub const UPMIX_PARAM_SURROUND_MODE: u8 = 2;
pub const UPMIX_PARAM_STRENGTH: u8 = 3;
pub const UPMIX_PARAM_WIDTH: u8 = 4;
pub const UPMIX_PARAM_THRESHOLD: u8 = 5;
pub const UPMIX_PARAM_ATTACK: u8 = 6;
pub const UPMIX_PARAM_RELEASE: u8 = 7;
pub const UPMIX_PARAM_DETECTOR_HPF: u8 = 8;
pub const UPMIX_PARAM_SURROUND_DELAY: u8 = 9;
pub const UPMIX_PARAM_SURROUND_HPF: u8 = 10;
pub const UPMIX_PARAM_SURROUND_LPF: u8 = 11;
pub const UPMIX_PARAM_DECORRELATION: u8 = 12;
pub const UPMIX_PARAM_PRESENCE: u8 = 13;
pub const UPMIX_PARAM_COUNT: usize = 14;
pub(crate) const UPMIX_LIMITS: [(f32, f32); UPMIX_PARAM_COUNT] = [
    (0.0, 1.0), (0.0, 2.0), (0.0, 2.0), (0.0, 100.0), (0.0, 100.0), (0.0, 95.0), (1.0, 500.0),
    (5.0, 2000.0), (20.0, 1000.0), (0.0, 20.0), (20.0, 2000.0), (1000.0, 20000.0), (0.0, 100.0),
    (-12.0, 12.0),
];
pub(crate) const UPMIX_DEFAULTS: [f32; UPMIX_PARAM_COUNT] =
    [0.0, 1.0, 2.0, 100.0, 25.0, 30.0, 10.0, 100.0, 200.0, 12.0, 300.0, 7000.0, 90.0, 0.0];

/// The v2 parameters of a profile (wire V35+), after the v1 ids: the two
/// source input channels, the input counts it serves (bit k = 2(k+1)
/// channels) and the back pair's arrival after the sides in ms.
pub const UPMIX_PARAM_SOURCE_A: u8 = 14;
pub const UPMIX_PARAM_SOURCE_B: u8 = 15;
pub const UPMIX_PARAM_ACTIVE_COUNTS: u8 = 16;
pub const UPMIX_PARAM_BACK_OFFSET: u8 = 17;
/// Every per-profile parameter id, v1 and v2.
pub const UPMIX_PROFILE_PARAM_COUNT: usize = 18;
/// Limits of ids 14-17 (macOS `UPMIX_BACK_OFFSET_MIN/MAX`; sources are input channels).
pub(crate) const UPMIX_EXT_LIMITS: [(f32, f32); 4] = [(0.0, 7.0), (0.0, 7.0), (0.0, 15.0), (0.0, 10.0)];

/// The FX.UPMIX_* command of each `UPMIX_PARAM_*` id (wValue = profile).
pub(crate) const UPMIX_COMMANDS: [VendorCommand; UPMIX_PROFILE_PARAM_COUNT] = [
    vc::FX::UPMIX_ENABLE, vc::FX::UPMIX_CENTER_MODE, vc::FX::UPMIX_SURROUND_MODE, vc::FX::UPMIX_STRENGTH,
    vc::FX::UPMIX_CENTER_WIDTH, vc::FX::UPMIX_THRESHOLD, vc::FX::UPMIX_ATTACK, vc::FX::UPMIX_RELEASE,
    vc::FX::UPMIX_DET_HPF, vc::FX::UPMIX_SUR_DELAY, vc::FX::UPMIX_SUR_HPF, vc::FX::UPMIX_SUR_LPF,
    vc::FX::UPMIX_DECORR, vc::FX::UPMIX_PRESENCE, vc::FX::UPMIX_SOURCE_A, vc::FX::UPMIX_SOURCE_B,
    vc::FX::UPMIX_ACTIVE_COUNTS, vc::FX::UPMIX_BACK_OFFSET,
];
/// Clamp range of any per-profile parameter id.
pub(crate) fn upmix_param_limits(id: usize) -> (f32, f32) {
    if id < UPMIX_PARAM_COUNT { UPMIX_LIMITS[id] } else { UPMIX_EXT_LIMITS[id - UPMIX_PARAM_COUNT] }
}

/// Stereo spatializer parameter ids (`set_spatial_param`); 3.. index
/// `DspState::spatial`. Mode: 0 width, 1 crosstalk cancellation.
pub const SPATIAL_PARAM_ENABLED: u8 = 0;
pub const SPATIAL_PARAM_MODE: u8 = 1;
pub const SPATIAL_PARAM_PAIRS: u8 = 2;
pub const SPATIAL_PARAM_WIDTH: u8 = 3;
pub const SPATIAL_PARAM_BASS_WIDTH: u8 = 4;
pub const SPATIAL_PARAM_SHELF: u8 = 5;
pub const SPATIAL_PARAM_SPAN: u8 = 6;
pub const SPATIAL_PARAM_ATTEN: u8 = 7;
pub const SPATIAL_PARAM_MID: u8 = 8;
pub const SPATIAL_PARAM_TRIM: u8 = 9;
/// Limits and defaults of the floats, by `DspState::spatial` index (macOS `SPATIAL_*`).
pub(crate) const SPATIAL_LIMITS: [(f32, f32); SPATIAL_PARAM_COUNT] =
    [(0.0, 200.0), (0.0, 200.0), (100.0, 1500.0), (5.0, 30.0), (2.5, 20.0), (0.0, 100.0), (-12.0, 0.0)];
pub const SPATIAL_DEFAULTS: [f32; SPATIAL_PARAM_COUNT] = [125.0, 150.0, 700.0, 10.0, 3.0, 100.0, 0.0];
pub(crate) const SPATIAL_FLOAT_COMMANDS: [VendorCommand; SPATIAL_PARAM_COUNT] = [
    vc::FX::SPATIAL_WIDTH, vc::FX::SPATIAL_BASS_WIDTH, vc::FX::SPATIAL_SHELF, vc::FX::SPATIAL_SPAN,
    vc::FX::SPATIAL_ATTEN, vc::FX::SPATIAL_MID, vc::FX::SPATIAL_TRIM,
];
pub const SPATIAL_CONFIG_SIZE: usize = 32;

/// AC-3 / DTS decode modes (INPUT.DECODE_CONFIG).
pub const DECODE_DRC_OFF: u8 = 0;
pub const DECODE_DRC_FULL: u8 = 1;
pub const DECODE_DRC_HALF: u8 = 2;
pub const DECODE_DIALNORM_IGNORE: u8 = 0;
pub const DECODE_DIALNORM_APPLY: u8 = 1;

/// IEC 61937 bitstream view (INPUT.SPDIF_RX_BITSTREAM_STATUS, 16 bytes).
pub const SPDIF_BITSTREAM_STATUS_SIZE: usize = 16;
/// `SpdifBitstreamStatus::format`.
pub const SPDIF_FORMAT_PCM: u8 = 0;
pub const SPDIF_FORMAT_AC3: u8 = 1;
pub const SPDIF_FORMAT_DTS: u8 = 2;
pub const SPDIF_FORMAT_OTHER: u8 = 3;
/// `SpdifBitstreamStatus::flags`.
pub const SPDIF_BS_FLAG_NON_AUDIO: u8 = 0x01;
pub const SPDIF_BS_FLAG_PC_ERROR: u8 = 0x02;
pub const SPDIF_BS_FLAG_DECODE_ACTIVE: u8 = 0x04;

/// Limiter parameter ids for `set_limiter_param` (one DYN.LIMITER_* command each).
pub const LIMITER_PARAM_ENABLED: u8 = 0;
pub const LIMITER_PARAM_THRESHOLD_DB: u8 = 1;
pub const LIMITER_PARAM_RELEASE_MS: u8 = 2;
pub const LIMITER_PARAM_LINK_GROUP: u8 = 3;
/// Output address meaning every output.
pub const LIMITER_ALL_OUTPUTS: u8 = 0xFF;

pub(crate) const LIMITER_COMMANDS: [VendorCommand; 4] =
    [vc::DYN::LIMITER_ENABLE, vc::DYN::LIMITER_THRESHOLD, vc::DYN::LIMITER_RELEASE, vc::DYN::LIMITER_LINK_GROUP];

// ── Status codes ────────────────────────────────────────────────────

pub const PIN_CONFIG_SUCCESS: u8 = 0x00;
pub const PIN_CONFIG_INVALID_PIN: u8 = 0x01;
pub const PIN_CONFIG_PIN_IN_USE: u8 = 0x02;
pub const PIN_CONFIG_INVALID_OUTPUT: u8 = 0x03;
pub const PIN_CONFIG_OUTPUT_ACTIVE: u8 = 0x04;
pub const PIN_CONFIG_INVALID_PARAM: u8 = 0x05;
/// Sent as the pin byte of any single-pin SET to restore the platform default.
pub const PIN_RESET_TO_DEFAULT: u8 = 0xFF;

pub const PRESET_OK: u8 = 0x00;
pub const PRESET_ERR_INVALID_SLOT: u8 = 0x01;
pub const PRESET_ERR_SLOT_EMPTY: u8 = 0x02;
pub const PRESET_ERR_CRC: u8 = 0x03;
pub const PRESET_ERR_FLASH_WRITE: u8 = 0x04;
/// Not a device code: the flow was refused the device lock (another console
/// holds it) and sent nothing (macOS `PRESET_STATUS_LOCKED`).
pub const PRESET_STATUS_LOCKED: u8 = 0xFE;

pub const FLASH_OK: u8 = 0;
pub const FLASH_ERR_WRITE: u8 = 1;
pub const FLASH_ERR_NO_DATA: u8 = 2;
pub const FLASH_ERR_CRC: u8 = 3;

// ── Firmware the core is built against ──────────────────────────────

/// Wire format this core reads and writes. The firmware applies a bulk image
/// only at its own version and full length.
pub const WIRE_FORMAT_VERSION: u8 = 38;

// ═══════════════════════════════════════════════════════════════════
// Bulk parameter wire format (WireBulkParams, V38)
// ═══════════════════════════════════════════════════════════════════

/// sizeof(WireBulkParams) at V38.
pub const BULK_PARAMS_SIZE: usize = 5920;

pub const OFF_HEADER: usize = 0;
pub const OFF_GLOBAL: usize = 16;
pub const OFF_CROSSFEED: usize = 32;
pub const OFF_LEGACY: usize = 48;
pub const OFF_DELAYS: usize = 64;
pub const OFF_CROSSPOINTS: usize = 128;
pub const OFF_OUTPUTS: usize = 640;
pub const OFF_PINS: usize = 736;
pub const OFF_EQ: usize = 752;
pub const OFF_CHANNEL_NAMES: usize = 3824;
pub const OFF_I2S: usize = 4336;
pub const OFF_LEVELLER: usize = 4352;
pub const OFF_PREAMP: usize = 4372;
pub const OFF_MASTER_VOLUME: usize = 4404;
pub const OFF_INPUT_CONFIG: usize = 4420;
pub const OFF_LG_SOUND_SYNC: usize = 4436;
pub const OFF_USER_VOLUME: usize = 4452;
pub const OFF_DAC_HW_MUTE: usize = 4468;
pub const OFF_CROSSOVER: usize = 4484;
pub const OFF_ADAT: usize = 5508;
pub const OFF_PSYBASS: usize = 5516;
pub const OFF_UPMIX: usize = 5540;
pub const OFF_SUBHARM: usize = 5584;
pub const OFF_TUBE: usize = 5620;
pub const OFF_LIMITER: usize = 5668;
/// Upmixer v2: profile 0's extension, profile 1's base, profile 1's extension.
pub const OFF_UPMIX2: usize = 5764;
pub const OFF_SPATIAL: usize = 5880;
/// AC-3 / DTS decode config (plus-one fields).
pub const OFF_DECODE: usize = 5912;

pub(crate) const BAND_SIZE: usize = 16;
const CROSSPOINT_SIZE: usize = 8;
const OUTPUT_SIZE: usize = 12;
const LIMITER_OUTPUT_SIZE: usize = 12;
pub const UPMIX2_SIZE: usize = 116;
pub const SPATIAL_PARAM_COUNT: usize = 7;

/// Input block switches (input_config.input_enable_p1 - 1, INPUT_ENABLE_*).
pub const INPUT_ENABLE_SPDIF: u8 = 1 << 0;
pub const INPUT_ENABLE_I2S: u8 = 1 << 1;
pub const INPUT_ENABLE_ADAT: u8 = 1 << 2;
/// InputSource values (firmware audio_input.h).
pub const INPUT_SOURCE_USB: u8 = 0;
pub const INPUT_SOURCE_SPDIF: u8 = 1;
pub const INPUT_SOURCE_I2S: u8 = 2;
pub const INPUT_SOURCE_ADAT: u8 = 3;
pub const INPUT_SOURCE_SPDIF2: u8 = 4;
pub const INPUT_SOURCE_BLUETOOTH: u8 = 7;
/// Highest InputSource value.
pub const INPUT_SOURCE_MAX: u8 = INPUT_SOURCE_BLUETOOTH;

/// S/PDIF input index (0-3) of an InputSource, None if it isn't S/PDIF.
pub fn spdif_index(source: u8) -> Option<u8> {
    match source {
        INPUT_SOURCE_SPDIF => Some(0),
        4..=6 => Some(source - INPUT_SOURCE_SPDIF2 + 1),
        _ => None,
    }
}

/// InputSource of S/PDIF input `index` (0-3).
pub fn spdif_source(index: u8) -> u8 {
    if index == 0 { INPUT_SOURCE_SPDIF } else { INPUT_SOURCE_SPDIF2 + index - 1 }
}

/// Output slot types (i2s_config.output_types, OUTPUT.TYPE).
pub const OUTPUT_TYPE_SPDIF: u8 = 0;
pub const OUTPUT_TYPE_I2S: u8 = 1;
pub const OUTPUT_TYPE_PWM: u8 = 2;

// ── Little-endian helpers ───────────────────────────────────────────

pub(crate) fn read_f32_le(data: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

pub(crate) fn read_u16_le(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

pub(crate) fn read_u32_le(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

pub(crate) fn write_f32_le(data: &mut [u8], offset: usize, val: f32) {
    data[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
}

pub(crate) fn write_u16_le(data: &mut [u8], offset: usize, val: u16) {
    data[offset..offset + 2].copy_from_slice(&val.to_le_bytes());
}

/// Why a bulk image was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkError {
    TooShort,
    /// Wire format older than the unified channel model, or newer than this core.
    UnsupportedVersion(u8),
}

fn parse_band(data: &[u8], off: usize) -> FilterParams {
    let filter_type = data[off];
    let qp_raw = read_u16_le(data, off + 2);
    FilterParams {
        filter_type,
        bypass: data[off + 1] == 1,
        freq: read_f32_le(data, off + 4),
        q: read_f32_le(data, off + 8),
        gain: read_f32_le(data, off + 12),
        qp: if filter_type == FILTER_LINKWITZ_TRANSFORM {
            FilterParams::decode_qp(qp_raw)
        } else {
            DEFAULT_Q
        },
    }
}

fn write_band(data: &mut [u8], off: usize, p: &FilterParams) {
    data[off] = p.filter_type;
    data[off + 1] = p.bypass as u8;
    write_u16_le(data, off + 2, p.qp_x512());
    write_f32_le(data, off + 4, p.freq);
    write_f32_le(data, off + 8, p.q);
    write_f32_le(data, off + 12, p.gain);
}

/// Decode a full V38 bulk image into `state`. The raw image is kept in
/// `state.bulk_raw` so bytes the core does not model round-trip intact.
pub fn decode_bulk(data: &[u8], state: &mut DspState) -> Result<(), BulkError> {
    if data.len() < BULK_PARAMS_SIZE {
        return Err(BulkError::TooShort);
    }
    let version = data[OFF_HEADER];
    // The firmware's SET rejects anything but its own version and length, so
    // a state read from another version could never be written back.
    if version != WIRE_FORMAT_VERSION {
        return Err(BulkError::UnsupportedVersion(version));
    }
    let d = data;
    let s = state;

    // Header
    s.format_version = version;
    s.platform_id = d[OFF_HEADER + 1];
    s.num_channels = d[OFF_HEADER + 2].min(MAX_CHANNELS as u8);
    s.num_output_channels = d[OFF_HEADER + 3].min(MAX_OUTPUTS as u8);
    s.num_input_channels = d[OFF_HEADER + 4].min(MAX_INPUTS as u8);

    // Global
    s.preamp_db = read_f32_le(d, OFF_GLOBAL);
    s.bypass = d[OFF_GLOBAL + 4] != 0;
    s.loudness_enabled = d[OFF_GLOBAL + 5] != 0;
    s.loudness_output_mask = read_u16_le(d, OFF_GLOBAL + 6);
    s.loudness_ref_spl = read_f32_le(d, OFF_GLOBAL + 8);
    s.loudness_intensity = read_f32_le(d, OFF_GLOBAL + 12);

    // Crossfeed
    s.crossfeed_enabled = d[OFF_CROSSFEED] != 0;
    s.crossfeed_preset = d[OFF_CROSSFEED + 1];
    s.crossfeed_itd = d[OFF_CROSSFEED + 2] != 0;
    s.crossfeed_output_pair_mask = d[OFF_CROSSFEED + 3];
    s.crossfeed_freq = read_f32_le(d, OFF_CROSSFEED + 4);
    s.crossfeed_feed = read_f32_le(d, OFF_CROSSFEED + 8);

    // Delays
    for ch in 0..MAX_CHANNELS {
        s.channel_delays[ch] = read_f32_le(d, OFF_DELAYS + ch * 4);
    }

    // Matrix crosspoints [input][output]
    for i in 0..MAX_INPUTS {
        for o in 0..MAX_OUTPUTS {
            let off = OFF_CROSSPOINTS + (i * MAX_OUTPUTS + o) * CROSSPOINT_SIZE;
            s.matrix_routing[i][o] = d[off] != 0;
            s.matrix_invert[i][o] = d[off + 1] != 0;
            s.matrix_gain[i][o] = read_f32_le(d, off + 4);
        }
    }

    // Outputs
    for o in 0..MAX_OUTPUTS {
        let off = OFF_OUTPUTS + o * OUTPUT_SIZE;
        s.output_enabled[o] = d[off] != 0;
        s.output_muted[o] = d[off + 1] != 0;
        s.output_gain_db[o] = read_f32_le(d, off + 4);
        s.output_delay_ms[o] = read_f32_le(d, off + 8);
    }

    // Pins: data (PWM left) pins, PWM right pins, PWM quality levels
    s.num_pin_outputs = d[OFF_PINS].min(MAX_PHYSICAL_OUTPUTS as u8);
    let n = MAX_PHYSICAL_OUTPUTS;
    s.output_pins.copy_from_slice(&d[OFF_PINS + 1..OFF_PINS + 1 + n]);
    s.output_pins_r.copy_from_slice(&d[OFF_PINS + 1 + n..OFF_PINS + 1 + 2 * n]);
    s.pwm_levels.copy_from_slice(&d[OFF_PINS + 1 + 2 * n..OFF_PINS + 1 + 3 * n]);

    // EQ bands
    for ch in 0..MAX_CHANNELS {
        for band in 0..BANDS_PER_CHANNEL {
            let off = OFF_EQ + (ch * FIRMWARE_BANDS_PER_CHANNEL + band) * BAND_SIZE;
            s.filters[ch][band] = parse_band(d, off);
        }
    }

    // Channel names
    for ch in 0..MAX_CHANNELS {
        let off = OFF_CHANNEL_NAMES + ch * CHANNEL_NAME_LEN;
        s.channel_names[ch].copy_from_slice(&d[off..off + CHANNEL_NAME_LEN]);
        s.channel_names[ch][CHANNEL_NAME_LEN - 1] = 0;
    }

    // Leveller
    s.leveller_enabled = d[OFF_LEVELLER] != 0;
    s.leveller_speed = d[OFF_LEVELLER + 1];
    s.leveller_lookahead = d[OFF_LEVELLER + 2] != 0;
    s.leveller_amount = read_f32_le(d, OFF_LEVELLER + 4);
    s.leveller_max_gain_db = read_f32_le(d, OFF_LEVELLER + 8);
    s.leveller_gate_db = read_f32_le(d, OFF_LEVELLER + 12);
    s.leveller_detector_mask = d[OFF_LEVELLER + 16];
    s.leveller_apply_mask = d[OFF_LEVELLER + 17];

    // Per-input preamp
    for i in 0..MAX_INPUTS {
        s.input_preamp_db[i] = read_f32_le(d, OFF_PREAMP + i * 4);
    }

    // Master volume
    s.master_volume_db = read_f32_le(d, OFF_MASTER_VOLUME);

    // Input config (V34). Extension bytes use 0 for "absent / keep".
    let ic = |k: usize| d[OFF_INPUT_CONFIG + k];
    s.input_source = ic(0);
    s.spdif_rx_pins[0] = ic(1);
    for k in 0..3 {
        if ic(8 + k) != 0 { s.spdif_rx_pins[k + 1] = ic(8 + k); }
        if ic(5 + k) != 0 { s.i2s_rx_pins[k + 1] = ic(5 + k); }
    }
    s.i2s_rx_pins[0] = ic(2);
    s.i2s_input_rate = ic(3).min(2);
    if ic(4) != 0 { s.i2s_input_channels = ic(4); }
    if ic(11) != 0 { s.spdif_rx_count = ic(11).min(4); }
    s.i2s_clock_mode = ic(12).min(1);
    s.adat_input_pin = if ic(13) == 0 { 0xFF } else { ic(13) };
    if ic(14) != 0 { s.input_enable_mask = (ic(14) - 1) & 0x07; }
    if ic(15) != 0 { s.adat_input_clock_mode = (ic(15) - 1).min(1); }
    s.derive_input_flags();

    s.psybass_enabled = d[OFF_PSYBASS] != 0;
    s.psybass_output_mask = read_u16_le(d, OFF_PSYBASS + 2);
    s.psybass_cutoff_hz = read_f32_le(d, OFF_PSYBASS + 4);
    s.psybass_harmonics_db = read_f32_le(d, OFF_PSYBASS + 8);
    s.psybass_drive_db = read_f32_le(d, OFF_PSYBASS + 12);
    s.psybass_character_pct = read_f32_le(d, OFF_PSYBASS + 16);
    s.psybass_original_db = read_f32_le(d, OFF_PSYBASS + 20);

    // Upmixer profile 0 (all zero on RP2040)
    s.upmix[0] = d[OFF_UPMIX] as f32;
    s.upmix[1] = d[OFF_UPMIX + 1] as f32;
    s.upmix[2] = d[OFF_UPMIX + 2] as f32;
    for id in 3..13 {
        s.upmix[id] = read_f32_le(d, OFF_UPMIX + 4 + (id - 3) * 4);
    }
    s.upmix[13] = (d[OFF_UPMIX + 3] as i8).clamp(-24, 24) as f32 * 0.5;
    // Upmixer v2 (profile 0's routing tail and profile 1): carried whole
    s.upmix_v2.copy_from_slice(&d[OFF_UPMIX2..OFF_UPMIX2 + UPMIX2_SIZE]);

    // Subharmonic synth
    let sh = &mut s.subharm;
    sh[SUBHARM_PARAM_ENABLED as usize] = d[OFF_SUBHARM] as f32;
    sh[SUBHARM_PARAM_MASK as usize] = read_u16_le(d, OFF_SUBHARM + 2) as f32;
    sh[SUBHARM_PARAM_LOW as usize] = read_f32_le(d, OFF_SUBHARM + 4);
    sh[SUBHARM_PARAM_HIGH as usize] = read_f32_le(d, OFF_SUBHARM + 8);
    sh[SUBHARM_PARAM_BOOST as usize] = read_f32_le(d, OFF_SUBHARM + 12);
    sh[SUBHARM_PARAM_TOP as usize] = read_f32_le(d, OFF_SUBHARM + 16);
    sh[SUBHARM_PARAM_DEPTH as usize] = read_f32_le(d, OFF_SUBHARM + 20);
    sh[SUBHARM_PARAM_HOLD as usize] = read_f32_le(d, OFF_SUBHARM + 24);
    sh[SUBHARM_PARAM_CEILING as usize] = read_f32_le(d, OFF_SUBHARM + 28);
    sh[SUBHARM_PARAM_SELECT as usize] = d[OFF_SUBHARM + 32] as f32;
    sh[SUBHARM_PARAM_LINK as usize] = d[OFF_SUBHARM + 33] as f32;

    // Tube modeller
    let t = &mut s.tube;
    t[TUBE_PARAM_ENABLED as usize] = d[OFF_TUBE] as f32;
    t[TUBE_PARAM_TYPE as usize] = d[OFF_TUBE + 1].min(16) as f32;
    t[TUBE_PARAM_RECTIFIER as usize] = d[OFF_TUBE + 2].min(3) as f32;
    t[TUBE_PARAM_XFMR as usize] = d[OFF_TUBE + 3] as f32;
    t[TUBE_PARAM_MASK as usize] = read_u16_le(d, OFF_TUBE + 4) as f32;
    for (i, idx) in [TUBE_PARAM_DRIVE, TUBE_PARAM_BIAS, TUBE_PARAM_ASYM, TUBE_PARAM_HARDNESS, TUBE_PARAM_SAG,
                     TUBE_PARAM_DAMPING, TUBE_PARAM_RESONANCE, TUBE_PARAM_MIX, TUBE_PARAM_TRIM].iter().enumerate() {
        t[*idx as usize] = read_f32_le(d, OFF_TUBE + 8 + i * 4);
    }

    // Stereo spatializer
    s.spatial_enabled = d[OFF_SPATIAL] != 0;
    s.spatial_mode = d[OFF_SPATIAL + 1];
    s.spatial_pair_mask = d[OFF_SPATIAL + 2];
    for k in 0..SPATIAL_PARAM_COUNT {
        s.spatial[k] = read_f32_le(d, OFF_SPATIAL + 4 + k * 4);
    }

    // AC-3 / DTS decode config, plus-one fields (0 = absent)
    s.decode_config_p1.copy_from_slice(&d[OFF_DECODE..OFF_DECODE + 3]);

    // LG Sound Sync (only `enabled` is honored on SET)
    s.lg_sound_sync_enabled = d[OFF_LG_SOUND_SYNC] != 0;

    // Output types and clocks
    s.output_types.copy_from_slice(&d[OFF_I2S..OFF_I2S + 4]);
    s.i2s_bck_pin = d[OFF_I2S + 4];
    s.mck_pin = d[OFF_I2S + 5];
    s.mck_enabled = d[OFF_I2S + 6] != 0;
    s.mck_multiplier = d[OFF_I2S + 7].min(1);
    s.i2s_clock_pin_mode = d[OFF_I2S + 8].saturating_sub(1).min(1);   // +1 encoded, 0 = absent
    if d[OFF_I2S + 9] != 0 {
        s.i2s_bck_pin_slave = d[OFF_I2S + 9];
    }
    s.adat_out_enabled = d[OFF_ADAT] != 0;
    if d[OFF_ADAT + 1] != 0 {
        s.adat_out_pin = d[OFF_ADAT + 1];
    }

    // DAC hardware mute
    s.dac_mute_enabled = d[OFF_DAC_HW_MUTE] != 0;
    s.dac_mute_active_low = d[OFF_DAC_HW_MUTE + 1] != 0;
    s.dac_mute_pin = d[OFF_DAC_HW_MUTE + 2];
    s.dac_mute_hold_ms = read_u16_le(d, OFF_DAC_HW_MUTE + 4);
    s.dac_mute_release_ms = read_u16_le(d, OFF_DAC_HW_MUTE + 6);

    // User volume / mute
    s.user_volume_db = read_f32_le(d, OFF_USER_VOLUME);
    s.user_mute = d[OFF_USER_VOLUME + 4] != 0;

    // Crossover bands
    for ch in 0..MAX_CHANNELS {
        for band in 0..MAX_XOVER_BANDS {
            let off = OFF_CROSSOVER + (ch * MAX_XOVER_BANDS + band) * BAND_SIZE;
            s.xover[ch][band] = parse_band(d, off);
        }
    }

    // Output limiter
    for o in 0..MAX_OUTPUTS {
        let off = OFF_LIMITER + o * LIMITER_OUTPUT_SIZE;
        s.limiter_enabled[o] = d[off] != 0;
        s.limiter_link_group[o] = d[off + 1];
        s.limiter_threshold_db[o] = read_f32_le(d, off + 4);
        s.limiter_release_ms[o] = read_f32_le(d, off + 8);
    }

    s.bulk_raw.copy_from_slice(&d[..BULK_PARAMS_SIZE]);
    s.bulk_valid = true;
    Ok(())
}

/// Encode `state` as a V38 bulk image for a bulk SET. Starts from the last
/// image read from the device so unmodeled bytes are preserved.
pub fn encode_bulk(state: &DspState) -> Vec<u8> {
    let s = state;
    let mut d = s.bulk_raw.to_vec();

    d[OFF_HEADER] = WIRE_FORMAT_VERSION;
    write_u16_le(&mut d, OFF_HEADER + 6, BULK_PARAMS_SIZE as u16);

    // Global
    write_f32_le(&mut d, OFF_GLOBAL, s.preamp_db);
    d[OFF_GLOBAL + 4] = s.bypass as u8;
    d[OFF_GLOBAL + 5] = s.loudness_enabled as u8;
    write_u16_le(&mut d, OFF_GLOBAL + 6, s.loudness_output_mask);
    write_f32_le(&mut d, OFF_GLOBAL + 8, s.loudness_ref_spl);
    write_f32_le(&mut d, OFF_GLOBAL + 12, s.loudness_intensity);

    // Crossfeed
    d[OFF_CROSSFEED] = s.crossfeed_enabled as u8;
    d[OFF_CROSSFEED + 1] = s.crossfeed_preset;
    d[OFF_CROSSFEED + 2] = s.crossfeed_itd as u8;
    d[OFF_CROSSFEED + 3] = s.crossfeed_output_pair_mask;
    write_f32_le(&mut d, OFF_CROSSFEED + 4, s.crossfeed_freq);
    write_f32_le(&mut d, OFF_CROSSFEED + 8, s.crossfeed_feed);

    for ch in 0..MAX_CHANNELS {
        write_f32_le(&mut d, OFF_DELAYS + ch * 4, s.channel_delays[ch]);
    }

    for i in 0..MAX_INPUTS {
        for o in 0..MAX_OUTPUTS {
            let off = OFF_CROSSPOINTS + (i * MAX_OUTPUTS + o) * CROSSPOINT_SIZE;
            d[off] = s.matrix_routing[i][o] as u8;
            d[off + 1] = s.matrix_invert[i][o] as u8;
            write_f32_le(&mut d, off + 4, s.matrix_gain[i][o]);
        }
    }

    for o in 0..MAX_OUTPUTS {
        let off = OFF_OUTPUTS + o * OUTPUT_SIZE;
        d[off] = s.output_enabled[o] as u8;
        d[off + 1] = s.output_muted[o] as u8;
        write_f32_le(&mut d, off + 4, s.output_gain_db[o]);
        write_f32_le(&mut d, off + 8, s.output_delay_ms[o]);
    }

    let n = MAX_PHYSICAL_OUTPUTS;
    d[OFF_PINS] = s.num_pin_outputs;
    d[OFF_PINS + 1..OFF_PINS + 1 + n].copy_from_slice(&s.output_pins);
    d[OFF_PINS + 1 + n..OFF_PINS + 1 + 2 * n].copy_from_slice(&s.output_pins_r);
    d[OFF_PINS + 1 + 2 * n..OFF_PINS + 1 + 3 * n].copy_from_slice(&s.pwm_levels);

    for ch in 0..MAX_CHANNELS {
        for band in 0..BANDS_PER_CHANNEL {
            let off = OFF_EQ + (ch * FIRMWARE_BANDS_PER_CHANNEL + band) * BAND_SIZE;
            write_band(&mut d, off, &s.filters[ch][band]);
        }
    }

    for ch in 0..MAX_CHANNELS {
        let off = OFF_CHANNEL_NAMES + ch * CHANNEL_NAME_LEN;
        d[off..off + CHANNEL_NAME_LEN].copy_from_slice(&s.channel_names[ch]);
    }

    d[OFF_LEVELLER] = s.leveller_enabled as u8;
    d[OFF_LEVELLER + 1] = s.leveller_speed;
    d[OFF_LEVELLER + 2] = s.leveller_lookahead as u8;
    write_f32_le(&mut d, OFF_LEVELLER + 4, s.leveller_amount);
    write_f32_le(&mut d, OFF_LEVELLER + 8, s.leveller_max_gain_db);
    write_f32_le(&mut d, OFF_LEVELLER + 12, s.leveller_gate_db);
    d[OFF_LEVELLER + 16] = s.leveller_detector_mask;
    d[OFF_LEVELLER + 17] = s.leveller_apply_mask;

    for i in 0..MAX_INPUTS {
        write_f32_le(&mut d, OFF_PREAMP + i * 4, s.input_preamp_db[i]);
    }

    write_f32_le(&mut d, OFF_MASTER_VOLUME, s.master_volume_db);
    {
        let ic = OFF_INPUT_CONFIG;
        d[ic] = s.input_source;
        d[ic + 1] = s.spdif_rx_pins[0];
        d[ic + 2] = s.i2s_rx_pins[0];
        d[ic + 3] = s.i2s_input_rate;
        d[ic + 4] = s.i2s_input_channels;
        for k in 0..3 {
            d[ic + 5 + k] = s.i2s_rx_pins[k + 1];
            d[ic + 8 + k] = s.spdif_rx_pins[k + 1];
        }
        d[ic + 11] = s.spdif_rx_count;
        d[ic + 12] = s.i2s_clock_mode;
        d[ic + 13] = if s.adat_input_pin == 0xFF { 0 } else { s.adat_input_pin };
        d[ic + 14] = (s.input_enable_mask & 0x07) + 1;
        d[ic + 15] = s.adat_input_clock_mode + 1;
    }
    d[OFF_PSYBASS] = s.psybass_enabled as u8;
    write_u16_le(&mut d, OFF_PSYBASS + 2, s.psybass_output_mask);
    write_f32_le(&mut d, OFF_PSYBASS + 4, s.psybass_cutoff_hz);
    write_f32_le(&mut d, OFF_PSYBASS + 8, s.psybass_harmonics_db);
    write_f32_le(&mut d, OFF_PSYBASS + 12, s.psybass_drive_db);
    write_f32_le(&mut d, OFF_PSYBASS + 16, s.psybass_character_pct);
    write_f32_le(&mut d, OFF_PSYBASS + 20, s.psybass_original_db);

    // Upmixer (the firmware ignores the sections on RP2040)
    d[OFF_UPMIX] = s.upmix[0] as u8;
    d[OFF_UPMIX + 1] = s.upmix[1] as u8;
    d[OFF_UPMIX + 2] = s.upmix[2] as u8;
    d[OFF_UPMIX + 3] = (s.upmix[13] * 2.0).round().clamp(-24.0, 24.0) as i8 as u8;
    for id in 3..13 {
        write_f32_le(&mut d, OFF_UPMIX + 4 + (id - 3) * 4, s.upmix[id]);
    }
    d[OFF_UPMIX2..OFF_UPMIX2 + UPMIX2_SIZE].copy_from_slice(&s.upmix_v2);

    // Subharmonic synth (bulk SET copies floats unclamped; setters clamp)
    let sh = &s.subharm;
    d[OFF_SUBHARM] = sh[SUBHARM_PARAM_ENABLED as usize] as u8;
    write_u16_le(&mut d, OFF_SUBHARM + 2, sh[SUBHARM_PARAM_MASK as usize] as u16);
    write_f32_le(&mut d, OFF_SUBHARM + 4, sh[SUBHARM_PARAM_LOW as usize]);
    write_f32_le(&mut d, OFF_SUBHARM + 8, sh[SUBHARM_PARAM_HIGH as usize]);
    write_f32_le(&mut d, OFF_SUBHARM + 12, sh[SUBHARM_PARAM_BOOST as usize]);
    write_f32_le(&mut d, OFF_SUBHARM + 16, sh[SUBHARM_PARAM_TOP as usize]);
    write_f32_le(&mut d, OFF_SUBHARM + 20, sh[SUBHARM_PARAM_DEPTH as usize]);
    write_f32_le(&mut d, OFF_SUBHARM + 24, sh[SUBHARM_PARAM_HOLD as usize]);
    write_f32_le(&mut d, OFF_SUBHARM + 28, sh[SUBHARM_PARAM_CEILING as usize]);
    d[OFF_SUBHARM + 32] = sh[SUBHARM_PARAM_SELECT as usize] as u8;
    d[OFF_SUBHARM + 33] = sh[SUBHARM_PARAM_LINK as usize] as u8;

    // Tube modeller
    let t = &s.tube;
    d[OFF_TUBE] = t[TUBE_PARAM_ENABLED as usize] as u8;
    d[OFF_TUBE + 1] = t[TUBE_PARAM_TYPE as usize] as u8;
    d[OFF_TUBE + 2] = t[TUBE_PARAM_RECTIFIER as usize] as u8;
    d[OFF_TUBE + 3] = t[TUBE_PARAM_XFMR as usize] as u8;
    write_u16_le(&mut d, OFF_TUBE + 4, t[TUBE_PARAM_MASK as usize] as u16);
    for (i, idx) in [TUBE_PARAM_DRIVE, TUBE_PARAM_BIAS, TUBE_PARAM_ASYM, TUBE_PARAM_HARDNESS, TUBE_PARAM_SAG,
                     TUBE_PARAM_DAMPING, TUBE_PARAM_RESONANCE, TUBE_PARAM_MIX, TUBE_PARAM_TRIM].iter().enumerate() {
        write_f32_le(&mut d, OFF_TUBE + 8 + i * 4, t[*idx as usize]);
    }

    // Spatializer and decode config
    d[OFF_SPATIAL] = s.spatial_enabled as u8;
    d[OFF_SPATIAL + 1] = s.spatial_mode;
    d[OFF_SPATIAL + 2] = s.spatial_pair_mask;
    for k in 0..SPATIAL_PARAM_COUNT {
        write_f32_le(&mut d, OFF_SPATIAL + 4 + k * 4, s.spatial[k]);
    }
    d[OFF_DECODE..OFF_DECODE + 3].copy_from_slice(&s.decode_config_p1);

    d[OFF_LG_SOUND_SYNC] = s.lg_sound_sync_enabled as u8;

    // Output types and clocks (absent fields stay as read)
    d[OFF_I2S..OFF_I2S + 4].copy_from_slice(&s.output_types);
    d[OFF_I2S + 4] = s.i2s_bck_pin;
    d[OFF_I2S + 5] = s.mck_pin;
    d[OFF_I2S + 6] = s.mck_enabled as u8;
    d[OFF_I2S + 7] = s.mck_multiplier;
    if d[OFF_I2S + 8] != 0 {
        d[OFF_I2S + 8] = s.i2s_clock_pin_mode + 1;
    }
    if d[OFF_I2S + 9] != 0 {
        d[OFF_I2S + 9] = s.i2s_bck_pin_slave;
    }
    d[OFF_ADAT] = s.adat_out_enabled as u8;
    if d[OFF_ADAT + 1] != 0 {
        d[OFF_ADAT + 1] = s.adat_out_pin;
    }

    // DAC hardware mute: a bulk SET validates this and saves it to flash, so
    // it must carry the current config, never a stale one
    d[OFF_DAC_HW_MUTE] = s.dac_mute_enabled as u8;
    d[OFF_DAC_HW_MUTE + 1] = s.dac_mute_active_low as u8;
    d[OFF_DAC_HW_MUTE + 2] = s.dac_mute_pin;
    write_u16_le(&mut d, OFF_DAC_HW_MUTE + 4, s.dac_mute_hold_ms);
    write_u16_le(&mut d, OFF_DAC_HW_MUTE + 6, s.dac_mute_release_ms);
    write_f32_le(&mut d, OFF_USER_VOLUME, s.user_volume_db);
    d[OFF_USER_VOLUME + 4] = s.user_mute as u8;

    for ch in 0..MAX_CHANNELS {
        for band in 0..MAX_XOVER_BANDS {
            let off = OFF_CROSSOVER + (ch * MAX_XOVER_BANDS + band) * BAND_SIZE;
            write_band(&mut d, off, &s.xover[ch][band]);
        }
    }

    for o in 0..MAX_OUTPUTS {
        let off = OFF_LIMITER + o * LIMITER_OUTPUT_SIZE;
        d[off] = s.limiter_enabled[o] as u8;
        d[off + 1] = s.limiter_link_group[o];
        write_f32_le(&mut d, off + 4, s.limiter_threshold_db[o]);
        write_f32_le(&mut d, off + 8, s.limiter_release_ms[o]);
    }

    d
}

// ═══════════════════════════════════════════════════════════════════
// Packets
// ═══════════════════════════════════════════════════════════════════

/// FILTER.BAND / BAND_BYPASS address: (channel << 8) | band. Bands 0-9 are
/// PEQ, 20-23 an output's crossover bands.
pub fn channel_band_wvalue(ch: u8, band: u8) -> u16 {
    ((ch as u16) << 8) | (band as u16)
}

/// ROUTE.MATRIX_ROUTE address: (input << 8) | output.
pub fn matrix_route_wvalue(input: u8, output: u8) -> u16 {
    ((input as u16) << 8) | (output as u16)
}

/// FILTER.BAND record, the same 16 bytes in both directions: type u8,
/// bypass u8 (exactly 0 or 1), Qp x 512 u16 (the Linkwitz Transform's own, 0
/// otherwise), then frequency, Q and gain as f32 (macOS `filterBandRecord`).
pub fn band_record(p: &FilterParams) -> [u8; BAND_SIZE] {
    let mut r = [0u8; BAND_SIZE];
    write_band(&mut r, 0, p);
    r
}

/// Decode a FILTER.BAND record.
pub fn parse_band_record(r: &[u8]) -> Option<FilterParams> {
    (r.len() >= BAND_SIZE).then(|| parse_band(r, 0))
}

/// ROUTE.MATRIX_ROUTE payload: enabled u8, invert u8, reserved u16, gain f32.
pub fn matrix_route_packet(enabled: bool, gain: f32, invert: bool) -> [u8; 8] {
    let mut packet = [0u8; 8];
    packet[0] = enabled as u8;
    packet[1] = invert as u8;
    write_f32_le(&mut packet, 4, gain);
    packet
}

/// Parse a MEAS.LEVELS reply:
/// peaks[num_channels] × u16, cpu0, cpu1, clip_flags u32, active inputs.
pub fn parse_status(data: &[u8], num_channels: usize) -> Option<SystemStatus> {
    let n = num_channels.min(MAX_CHANNELS);
    if data.len() < n * 2 + 6 {
        return None;
    }
    let mut status = SystemStatus {
        num_channels: n as u8,
        ..Default::default()
    };
    for i in 0..n {
        status.peaks[i] = read_u16_le(data, i * 2) as f32 / 32767.0;
    }
    let off = n * 2;
    status.cpu0 = data[off];
    status.cpu1 = data[off + 1];
    status.clip_flags = read_u32_le(data, off + 2);
    if data.len() > off + 6 {
        status.active_input_channels = data[off + 6];
    }
    Some(status)
}

/// `fw_beta` for a beta that can't say which one it is: 1.1.6 betas 1 and 2
/// predate the ordinal and answer as plain 1.1.6. Sorts below every beta.
pub const FW_BETA_EARLY: u8 = 0xFF;

/// Parse a SYS.PLATFORM reply (or the old 1.1.6 GET_PLATFORM's, the same layout). Firmware before 1.1.6 sends 4 bytes with
/// minor/patch packed into nibbles; 1.1.6+ appends full-width minor, patch, beta.
/// A reply without the ordinal that claims 1.1.6 or later is one of the early
/// 1.1.6 betas, never a final release.
pub fn parse_platform(data: &[u8]) -> Option<PlatformInfo> {
    if data.len() < 4 {
        return None;
    }
    let mut info = PlatformInfo {
        platform_id: data[0],
        fw_major: data[1],
        fw_minor: data[2] >> 4,
        fw_patch: data[2] & 0x0F,
        num_output_channels: data[3],
        fw_beta: 0,
    };
    if data.len() >= 6 {
        info.fw_minor = data[4];
        info.fw_patch = data[5];
    }
    if data.len() >= 7 {
        info.fw_beta = data[6];
    } else if (info.fw_major, info.fw_minor, info.fw_patch) >= (1, 1, 6) {
        info.fw_beta = FW_BETA_EARLY;
    }
    Some(info)
}

/// Extract a NUL-terminated string from a fixed-size buffer.
pub fn name_from_bytes(buf: &[u8; CHANNEL_NAME_LEN]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(CHANNEL_NAME_LEN);
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// Write a string into a fixed-size NUL-terminated buffer, truncating to 31
/// bytes on a UTF-8 character boundary.
pub fn name_to_bytes(name: &str) -> [u8; CHANNEL_NAME_LEN] {
    let mut buf = [0u8; CHANNEL_NAME_LEN];
    let mut len = name.len().min(CHANNEL_NAME_LEN - 1);
    while !name.is_char_boundary(len) {
        len -= 1;
    }
    buf[..len].copy_from_slice(&name.as_bytes()[..len]);
    buf
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn v38_image() -> Vec<u8> {
        let mut d = vec![0u8; BULK_PARAMS_SIZE];
        d[0] = WIRE_FORMAT_VERSION;
        d[1] = 1; // RP2350
        d[2] = 16;
        d[3] = 8;
        d[4] = 8;
        d[5] = 12;
        write_u16_le(&mut d, 6, BULK_PARAMS_SIZE as u16);
        d[OFF_PINS] = 4;
        d
    }

    #[test]
    fn section_offsets_match_firmware_struct() {
        // Each offset = previous offset + previous section size (bulk_params.h, V38).
        assert_eq!(OFF_CROSSPOINTS, OFF_DELAYS + 16 * 4);
        assert_eq!(OFF_OUTPUTS, OFF_CROSSPOINTS + 8 * 8 * 8);
        assert_eq!(OFF_PINS, OFF_OUTPUTS + 8 * 12);
        assert_eq!(OFF_EQ, OFF_PINS + 16);
        assert_eq!(OFF_CHANNEL_NAMES, OFF_EQ + 16 * 12 * 16);
        assert_eq!(OFF_I2S, OFF_CHANNEL_NAMES + 16 * 32);
        assert_eq!(OFF_LEVELLER, OFF_I2S + 16);
        assert_eq!(OFF_PREAMP, OFF_LEVELLER + 20);
        assert_eq!(OFF_MASTER_VOLUME, OFF_PREAMP + 32);
        assert_eq!(OFF_INPUT_CONFIG, OFF_MASTER_VOLUME + 16);
        assert_eq!(OFF_LG_SOUND_SYNC, OFF_INPUT_CONFIG + 16);
        assert_eq!(OFF_USER_VOLUME, OFF_LG_SOUND_SYNC + 16);
        assert_eq!(OFF_DAC_HW_MUTE, OFF_USER_VOLUME + 16);
        assert_eq!(OFF_CROSSOVER, OFF_DAC_HW_MUTE + 16);
        assert_eq!(OFF_ADAT, OFF_CROSSOVER + 16 * 4 * 16);
        assert_eq!(OFF_PSYBASS, OFF_ADAT + 8);
        assert_eq!(OFF_UPMIX, OFF_PSYBASS + 24);
        assert_eq!(OFF_SUBHARM, OFF_UPMIX + 44);
        assert_eq!(OFF_TUBE, OFF_SUBHARM + 36);
        assert_eq!(OFF_LIMITER, OFF_TUBE + 48);
        assert_eq!(OFF_UPMIX2, OFF_LIMITER + 8 * 12);
        assert_eq!(OFF_SPATIAL, OFF_UPMIX2 + UPMIX2_SIZE);
        assert_eq!(OFF_DECODE, OFF_SPATIAL + 32);
        assert_eq!(OFF_DECODE + 8, BULK_PARAMS_SIZE);
        assert_eq!(Some(crate::registry::GetLen::Fixed(BULK_PARAMS_SIZE as u16)),
                   Some(vc::STORE::ALL_PARAMS.get_len));
    }

    #[test]
    fn band_record_layout() {
        let p = FilterParams { filter_type: FILTER_LINKWITZ_TRANSFORM, bypass: true, freq: 40.0, q: 0.5, gain: 20.0, qp: 0.707 };
        let r = band_record(&p);
        assert_eq!((r[0], r[1]), (11, 1));
        assert_eq!(read_u16_le(&r, 2), 362); // round(0.707 * 512)
        assert_eq!(read_f32_le(&r, 4), 40.0);
        assert_eq!(read_f32_le(&r, 12), 20.0);
        let peq = FilterParams { filter_type: FILTER_PEAKING, qp: 3.0, ..Default::default() };
        assert_eq!(read_u16_le(&band_record(&peq), 2), 0);
        assert_eq!(parse_band_record(&band_record(&p)).unwrap(), FilterParams { qp: 362.0 / 512.0, ..p });
        assert_eq!(matrix_route_packet(true, -6.0, true)[..4], [1, 1, 0, 0]);
    }

    #[test]
    fn bulk_round_trip_preserves_modeled_and_raw_sections() {
        let mut img = v38_image();
        // Unmodeled bytes (reserved, header firmware version) survive a round trip.
        img[OFF_HEADER + 8] = 7;
        img[OFF_DECODE + 5] = 9;
        img[OFF_UPMIX2 + 40] = 0x33;
        let mut s = DspState::default();
        decode_bulk(&img, &mut s).unwrap();
        assert_eq!(s.num_input_channels, 8);
        assert_eq!(s.num_channels, 16);

        s.preamp_db = -3.5;
        s.bypass = true;
        s.input_preamp_db[5] = -2.0;
        s.filters[9][0] = FilterParams {
            filter_type: FILTER_LINKWITZ_TRANSFORM,
            bypass: true,
            freq: 40.0,
            q: 1.2,
            gain: 25.0,
            qp: 0.5,
        };
        s.xover[10][2] = FilterParams { filter_type: 35, freq: 80.0, ..Default::default() };
        s.matrix_routing[7][7] = true;
        s.matrix_gain[7][7] = -6.0;
        s.limiter_threshold_db[7] = -1.5;
        s.channel_names[15] = name_to_bytes("Out 8");
        s.output_pins_r[1] = 21;
        s.pwm_levels[3] = 2;
        s.output_types[2] = OUTPUT_TYPE_PWM;
        s.spdif_rx_count = 3;
        s.input_enable_mask = INPUT_ENABLE_SPDIF | INPUT_ENABLE_ADAT;
        s.spatial_enabled = true;
        s.spatial[6] = -1.5;
        s.decode_config_p1 = [2, 3, 1];

        let bytes = encode_bulk(&s);
        assert_eq!(bytes.len(), BULK_PARAMS_SIZE);
        assert_eq!(bytes[OFF_HEADER + 8], 7);
        assert_eq!(bytes[OFF_DECODE + 5], 9);
        assert_eq!(bytes[OFF_UPMIX2 + 40], 0x33);
        assert_eq!(bytes[OFF_INPUT_CONFIG + 14], 0b101 + 1);
        assert_eq!(bytes[OFF_INPUT_CONFIG + 11], 3);

        let mut t = DspState::default();
        decode_bulk(&bytes, &mut t).unwrap();
        assert_eq!(t.preamp_db, -3.5);
        assert!(t.bypass);
        assert_eq!(t.input_preamp_db[5], -2.0);
        assert_eq!(t.filters[9][0], s.filters[9][0]);
        assert_eq!(t.filters[9][0].qp, 0.5);
        assert_eq!(t.xover[10][2].filter_type, 35);
        assert!(t.matrix_routing[7][7]);
        assert_eq!(t.matrix_gain[7][7], -6.0);
        assert_eq!(t.limiter_threshold_db[7], -1.5);
        assert_eq!(name_from_bytes(&t.channel_names[15]), "Out 8");
        assert_eq!((t.output_pins_r[1], t.pwm_levels[3], t.output_types[2]), (21, 2, OUTPUT_TYPE_PWM));
        assert_eq!(t.spdif_inputs_enabled, 0b0111);
        assert!(t.adat_input_enabled);
        assert!(t.spatial_enabled);
        assert_eq!(t.spatial[6], -1.5);
        assert_eq!(t.decode_config_p1, [2, 3, 1]);
    }

    #[test]
    fn other_wire_formats_are_rejected() {
        let mut img = v38_image();
        img[0] = 32;
        let mut s = DspState::default();
        assert_eq!(decode_bulk(&img, &mut s), Err(BulkError::UnsupportedVersion(32)));
        assert_eq!(decode_bulk(&img[..5900], &mut s), Err(BulkError::TooShort));
    }

    #[test]
    fn name_to_bytes_truncates_on_char_boundary() {
        let buf = name_to_bytes("This is a very long channel name that exceeds 31 characters");
        assert_eq!(buf[31], 0);
        assert_eq!(name_from_bytes(&buf).len(), 31);
        // 'é' is 2 bytes; 16 of them = 32 bytes, must cut to 30.
        let buf = name_to_bytes(&"é".repeat(16));
        assert_eq!(name_from_bytes(&buf), "é".repeat(15));
    }

    #[test]
    fn parse_levels_rp2350() {
        let mut data = vec![0u8; 39];
        data[1] = 0x40; // ch0 peak 0x4000
        data[32] = 42;
        data[33] = 15;
        data[34] = 0x03;
        data[37] = 0x80; // bit 31
        data[38] = 6;
        let s = parse_status(&data, 16).unwrap();
        assert!((s.peaks[0] - 0.5).abs() < 0.001);
        assert_eq!((s.cpu0, s.cpu1), (42, 15));
        assert_eq!(s.clip_flags, 0x8000_0003);
        assert_eq!(s.active_input_channels, 6);
    }

    #[test]
    fn parse_platform_full_and_legacy() {
        let p = parse_platform(&[1, 1, 0x17, 8, 1, 7, 3]).unwrap();
        assert_eq!((p.platform_id, p.fw_major, p.fw_minor, p.fw_patch, p.fw_beta), (1, 1, 1, 7, 3));
        // No ordinal: a release before 1.1.6, or an early 1.1.6 beta
        let old = parse_platform(&[0, 1, 0x15, 4, 1, 5]).unwrap();
        assert_eq!((old.fw_minor, old.fw_patch, old.fw_beta), (1, 5, 0));
        let early = parse_platform(&[0, 1, 0x16, 4, 1, 6]).unwrap();
        assert_eq!(early.fw_beta, FW_BETA_EARLY);
        let p = parse_platform(&[0, 1, 0x15, 5]).unwrap();
        assert_eq!((p.fw_minor, p.fw_patch, p.num_output_channels), (1, 5, 5));
    }
}

#[cfg(test)]
mod encode_coverage {
    use super::*;

    fn image(seed: u32) -> Vec<u8> {
        // Bytes 0x01..0x3F keep every f32 finite.
        let mut x = seed;
        let mut d: Vec<u8> = (0..BULK_PARAMS_SIZE)
            .map(|_| { x = x.wrapping_mul(1664525).wrapping_add(1013904223); 1 + ((x >> 24) as u8 % 0x3F) })
            .collect();
        d[0] = WIRE_FORMAT_VERSION; d[1] = 1; d[2] = 16; d[3] = 8; d[4] = 8; d[5] = 12;
        write_u16_le(&mut d, 6, BULK_PARAMS_SIZE as u16);
        // Peaking bands: a random Linkwitz Qp would be clamped, not lost.
        for band in 0..16 * FIRMWARE_BANDS_PER_CHANNEL { d[OFF_EQ + band * BAND_SIZE] = 1; }
        for band in 0..16 * MAX_XOVER_BANDS { d[OFF_CROSSOVER + band * BAND_SIZE] = 1; }
        d
    }

    /// Notifications patch `encode_bulk(state)` and decode the result, so a
    /// field that is decoded but not encoded would snap back to a stale value.
    #[test]
    fn every_decoded_field_is_encoded() {
        let a = image(1);
        let b = image(2);
        let mut s1: DspState = unsafe { std::mem::zeroed() };
        decode_bulk(&a, &mut s1).unwrap();
        s1.bulk_raw.copy_from_slice(&b);
        let e = encode_bulk(&s1);
        let mut s3: DspState = unsafe { std::mem::zeroed() };
        decode_bulk(&e, &mut s3).unwrap();
        s1.bulk_raw = [0; BULK_PARAMS_SIZE];
        s3.bulk_raw = [0; BULK_PARAMS_SIZE];
        // Compared field by field (Debug prints every value, floats exactly).
        // A byte compare of the structs would also compare padding, which a
        // struct assignment copies from wherever the value was built: stack
        // garbage in a debug build, so the old byte compare failed there.
        let (t1, t3) = (format!("{s1:?}"), format!("{s3:?}"));
        let diff: Vec<String> = t1.split(", ").zip(t3.split(", ")).enumerate()
            .filter(|(_, (a, b))| a != b).map(|(i, (a, b))| format!("#{i}: {a} != {b}")).take(20).collect();
        assert!(diff.is_empty() && t1 == t3, "state fields differ: {diff:?}");
    }
}

/// A bulk image captured from an RP2350 on 1.1.7-beta3 (`hwtest::hw_capture_bulk_image`).
#[cfg(test)]
mod bulk_image_tests {
    use super::*;

    const IMAGE: &[u8] = include_bytes!("testdata/v38_rp2350.bin");

    fn decoded() -> DspState {
        let mut s = DspState::default();
        decode_bulk(IMAGE, &mut s).unwrap();
        s
    }

    #[test]
    fn the_captured_image_decodes_and_encodes_byte_for_byte() {
        assert_eq!(IMAGE.len(), BULK_PARAMS_SIZE);
        let s = decoded();
        assert_eq!(s.format_version, WIRE_FORMAT_VERSION);
        assert_eq!((s.platform_id, s.num_output_channels, s.num_pin_outputs), (1, 8, 4));
        assert_eq!(encode_bulk(&s), IMAGE);
    }

    /// Every byte the device set is modelled, but for the ones the core
    /// deliberately keeps only in the raw copy: encoding the decoded state over
    /// a zeroed raw copy gives the image back everywhere else.
    #[test]
    fn every_settable_byte_of_the_captured_image_is_modelled() {
        let mut s = decoded();
        s.bulk_raw = [0; BULK_PARAMS_SIZE];
        let e = encode_bulk(&s);
        let raw_only = |i: usize| {
            i < OFF_GLOBAL                                                     // header (the device's)
                || (OFF_EQ..OFF_CHANNEL_NAMES).contains(&i)
                    && (i - OFF_EQ) / BAND_SIZE % FIRMWARE_BANDS_PER_CHANNEL >= BANDS_PER_CHANNEL // bands the app doesn't show
                || (OFF_I2S + 8..OFF_I2S + 10).contains(&i)                    // 0 = absent, kept from the raw copy
                || i == OFF_ADAT + 1                                           // likewise
                || (OFF_LG_SOUND_SYNC + 1..OFF_LG_SOUND_SYNC + 4).contains(&i) // read-only detection state
        };
        let diff: Vec<usize> = (0..BULK_PARAMS_SIZE).filter(|&i| e[i] != IMAGE[i] && !raw_only(i)).collect();
        assert!(diff.is_empty(), "{} bytes not reproduced, first at {:?}", diff.len(), &diff[..diff.len().min(24)]);
    }
}
