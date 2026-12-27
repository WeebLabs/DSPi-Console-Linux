//! DSP state model: every device parameter the core tracks.
//!
//! Channel-indexed arrays use wire channel indices (see `types.rs`);
//! output-indexed arrays use output indices 0..num_output_channels-1.

use crate::protocol::{
    BULK_PARAMS_SIZE, INPUT_ENABLE_ADAT, INPUT_ENABLE_SPDIF, SPATIAL_PARAM_COUNT, SUBHARM_DEFAULTS,
    SUBHARM_PARAM_COUNT, TUBE_DEFAULTS, TUBE_PARAM_COUNT, UPMIX2_SIZE, UPMIX_DEFAULTS, UPMIX_PARAM_COUNT,
};
use crate::types::*;

/// Firmware compatibility of the connected device, as judged at connect time.
pub const COMPAT_UNKNOWN: u8 = 0;
/// Wire format and firmware match this core.
pub const COMPAT_OK: u8 = 1;
/// Firmware is too old: a 1.1.6 or older board (legacy vendor protocol),
/// which is only offered the firmware update.
pub const COMPAT_FIRMWARE_TOO_OLD: u8 = 2;
/// Firmware is newer than this core understands.
pub const COMPAT_FIRMWARE_TOO_NEW: u8 = 3;

/// Complete DSP parameter state for the connected device.
/// Owned by DspiCore; the GUI reads it through `dspi_get_state`.
#[repr(C)]
#[derive(Clone, Debug)]
pub struct DspState {
    // ── Device / firmware ───────────────────────────────────────────
    pub platform_id: u8,
    pub num_channels: u8,
    pub num_input_channels: u8,
    pub num_output_channels: u8,
    pub format_version: u8,
    pub fw_major: u8,
    pub fw_minor: u8,
    pub fw_patch: u8,
    pub fw_beta: u8,
    /// `COMPAT_*`.
    pub compat: u8,

    // ── Global ──────────────────────────────────────────────────────
    pub bypass: bool,

    // ── Per-input preamp ────────────────────────────────────────────
    pub input_preamp_db: [f32; MAX_INPUTS],

    // ── Volume ──────────────────────────────────────────────────────
    /// Device master volume: −128 = mute sentinel, −127..0 dB.
    pub master_volume_db: f32,
    /// Master volume at power on (ROUTE.STARTUP_VOLUME): 0 last used, 1 fixed.
    pub startup_volume_mode: u8,
    /// The fixed level, dB.
    pub startup_volume_db: f32,
    pub user_volume_db: f32,
    pub user_mute: bool,

    // ── Loudness ────────────────────────────────────────────────────
    pub loudness_enabled: bool,
    pub loudness_ref_spl: f32,
    pub loudness_intensity: f32,
    /// Bit k: loudness processes output k.
    pub loudness_output_mask: u16,
    /// Compensate the treble too, not only the bass.
    pub loudness_treble: bool,

    // ── Tone controls ───────────────────────────────────────────────
    pub tone_enabled: bool,
    /// `TONE_MODE_*`.
    pub tone_mode: u8,
    /// Bit k: tone runs on output k.
    pub tone_output_mask: u16,
    pub tone_bass_db: f32,
    pub tone_treble_db: f32,
    pub tone_tilt_db: f32,

    // ── Channel links ───────────────────────────────────────────────
    pub links: [ChannelLink; MAX_CHANNEL_LINKS],

    // ── Crossfeed ───────────────────────────────────────────────────
    pub crossfeed_enabled: bool,
    pub crossfeed_preset: u8,
    pub crossfeed_freq: f32,
    pub crossfeed_feed: f32,
    pub crossfeed_itd: bool,
    /// Bit p: crossfeed runs on output pair p.
    pub crossfeed_output_pair_mask: u8,

    // ── Per-channel delays (wire channel index) ─────────────────────
    pub channel_delays: [f32; MAX_CHANNELS],

    // ── Matrix mixer [input][output] ────────────────────────────────
    pub matrix_routing: [[bool; MAX_OUTPUTS]; MAX_INPUTS],
    pub matrix_gain: [[f32; MAX_OUTPUTS]; MAX_INPUTS],
    pub matrix_invert: [[bool; MAX_OUTPUTS]; MAX_INPUTS],

    // ── Outputs ─────────────────────────────────────────────────────
    pub output_enabled: [bool; MAX_OUTPUTS],
    pub output_muted: [bool; MAX_OUTPUTS],
    pub output_gain_db: [f32; MAX_OUTPUTS],
    pub output_delay_ms: [f32; MAX_OUTPUTS],

    // ── Output limiter (per output) ─────────────────────────────────
    pub limiter_enabled: [bool; MAX_OUTPUTS],
    /// 0 = unlinked, 1..4 = link group.
    pub limiter_link_group: [u8; MAX_OUTPUTS],
    pub limiter_threshold_db: [f32; MAX_OUTPUTS],
    pub limiter_release_ms: [f32; MAX_OUTPUTS],

    // ── Pin configuration ───────────────────────────────────────────
    pub num_pin_outputs: u8,
    /// Data pin of each output slot (the left pin of a PWM slot).
    pub output_pins: [u8; MAX_PHYSICAL_OUTPUTS],
    /// PWM right-channel pin of each slot.
    pub output_pins_r: [u8; MAX_PHYSICAL_OUTPUTS],
    /// PWM quality level of each slot (OUTPUT_PWM_LEVEL_*).
    pub pwm_levels: [u8; MAX_PHYSICAL_OUTPUTS],
    /// Output slots in use, from slot 0 up; the rest keep their settings and hold no pins.
    pub output_slot_count: u8,
    /// The main outputs' switch (RP2350).
    pub outputs_on: bool,
    /// What runs now. An accepted count or switch change lands a moment later
    /// (`dspi_await_output_block`); only then are a stopped slot's pins free.
    pub output_slot_count_live: u8,
    pub outputs_on_live: bool,

    // ── EQ (wire channel index) ─────────────────────────────────────
    pub filters: [[FilterParams; BANDS_PER_CHANNEL]; MAX_CHANNELS],
    /// Crossover bands; input rows are unused (crossovers are output-only).
    pub xover: [[FilterParams; MAX_XOVER_BANDS]; MAX_CHANNELS],

    // ── Channel names (wire channel index) ──────────────────────────
    pub channel_names: [[u8; CHANNEL_NAME_LEN]; MAX_CHANNELS],

    // ── Volume leveller ─────────────────────────────────────────────
    pub leveller_enabled: bool,
    /// 0 = slow, 1 = medium, 2 = fast.
    pub leveller_speed: u8,
    pub leveller_lookahead: bool,
    pub leveller_amount: f32,
    pub leveller_max_gain_db: f32,
    pub leveller_gate_db: f32,
    /// Bit k: input k feeds the detector.
    pub leveller_detector_mask: u8,
    /// Bit k: gain applied to input k.
    pub leveller_apply_mask: u8,

    // ── Input / misc ────────────────────────────────────────────────
    /// 0 = USB, 1 = S/PDIF, 2 = I2S, ...
    pub input_source: u8,
    pub lg_sound_sync_enabled: bool,
    /// Bit k: S/PDIF input k+1 is in the S/PDIF block (derived from
    /// `spdif_rx_count`; input 1 is always in it).
    pub spdif_inputs_enabled: u8,
    /// The ADAT input block is on (derived from `input_enable_mask`).
    pub adat_input_enabled: bool,
    /// S/PDIF inputs in the block, 1..4 (inputs 1..count).
    pub spdif_rx_count: u8,
    /// Input block switches, `INPUT_ENABLE_*` bits (S/PDIF, I2S, ADAT).
    pub input_enable_mask: u8,
    /// RX pin of each S/PDIF input (1-4).
    pub spdif_rx_pins: [u8; 4],
    /// Data pin of each I2S input pair; active pairs = channels / 2.
    pub i2s_rx_pins: [u8; 4],
    pub i2s_input_channels: u8,
    /// Master-mode rate shared by I2S and ADAT: 0 = 44.1k, 1 = 48k, 2 = 96k.
    pub i2s_input_rate: u8,
    /// 0 = master (DSPi drives BCK/LRCLK), 1 = slave.
    pub i2s_clock_mode: u8,
    /// ADAT input data pin, 0xFF = not set (it ships unset).
    pub adat_input_pin: u8,
    pub adat_input_clock_mode: u8,

    // ── Psychoacoustic bass ─────────────────────────────────────────
    pub psybass_enabled: bool,
    /// Bit k: psybass processes output k.
    pub psybass_output_mask: u16,
    pub psybass_cutoff_hz: f32,
    pub psybass_harmonics_db: f32,
    pub psybass_drive_db: f32,
    pub psybass_character_pct: f32,
    pub psybass_original_db: f32,

    // ── Stereo upmixer (RP2350 only) ────────────────────────────────
    /// Profile 0 by `UPMIX_PARAM_*` id; enable and modes as whole numbers.
    pub upmix: [f32; UPMIX_PARAM_COUNT],
    /// Upmixer v2 bulk section verbatim (profile 0's routing tail, profile 1).
    pub upmix_v2: [u8; UPMIX2_SIZE],

    // ── Stereo spatializer ──────────────────────────────────────────
    pub spatial_enabled: bool,
    /// 0 width, 1 crosstalk cancellation.
    pub spatial_mode: u8,
    /// Bit p: output pair p.
    pub spatial_pair_mask: u8,
    /// Width %, bass width %, shelf Hz, span deg, attenuation dB, mid %, trim dB.
    pub spatial: [f32; SPATIAL_PARAM_COUNT],

    // ── AC-3 / DTS decode ───────────────────────────────────────────
    /// Enable, DRC mode, dialnorm mode.
    pub decode_config: [u8; 3],
    /// INPUT.DECODE_CONFIG answered (macOS `decodeConfigSupported`).
    pub decode_supported: bool,
    /// INPUT.SPDIF_RX_BITSTREAM_STATUS answered; `bitstream` is its last view,
    /// kept current by the SPDIF_FORMAT notification.
    pub bitstream_supported: bool,
    pub bitstream: SpdifBitstreamStatus,

    // ── Radio (Wi-Fi / Bluetooth builds) ────────────────────────────
    /// RADIO.PRESENCE says a radio is fitted (every 1.1.7 build has the
    /// RADIO page, a plain Pico included). Nothing else on the page is read
    /// without it.
    pub radio_present: bool,
    /// RADIO.WL_SOURCES has a Bluetooth row on a board with a radio:
    /// Bluetooth is an input source (7) (macOS `bluetoothInputSupported`).
    pub bluetooth_supported: bool,
    /// The firmware has a Bluetooth input but not RADIO.WL_SOURCES, from
    /// before its settings could be changed here.
    pub bluetooth_needs_update: bool,
    /// The stored Bluetooth sink switch, the Bluetooth source's "block"
    /// (macOS `bluetoothInputEnabled`).
    pub bluetooth_enabled: bool,
    /// RADIO.WL_SOURCES answered.
    pub wireless_sources_supported: bool,
    /// Its rows by `WIRELESS_SOURCE_*`; one that is not built reads zero.
    pub wireless_sources: [WirelessSource; WIRELESS_SOURCE_COUNT],
    /// INPUT.SOURCES answered: bit n of the masks is input source n.
    pub input_sources_supported: bool,
    /// Sources this board can ever offer.
    pub input_sources_valid: u16,
    /// Sources it would accept now.
    pub input_sources_selectable: u16,

    // ── Subharmonic synthesizer ─────────────────────────────────────
    /// By `SUBHARM_PARAM_*` id; flags, mask and mode as whole numbers.
    pub subharm: [f32; SUBHARM_PARAM_COUNT],
    /// Program muted on the masked outputs. Runtime only: not in the bulk
    /// image, never saved.
    pub subharm_solo: bool,

    // ── Tube modeller ───────────────────────────────────────────────
    /// By `TUBE_PARAM_*` index; flags, mask and enums as whole numbers.
    pub tube: [f32; TUBE_PARAM_COUNT],

    // ── Output types and clocks (i2s_config / adat_config sections) ─
    /// Per S/PDIF-or-I2S slot: 0 = S/PDIF, 1 = I2S.
    pub output_types: [u8; 4],
    /// I2S bit clock (LRCLK is the next GPIO); the slave pair in split mode.
    pub i2s_bck_pin: u8,
    pub i2s_bck_pin_slave: u8,
    /// 0 = master and slave share the clock pins, 1 = separate pins.
    pub i2s_clock_pin_mode: u8,
    pub mck_enabled: bool,
    pub mck_pin: u8,
    /// 0 = 128 x fs, 1 = 256 x fs.
    pub mck_multiplier: u8,
    /// ADAT optical output (RP2350).
    pub adat_out_enabled: bool,
    pub adat_out_pin: u8,

    // ── DAC hardware mute (device-level; in the bulk image) ────────
    pub dac_mute_supported: bool,
    pub dac_mute_enabled: bool,
    pub dac_mute_active_low: bool,
    /// GPIO, 0xFF = none.
    pub dac_mute_pin: u8,
    pub dac_mute_hold_ms: u16,
    pub dac_mute_release_ms: u16,

    // ── UART / I2C control interfaces (flash directory, not bulk) ──
    pub ctrl_iface_supported: bool,
    pub uart: UartConfig,
    pub i2c: I2cConfig,
    pub ctrl_status: CtrlIfaceStatus,

    // ── Core 1 mode ─────────────────────────────────────────────────
    pub core1_mode: u8,

    // ── Names (preset directory, not the bulk image) ────────────────
    /// SYS.DEVICE_NAME answers 32 bytes.
    pub device_name_supported: bool,
    /// The board's own name, NUL padded; empty = unnamed.
    pub device_name: [u8; NAME_LEN],
    /// INPUT.SOURCE_NAME answers 32 bytes for source 0.
    pub source_names_supported: bool,
    /// User name of each input source (`INPUT_SOURCE_*`); empty = built-in.
    pub source_names: [[u8; NAME_LEN]; SOURCE_NAME_SLOTS],

    // ── Output latency (flash directory, not the bulk image) ────────
    /// OUTPUT.LATENCY_STATUS answered.
    pub latency_supported: bool,
    pub latency: LatencyStatus,
    pub latency_option_count: u8,
    pub latency_options: [LatencyOption; MAX_LATENCY_OPTIONS],

    // ── Presets ─────────────────────────────────────────────────────
    pub preset_occupied: u16,
    /// What the live preset stores besides the sound, `PRESET_RECALL_*`.
    pub preset_recall: u8,
    pub preset_names: [[u8; CHANNEL_NAME_LEN]; MAX_PRESETS],
    pub active_preset_slot: u8,
    pub preset_startup_mode: u8,
    pub preset_default_slot: u8,

    // ── Raw bulk image ──────────────────────────────────────────────
    /// True once a bulk image has been read from the device.
    pub bulk_valid: bool,
    /// The last bulk image read, kept so unmodeled sections round-trip.
    pub bulk_raw: [u8; BULK_PARAMS_SIZE],
}

impl Default for DspState {
    fn default() -> Self {
        Self {
            platform_id: 0,
            num_channels: 6,
            num_input_channels: 2,
            num_output_channels: 4,
            format_version: 0,
            fw_major: 0,
            fw_minor: 0,
            fw_patch: 0,
            fw_beta: 0,
            compat: COMPAT_UNKNOWN,
            bypass: false,
            input_preamp_db: [0.0; MAX_INPUTS],
            master_volume_db: -20.0,
            startup_volume_mode: 0,
            startup_volume_db: -20.0,
            user_volume_db: 0.0,
            user_mute: false,
            loudness_enabled: false,
            loudness_ref_spl: 83.0,
            loudness_intensity: 100.0,
            loudness_output_mask: 0,
            loudness_treble: true,
            tone_enabled: false,
            tone_mode: 0,
            tone_output_mask: 0,
            tone_bass_db: 0.0,
            tone_treble_db: 0.0,
            tone_tilt_db: 0.0,
            links: [ChannelLink::default(); MAX_CHANNEL_LINKS],
            crossfeed_enabled: false,
            crossfeed_preset: 0,
            crossfeed_freq: 700.0,
            crossfeed_feed: 4.5,
            crossfeed_itd: true,
            crossfeed_output_pair_mask: 0,
            channel_delays: [0.0; MAX_CHANNELS],
            matrix_routing: [[false; MAX_OUTPUTS]; MAX_INPUTS],
            matrix_gain: [[0.0; MAX_OUTPUTS]; MAX_INPUTS],
            matrix_invert: [[false; MAX_OUTPUTS]; MAX_INPUTS],
            output_enabled: [false; MAX_OUTPUTS],
            output_muted: [false; MAX_OUTPUTS],
            output_gain_db: [0.0; MAX_OUTPUTS],
            output_delay_ms: [0.0; MAX_OUTPUTS],
            limiter_enabled: [false; MAX_OUTPUTS],
            limiter_link_group: [0; MAX_OUTPUTS],
            limiter_threshold_db: [0.0; MAX_OUTPUTS],
            limiter_release_ms: [100.0; MAX_OUTPUTS],
            num_pin_outputs: 2,
            output_pins: [6, 7, 8, 9],
            output_pins_r: [7, 6, 9, 8],
            pwm_levels: [2; MAX_PHYSICAL_OUTPUTS],
            output_slot_count: 2,
            outputs_on: true,
            output_slot_count_live: 2,
            outputs_on_live: true,
            filters: [[FilterParams::default(); BANDS_PER_CHANNEL]; MAX_CHANNELS],
            xover: [[FilterParams::default(); MAX_XOVER_BANDS]; MAX_CHANNELS],
            channel_names: [[0u8; CHANNEL_NAME_LEN]; MAX_CHANNELS],
            leveller_enabled: false,
            leveller_speed: 1,
            leveller_lookahead: false,
            leveller_amount: 50.0,
            leveller_max_gain_db: 12.0,
            leveller_gate_db: -60.0,
            leveller_detector_mask: 0x03,
            leveller_apply_mask: 0x03,
            input_source: 0,
            lg_sound_sync_enabled: false,
            spdif_inputs_enabled: 0x01,
            adat_input_enabled: false,
            spdif_rx_count: 1,
            input_enable_mask: INPUT_ENABLE_SPDIF,
            spdif_rx_pins: [5, 20, 21, 22],
            i2s_rx_pins: [1, 2, 3, 4],
            i2s_input_channels: 2,
            i2s_input_rate: 1,
            i2s_clock_mode: 0,
            adat_input_pin: 0xFF,
            adat_input_clock_mode: 0,
            psybass_enabled: false,
            psybass_output_mask: 0,
            psybass_cutoff_hz: 80.0,
            psybass_harmonics_db: 0.0,
            psybass_drive_db: 6.0,
            psybass_character_pct: 50.0,
            psybass_original_db: 0.0,
            upmix: UPMIX_DEFAULTS,
            upmix_v2: [0; UPMIX2_SIZE],
            spatial_enabled: false,
            spatial_mode: 0,
            spatial_pair_mask: 0x01,
            spatial: [0.0; SPATIAL_PARAM_COUNT],
            decode_config: [1; 3],
            decode_supported: false,
            bitstream_supported: false,
            bitstream: SpdifBitstreamStatus::default(),
            radio_present: false,
            bluetooth_supported: false,
            bluetooth_needs_update: false,
            bluetooth_enabled: false,
            wireless_sources_supported: false,
            wireless_sources: [WirelessSource::OFF; WIRELESS_SOURCE_COUNT],
            input_sources_supported: false,
            input_sources_valid: 0,
            input_sources_selectable: 0,
            subharm: SUBHARM_DEFAULTS,
            subharm_solo: false,
            tube: TUBE_DEFAULTS,
            output_types: [0; 4],
            i2s_bck_pin: 14,
            i2s_bck_pin_slave: 26,
            i2s_clock_pin_mode: 0,
            mck_enabled: false,
            mck_pin: 13,
            mck_multiplier: 0,
            adat_out_enabled: false,
            adat_out_pin: 12,
            dac_mute_supported: false,
            dac_mute_enabled: false,
            dac_mute_active_low: true,
            dac_mute_pin: 11,
            dac_mute_hold_ms: 5,
            dac_mute_release_ms: 0,
            ctrl_iface_supported: false,
            uart: UartConfig::default(),
            i2c: I2cConfig::default(),
            ctrl_status: CtrlIfaceStatus::default(),
            core1_mode: 0,
            device_name_supported: false,
            device_name: [0; NAME_LEN],
            source_names_supported: false,
            source_names: [[0; NAME_LEN]; SOURCE_NAME_SLOTS],
            latency_supported: false,
            latency: LatencyStatus { requested_id: 0, effective_id: 0, effective_us: 0, target_frames: 0, batch_frames: 0, pending: false, option_count: 0 },
            latency_option_count: 0,
            latency_options: [LatencyOption { id: 0, flags: 0, latency_us: 0, batch_us: 0, effective_us: 0 }; MAX_LATENCY_OPTIONS],
            preset_occupied: 0,
            preset_recall: 0,
            preset_names: [[0u8; CHANNEL_NAME_LEN]; MAX_PRESETS],
            active_preset_slot: 0,
            preset_startup_mode: 0,
            preset_default_slot: 0,
            bulk_valid: false,
            bulk_raw: [0u8; BULK_PARAMS_SIZE],
        }
    }
}

impl DspState {
    /// The DAC mute's 8 bytes as a board reports them (its own reply and the
    /// bulk image). A mute that is off reads back as all zeros, whatever pin
    /// and timings the board stores for it, so what is known of them stays:
    /// otherwise switching it on again would claim GPIO 0.
    pub(crate) fn read_dac_mute(&mut self, d: &[u8]) {
        self.dac_mute_enabled = d[0] != 0;
        if d[..8].iter().all(|&b| b == 0) {
            return;
        }
        self.dac_mute_active_low = d[1] != 0;
        self.dac_mute_pin = d[2];
        self.dac_mute_hold_ms = u16::from_le_bytes([d[4], d[5]]);
        self.dac_mute_release_ms = u16::from_le_bytes([d[6], d[7]]);
    }

    /// The preamp range (dB) the firmware applies correctly. The firmware
    /// itself doesn't clamp, but RP2040 applies the preamp as a Q28 multiplier
    /// that overflows above +18.06 dB; RP2350 uses a float (+24 dB is the
    /// control-surface span).
    pub fn preamp_range(&self) -> (f32, f32) {
        (-60.0, if self.platform_id == 1 { 24.0 } else { 18.0 })
    }

    /// Platform name string.
    pub fn platform_name(&self) -> &str {
        if self.platform_id == 1 {
            "RP2350"
        } else {
            "RP2040"
        }
    }

    /// Wire channel index of output `output` (0-based).
    pub fn output_channel(&self, output: u8) -> u8 {
        self.num_input_channels + output
    }

    /// Output index of wire channel `ch`, if it is an output.
    pub fn output_of_channel(&self, ch: u8) -> Option<u8> {
        if ch >= self.num_input_channels && ch < self.num_channels {
            Some(ch - self.num_input_channels)
        } else {
            None
        }
    }

    /// The decode settings: enabled, DRC mode, dialnorm mode.
    pub fn decode_config(&self) -> (bool, u8, u8) {
        let [en, drc, dn] = self.decode_config;
        (en != 0, drc.min(2), dn.min(1))
    }

    /// The active input is an S/PDIF receiver whose bitstream is being
    /// decoded: inputs 1-6 carry L, R, C, LFE, Ls, Rs (macOS `spdifDecodeActive`).
    pub fn spdif_decode_active(&self) -> bool {
        matches!(self.input_source, 1 | 4 | 5 | 6) && self.bitstream_supported && self.bitstream.is_decoding()
    }

    /// The name a source shows: the user's name when set, else the built-in
    /// one (macOS `inputSourceTitle`).
    pub fn source_title(&self, source: u8) -> String {
        if let Some(n) = self.source_names.get(source as usize) {
            let end = n.iter().position(|&b| b == 0).unwrap_or(n.len());
            if end > 0 {
                return String::from_utf8_lossy(&n[..end]).into_owned();
            }
        }
        match source {
            0 => "USB".into(),
            1 => if self.spdif_rx_count > 1 { "S/PDIF 1".into() } else { "S/PDIF".into() },
            2 => "I2S".into(),
            3 => "ADAT".into(),
            4..=6 => format!("S/PDIF {}", source - 2),
            7 => "Bluetooth".into(),
            8 => "AirPlay".into(),
            9 => "VBAN".into(),
            _ => format!("Source {source}"),
        }
    }

    /// Slot `slot` runs, or will once an accepted change lands: it holds its
    /// pins, and rules on output types count it.
    pub fn output_slot_in_use(&self, slot: usize) -> bool {
        (self.outputs_on && slot < self.output_slot_count as usize)
            || (self.outputs_on_live && slot < self.output_slot_count_live as usize)
    }

    /// An accepted count or switch change has not landed yet.
    pub fn output_block_pending(&self) -> bool {
        (self.outputs_on, self.output_slot_count) != (self.outputs_on_live, self.output_slot_count_live)
    }

    /// Re-derive the 1.1.6-style input flags the UI shows from the input
    /// block fields: S/PDIF inputs 1..count, and the ADAT block switch.
    pub fn derive_input_flags(&mut self) {
        let count = self.spdif_rx_count.clamp(1, 4);
        self.spdif_inputs_enabled = ((1u16 << count) - 1) as u8;
        self.adat_input_enabled = self.input_enable_mask & INPUT_ENABLE_ADAT != 0;
    }
}

#[cfg(test)]
mod preamp_tests {
    use super::*;

    #[test]
    fn preamp_range_follows_the_chip() {
        let mut s = DspState::default();
        s.platform_id = 0;
        assert_eq!(s.preamp_range(), (-60.0, 18.0));     // RP2040: Q28 overflows above +18.06
        s.platform_id = 1;
        assert_eq!(s.preamp_range(), (-60.0, 24.0));     // RP2350
    }
}
