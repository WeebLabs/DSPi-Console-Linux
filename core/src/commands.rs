//! High-level command functions (mirrors the macOS Console's Commands.swift).
//!
//! Each function combines vendor commands with state updates. Channel
//! arguments are wire channel indices; output arguments are output indices.
//! Every device access goes through `transport::Device`.

use std::thread;
use std::time::Duration;

use log::warn;

use crate::dsp_math::{quantize_band_gain, quantize_delay, quantize_gain, quantize_route_gain};
use crate::links::link_for;
use crate::protocol::*;
use crate::registry::{vc, VendorCommand};
use crate::state::*;
use crate::transport::{pause_while_open, Device, DeviceError, LegacyStatusFamily, VcStatus, ProtocolState, Result};
use crate::types::*;
use crate::DspiCore;

/// Delays before each SYS.PLATFORM read while a board settles after connect.
const READY_DELAYS_MS: [u64; 6] = [0, 100, 200, 400, 800, 1000];
/// Delays before each retry of the bulk read at connect.
const BULK_RETRY_DELAYS_MS: [u64; 3] = [150, 300, 600];

impl DspiCore {
    // ═══════════════════════════════════════════════════════════════
    // Helpers
    // ═══════════════════════════════════════════════════════════════

    /// The connected board's command handle (paged protocol only).
    pub(crate) fn dev(&self) -> Result<Device> {
        self.device_manager.device().ok_or(DeviceError::NotConnected)
    }

    /// SET whose refusal is reported to the user.
    pub(crate) fn send(&self, cmd: &VendorCommand, value: u16, data: &[u8]) -> Result<()> {
        self.dev()?.send_ok(cmd, value, data)
    }

    /// GET that must answer at least `min` bytes.
    pub(crate) fn get_min(&self, cmd: &VendorCommand, value: u16, min: usize) -> Result<Vec<u8>> {
        self.dev()?.get_min(cmd, value, min)
    }

    fn get_u8(&self, cmd: &VendorCommand, value: u16) -> Result<u8> {
        self.dev()?.get_u8(cmd, value)
    }

    /// A SET that replaced a 1.1.6 write-as-read: answers the old status byte.
    fn legacy(&self, cmd: &VendorCommand, value: u16, payload: &[u8], family: LegacyStatusFamily,
              overrides: &[(VcStatus, u8)]) -> Result<u8> {
        let dev = self.dev()?;
        let r = dev.legacy_action(cmd, value, payload, family, overrides);
        if let Err(e) = &r {
            if let Some(s) = e.status() {
                dev.report(cmd, value, s);
            }
        }
        r
    }

    /// `legacy` with the pin family (PIN_CONFIG_* codes).
    fn pin_action(&self, cmd: &VendorCommand, value: u16, payload: &[u8], overrides: &[(VcStatus, u8)]) -> Result<u8> {
        self.legacy(cmd, value, payload, LegacyStatusFamily::Pin, overrides)
    }

    /// Longest delay the firmware's delay line holds (2048 samples on RP2350,
    /// 1024 on RP2040, at 48 kHz).
    pub fn max_delay_ms(&self) -> f32 {
        if self.state.platform_id == 1 {
            42.0
        } else {
            21.0
        }
    }

    // ═══════════════════════════════════════════════════════════════
    // Connect-time sync
    // ═══════════════════════════════════════════════════════════════

    /// Identify the firmware and, if it is compatible, read every parameter.
    /// Returns Ok even for incompatible firmware (check `state.compat`); an
    /// Err means the device could not be talked to at all.
    ///
    /// A 1.1.6 or older board (legacy protocol) is never sent anything here:
    /// its version came from the probe, and it is only offered the update.
    pub fn fetch_all(&mut self) -> Result<()> {
        // Nothing from a previous board may stand in for this one's version
        // (the firmware updater verifies a flash by it)
        let s = &mut self.state;
        (s.fw_major, s.fw_minor, s.fw_patch, s.fw_beta) = (0, 0, 0, 0);
        s.compat = COMPAT_UNKNOWN;
        // Nor its names or latency (read again below for a usable board)
        s.device_name_supported = false;
        s.device_name = [0; NAME_LEN];
        s.source_names_supported = false;
        s.source_names = [[0; NAME_LEN]; SOURCE_NAME_SLOTS];
        s.latency_supported = false;
        s.decode_supported = false;
        s.bitstream_supported = false;
        s.bitstream = SpdifBitstreamStatus::default();
        s.radio_present = false;
        s.bluetooth_supported = false;
        s.bluetooth_needs_update = false;
        s.bluetooth_enabled = false;
        s.wireless_sources_supported = false;
        s.wireless_sources = Default::default();
        s.input_sources_supported = false;
        self.saving = Default::default();
        self.link_hold.clear();
        let mut protocol = self.device_manager.protocol();
        if protocol == ProtocolState::Unknown {
            if let Some(t) = self.device_manager.transport() {
                for delay in [100u64, 200, 400, 800] {
                    if !pause_while_open(&*t, delay) {
                        break;
                    }
                    protocol = t.reprobe();
                    if protocol != ProtocolState::Unknown {
                        break;
                    }
                }
            }
        }
        match protocol {
            ProtocolState::Unknown => return Err(DeviceError::NotConnected),
            ProtocolState::Legacy(info) => {
                // A legacy board is never attached (macOS publishes only its
                // protocol state): keep the defaults, note only what the
                // update banner and the updater need.
                let s = &mut self.state;
                s.platform_id = info.platform_id;
                s.fw_major = info.fw_major;
                s.fw_minor = info.fw_minor;
                s.fw_patch = info.fw_patch;
                s.fw_beta = info.fw_beta;
                self.state.format_version = 0;
                self.state.compat = COMPAT_FIRMWARE_TOO_OLD;
                return Ok(());
            }
            ProtocolState::Unsupported { major } => {
                warn!("Board speaks vendor protocol {major}, newer than this console");
                self.state.compat = COMPAT_FIRMWARE_TOO_NEW;
                return Ok(());
            }
            ProtocolState::Paged { .. } => {}
        }

        // A board still settling after a flash may refuse its first requests.
        let mut ready = Err(DeviceError::NotConnected);
        let open = self.device_manager.transport().ok_or(DeviceError::NotConnected)?;
        for delay in READY_DELAYS_MS {
            if !pause_while_open(&*open, delay) {
                break;
            }
            ready = self.fetch_platform();
            if ready.is_ok() {
                break;
            }
        }
        ready?;

        let mut fetched = self.fetch_all_params();
        for delay in BULK_RETRY_DELAYS_MS {
            if !matches!(fetched, Err(FetchError::Device(_))) || !pause_while_open(&*open, delay) {
                break;
            }
            fetched = self.fetch_all_params();
        }
        match fetched {
            Ok(()) => self.state.compat = COMPAT_OK,
            Err(FetchError::Device(e)) => return Err(e),
            Err(FetchError::Bulk(BulkError::UnsupportedVersion(v))) => {
                self.state.format_version = v;
                self.state.compat = if v > WIRE_FORMAT_VERSION {
                    COMPAT_FIRMWARE_TOO_NEW
                } else {
                    COMPAT_FIRMWARE_TOO_OLD
                };
                return Ok(());
            }
            Err(FetchError::Bulk(BulkError::TooShort)) => {
                self.state.compat = COMPAT_FIRMWARE_TOO_OLD;
                return Ok(());
            }
        }

        let st = &self.state;
        log::debug!(
            "Firmware {}.{}.{} on {}, input source {}, user volume {} dB",
            st.fw_major, st.fw_minor, st.fw_patch, st.platform_name(), st.input_source, st.user_volume_db
        );
        self.fetch_core1_mode_internal();
        self.fetch_subharm_solo_internal();
        let _ = self.fetch_dac_mute();
        let _ = self.fetch_ctrl_ifaces();
        let _ = self.fetch_output_latency();
        // Before the names: Bluetooth's slot is read only on a radio build
        self.fetch_wireless_sources();
        let _ = self.fetch_input_sources();
        let _ = self.fetch_output_block();
        let _ = self.fetch_source_names();
        let _ = self.fetch_device_name();
        let _ = self.fetch_decode_config();
        let _ = self.fetch_bitstream_status();
        self.fetch_preset_directory_internal();
        // Only occupied slots have a name; an empty one is refused.
        for slot in 0..MAX_PRESETS as u8 {
            if self.state.preset_occupied & (1 << slot) != 0 {
                self.fetch_preset_name_internal(slot);
            } else {
                self.state.preset_names[slot as usize] = [0u8; CHANNEL_NAME_LEN];
            }
        }
        self.fetch_saving();
        self.baseline = None;
        self.adopt_fetched_baseline();
        Ok(())
    }

    fn apply_platform(&mut self, info: &PlatformInfo) {
        let s = &mut self.state;
        s.platform_id = info.platform_id;
        s.num_output_channels = info.num_output_channels.min(MAX_OUTPUTS as u8);
        s.fw_major = info.fw_major;
        s.fw_minor = info.fw_minor;
        s.fw_patch = info.fw_patch;
        s.fw_beta = info.fw_beta;
    }

    /// Read platform and firmware version (SYS.PLATFORM).
    pub fn fetch_platform(&mut self) -> Result<PlatformInfo> {
        let data = self.get_min(&vc::SYS::PLATFORM, 0, 4)?;
        let info = parse_platform(&data).ok_or(DeviceError::ShortRead { expected: 4, actual: data.len() })?;
        self.apply_platform(&info);
        Ok(info)
    }

    /// Read the whole bulk image (chunked on USB) and decode it into state.
    fn fetch_all_params(&mut self) -> std::result::Result<(), FetchError> {
        let dev = self.dev().map_err(FetchError::Device)?;
        let data = dev.read_bulk(BULK_PARAMS_SIZE).map_err(FetchError::Device)?;
        if data.is_empty() {
            return Err(FetchError::Bulk(BulkError::TooShort));
        }
        // The version byte first: an older or newer layout is a compat verdict,
        // not a short read.
        if data[0] != WIRE_FORMAT_VERSION {
            return Err(FetchError::Bulk(BulkError::UnsupportedVersion(data[0])));
        }
        decode_bulk(&data, &mut self.state).map_err(FetchError::Bulk)?;
        // Newer than anything still held for a linked channel
        self.link_hold.clear();
        Ok(())
    }

    /// Re-read every parameter after the device changed state on its own
    /// (preset load, sound reset).
    pub fn refresh_params(&mut self) -> Result<()> {
        self.flush_band_writes();
        match self.fetch_all_params() {
            Ok(()) => {
                let _ = self.fetch_output_block();
                Ok(())
            }
            Err(FetchError::Device(e)) => Err(e),
            Err(FetchError::Bulk(_)) => Err(DeviceError::ShortRead { expected: BULK_PARAMS_SIZE, actual: 0 }),
        }
    }

    /// Write the whole state to the device in one bulk SET (chunked on USB).
    /// The device applies it in its main loop once the last byte lands.
    pub fn apply_all_params(&mut self) -> Result<()> {
        if !self.state.bulk_valid {
            return Err(DeviceError::NotConnected);
        }
        let data = encode_bulk(&self.state);
        let dev = self.dev()?;
        // Queued band writes go first, or they would land on top of the image.
        self.flush_band_writes();
        dev.write_bulk(&data)
    }

    /// Wait (up to 1 s) for queued band writes to reach the device, before an
    /// operation that saves, replaces or re-reads the whole state.
    pub(crate) fn flush_band_writes(&self) {
        if !self.device_manager.band_writer().wait_idle(Duration::from_millis(1000)) {
            warn!("Band writes still pending after 1 s");
        }
    }

    /// Meter levels, CPU load and clip flags (MEAS.LEVELS), one poll.
    pub fn fetch_status(&mut self) -> Result<SystemStatus> {
        read_status(&self.dev()?, self.state.num_channels as usize)
    }

    // ═══════════════════════════════════════════════════════════════
    // EQ (FILTER.BAND through the band writer)
    // ═══════════════════════════════════════════════════════════════

    /// Queue a band write; the band writer coalesces and resends it.
    fn write_band(&self, ch: u8, band: u8, p: &FilterParams) -> Result<()> {
        let dev = self.dev()?;
        self.device_manager.band_writer().write(&dev, channel_band_wvalue(ch, band), band_record(p));
        Ok(())
    }

    /// Bypass Master EQ covers the first input pair: these channels' bands do
    /// nothing while it is on, so their curves are flat.
    pub fn channel_eq_bypassed(&self, ch: u8) -> bool {
        self.state.bypass && ch < 2
    }

    /// Set a PEQ band (band 0..9) of wire channel `ch`.
    pub fn set_filter(&mut self, ch: u8, band: u8, mut params: FilterParams) -> Result<()> {
        if ch as usize >= MAX_CHANNELS || band as usize >= BANDS_PER_CHANNEL {
            return Err(DeviceError::InvalidArgument);
        }
        params.gain = quantize_band_gain(params.gain);
        self.store_band(ch, band, params);
        self.write_band(ch, band, &params)
    }

    /// Set crossover band `xband` (0..3) of an output's wire channel `ch`.
    pub fn set_crossover(&mut self, ch: u8, xband: u8, params: FilterParams) -> Result<()> {
        if self.state.output_of_channel(ch).is_none() || xband as usize >= MAX_XOVER_BANDS {
            return Err(DeviceError::InvalidArgument);
        }
        if params.filter_type != FILTER_FLAT && !filter_is_crossover(params.filter_type) {
            return Err(DeviceError::InvalidArgument);
        }
        self.store_xover(ch, xband, params);
        self.write_band(ch, XOVER_BAND_BASE + xband, &params)
    }

    /// Bypass or re-enable one band, keeping its settings. `band` is a PEQ
    /// band (0..9) or a crossover band (20..23).
    pub fn set_band_bypass(&mut self, ch: u8, band: u8, bypass: bool) -> Result<()> {
        let c = ch as usize;
        if c >= MAX_CHANNELS {
            return Err(DeviceError::InvalidArgument);
        }
        if (band as usize) < BANDS_PER_CHANNEL {
            let p = FilterParams { bypass, ..self.state.filters[c][band as usize] };
            self.store_band(ch, band, p);
        } else if (XOVER_BAND_BASE..XOVER_BAND_BASE + MAX_XOVER_BANDS as u8).contains(&band) {
            let xband = band - XOVER_BAND_BASE;
            let p = FilterParams { bypass, ..self.state.xover[c][xband as usize] };
            self.store_xover(ch, xband, p);
        } else {
            return Err(DeviceError::InvalidArgument);
        }
        let dev = self.dev()?;
        self.device_manager.band_writer().write_bypass(&dev, channel_band_wvalue(ch, band), bypass);
        Ok(())
    }

    /// Read one band back from the device. `band` is a PEQ band or 20..23.
    pub fn fetch_filter(&mut self, ch: u8, band: u8) -> Result<FilterParams> {
        let d = self.get_min(&vc::FILTER::BAND, channel_band_wvalue(ch, band), 16)?;
        let params = parse_band_record(&d).ok_or(DeviceError::ShortRead { expected: 16, actual: d.len() })?;
        let c = ch as usize;
        if (band as usize) < BANDS_PER_CHANNEL && c < MAX_CHANNELS {
            self.state.filters[c][band as usize] = params;
        } else if band >= XOVER_BAND_BASE && c < MAX_CHANNELS {
            if let Some(slot) = self.state.xover[c].get_mut((band - XOVER_BAND_BASE) as usize) {
                *slot = params;
            }
        }
        Ok(params)
    }

    // ═══════════════════════════════════════════════════════════════
    // Preamp / Bypass
    // ═══════════════════════════════════════════════════════════════

    /// Every input channel to the same preamp. The all-input SET is retired,
    /// so each input gets its own ROUTE.PREAMP write.
    pub fn set_preamp(&mut self, db: f32) -> Result<()> {
        let (lo, hi) = self.state.preamp_range();
        let val = quantize_gain(db.clamp(lo, hi));
        let n = (self.state.num_input_channels as usize).clamp(1, MAX_INPUTS);
        for i in 0..n {
            self.state.input_preamp_db[i] = val;
        }
        let dev = self.dev()?;
        let mut result = Ok(());
        for i in 0..n {
            // CHANNEL_GAIN sets one input whatever its link does with the
            // others, so linked inputs all end at `val`; a link that holds
            // the gain identical refuses it and needs the plain write.
            let alone = link_for(&self.state.links, i as u8, LINK_S_GAIN, 0).is_some_and(|l| l.keep & LINK_S_GAIN != 0);
            let cmd = if alone { &vc::LINK::CHANNEL_GAIN } else { &vc::ROUTE::PREAMP };
            if let Err(e) = dev.send_ok(cmd, i as u16, &val.to_le_bytes()) {
                result = Err(e);
            }
        }
        result
    }

    /// Per-input preamp (input index 0..num_input_channels-1).
    pub fn set_input_preamp(&mut self, input: u8, db: f32) -> Result<()> {
        if input as usize >= MAX_INPUTS {
            return Err(DeviceError::InvalidArgument);
        }
        let (lo, hi) = self.state.preamp_range();
        let val = quantize_gain(db.clamp(lo, hi));
        if input < self.state.num_input_channels {
            self.store_gain(input, val);
        } else {
            self.state.input_preamp_db[input as usize] = val;
        }
        self.send(&vc::ROUTE::PREAMP, input as u16, &val.to_le_bytes())
    }

    pub fn set_bypass(&mut self, enabled: bool) -> Result<()> {
        self.state.bypass = enabled;
        self.send(&vc::FILTER::EQ_BYPASS, 0, &[enabled as u8])
    }

    // ═══════════════════════════════════════════════════════════════
    // Volume
    // ═══════════════════════════════════════════════════════════════

    /// Device master volume: −128 mutes, otherwise −127..0 dB, rounded as
    /// macOS `roundMasterVolume` does: 0.1 dB steps above −10 dB, 0.5 dB down
    /// to −40 dB, whole dB below.
    pub fn set_master_volume(&mut self, db: f32) -> Result<()> {
        let val = round_master_volume(db);
        self.state.master_volume_db = val;
        self.send(&vc::ROUTE::MASTER_VOLUME, 0, &val.to_le_bytes())
    }

    /// User volume (the value the host's volume slider drives), −60..0 dB.
    pub fn set_user_volume(&mut self, db: f32) -> Result<()> {
        let val = db.clamp(-60.0, 0.0);
        self.state.user_volume_db = val;
        self.send(&vc::ROUTE::USER_VOLUME, 0, &val.to_le_bytes())
    }

    pub fn set_user_mute(&mut self, muted: bool) -> Result<()> {
        self.state.user_mute = muted;
        self.send(&vc::ROUTE::USER_MUTE, 0, &[muted as u8])
    }

    // ═══════════════════════════════════════════════════════════════
    // Delay
    // ═══════════════════════════════════════════════════════════════

    /// Channel delay by wire channel. For an output channel this is the same
    /// value as its output delay, so it goes through the output command.
    pub fn set_delay(&mut self, ch: u8, ms: f32) -> Result<()> {
        if let Some(out) = self.state.output_of_channel(ch) {
            return self.set_output_delay(out, ms);
        }
        if ch as usize >= MAX_CHANNELS {
            return Err(DeviceError::InvalidArgument);
        }
        let val = quantize_delay(ms).clamp(0.0, self.max_delay_ms());
        self.state.channel_delays[ch as usize] = val;
        self.send(&vc::ROUTE::CHANNEL_DELAY, ch as u16, &val.to_le_bytes())
    }

    // ═══════════════════════════════════════════════════════════════
    // Loudness
    // ═══════════════════════════════════════════════════════════════

    pub fn set_loudness(&mut self, enabled: bool) -> Result<()> {
        self.state.loudness_enabled = enabled;
        self.send(&vc::DYN::LOUDNESS_ENABLE, 0, &[enabled as u8])
    }

    pub fn set_loudness_ref(&mut self, spl: f32) -> Result<()> {
        self.state.loudness_ref_spl = spl;
        self.send(&vc::DYN::LOUDNESS_REF, 0, &spl.to_le_bytes())
    }

    pub fn set_loudness_intensity(&mut self, pct: f32) -> Result<()> {
        self.state.loudness_intensity = pct;
        self.send(&vc::DYN::LOUDNESS_INTENSITY, 0, &pct.to_le_bytes())
    }

    /// Compensate the treble too, not only the bass.
    pub fn set_loudness_treble(&mut self, enabled: bool) -> Result<()> {
        self.state.loudness_treble = enabled;
        self.send(&vc::DYN::LOUDNESS_TREBLE, 0, &[enabled as u8])
    }

    /// Bit k: loudness compensates output k.
    pub fn set_loudness_mask(&mut self, mask: u16) -> Result<()> {
        self.state.loudness_output_mask = mask;
        self.send(&vc::DYN::LOUDNESS_MASK, 0, &mask.to_le_bytes())
    }

    // ═══════════════════════════════════════════════════════════════
    // Tone controls
    // ═══════════════════════════════════════════════════════════════

    pub fn set_tone_enabled(&mut self, enabled: bool) -> Result<()> {
        self.state.tone_enabled = enabled;
        self.send(&vc::DYN::TONE_ENABLE, 0, &[enabled as u8])
    }

    /// `TONE_MODE_*`.
    pub fn set_tone_mode(&mut self, mode: u8) -> Result<()> {
        if mode > TONE_MODE_QUAD34 {
            return Err(DeviceError::InvalidArgument);
        }
        self.state.tone_mode = mode;
        self.send(&vc::DYN::TONE_MODE, 0, &[mode])
    }

    /// Bit k: tone runs on output k.
    pub fn set_tone_mask(&mut self, mask: u16) -> Result<()> {
        self.state.tone_output_mask = mask;
        self.send(&vc::DYN::TONE_MASK, 0, &mask.to_le_bytes())
    }

    /// One knob (`TONE_KNOB_*`), -12..+12 dB.
    pub fn set_tone_knob(&mut self, knob: u8, db: f32) -> Result<()> {
        if !db.is_finite() {
            return Err(DeviceError::InvalidArgument);
        }
        let v = db.clamp(-TONE_RANGE_DB, TONE_RANGE_DB);
        let s = &mut self.state;
        let (field, cmd) = match knob {
            TONE_KNOB_BASS => (&mut s.tone_bass_db, vc::DYN::TONE_BASS),
            TONE_KNOB_TREBLE => (&mut s.tone_treble_db, vc::DYN::TONE_TREBLE),
            TONE_KNOB_TILT => (&mut s.tone_tilt_db, vc::DYN::TONE_TILT),
            _ => return Err(DeviceError::InvalidArgument),
        };
        *field = v;
        self.send(&cmd, 0, &v.to_le_bytes())
    }

    // ═══════════════════════════════════════════════════════════════
    // Crossfeed
    // ═══════════════════════════════════════════════════════════════

    pub fn set_crossfeed(&mut self, enabled: bool) -> Result<()> {
        self.state.crossfeed_enabled = enabled;
        self.send(&vc::FX::CROSSFEED_ENABLE, 0, &[enabled as u8])
    }

    /// A preset has its own cutoff and level on the device, which keeps the
    /// custom ones (crossfeed_freq, crossfeed_feed) for when Custom is chosen.
    pub fn set_crossfeed_preset(&mut self, preset: u8) -> Result<()> {
        self.state.crossfeed_preset = preset;
        self.send(&vc::FX::CROSSFEED_PRESET, 0, &[preset])
    }

    pub fn set_crossfeed_freq(&mut self, freq: f32) -> Result<()> {
        self.state.crossfeed_freq = freq;
        self.send(&vc::FX::CROSSFEED_FREQ, 0, &freq.to_le_bytes())
    }

    pub fn set_crossfeed_feed(&mut self, feed: f32) -> Result<()> {
        self.state.crossfeed_feed = feed;
        self.send(&vc::FX::CROSSFEED_FEED, 0, &feed.to_le_bytes())
    }

    pub fn set_crossfeed_itd(&mut self, enabled: bool) -> Result<()> {
        self.state.crossfeed_itd = enabled;
        self.send(&vc::FX::CROSSFEED_ITD, 0, &[enabled as u8])
    }

    /// Bit p: crossfeed runs on output pair p.
    pub fn set_crossfeed_outputs(&mut self, pair_mask: u8) -> Result<()> {
        self.state.crossfeed_output_pair_mask = pair_mask;
        self.send(&vc::FX::CROSSFEED_OUTPUTS, 0, &[pair_mask])
    }

    // ═══════════════════════════════════════════════════════════════
    // Volume Leveller
    // ═══════════════════════════════════════════════════════════════

    pub fn set_leveller_enabled(&mut self, enabled: bool) -> Result<()> {
        self.state.leveller_enabled = enabled;
        self.send(&vc::DYN::LEVELLER_ENABLE, 0, &[enabled as u8])
    }

    pub fn set_leveller_amount(&mut self, pct: f32) -> Result<()> {
        self.state.leveller_amount = pct;
        self.send(&vc::DYN::LEVELLER_AMOUNT, 0, &pct.to_le_bytes())
    }

    pub fn set_leveller_speed(&mut self, speed: u8) -> Result<()> {
        self.state.leveller_speed = speed;
        self.send(&vc::DYN::LEVELLER_SPEED, 0, &[speed])
    }

    pub fn set_leveller_max_gain(&mut self, db: f32) -> Result<()> {
        self.state.leveller_max_gain_db = db;
        self.send(&vc::DYN::LEVELLER_MAX_GAIN, 0, &db.to_le_bytes())
    }

    pub fn set_leveller_lookahead(&mut self, enabled: bool) -> Result<()> {
        self.state.leveller_lookahead = enabled;
        self.send(&vc::DYN::LEVELLER_LOOKAHEAD, 0, &[enabled as u8])
    }

    pub fn set_leveller_gate(&mut self, db: f32) -> Result<()> {
        self.state.leveller_gate_db = db;
        self.send(&vc::DYN::LEVELLER_GATE, 0, &db.to_le_bytes())
    }

    pub fn set_leveller_masks(&mut self, detector: u8, apply: u8) -> Result<()> {
        self.state.leveller_detector_mask = detector;
        self.state.leveller_apply_mask = apply;
        self.send(&vc::DYN::LEVELLER_MASKS, 0, &[detector, apply])
    }

    // ═══════════════════════════════════════════════════════════════
    // Input source / Psychoacoustic bass
    // ═══════════════════════════════════════════════════════════════

    /// 0 = USB, 1 = S/PDIF, 2 = I2S, ... (firmware InputSource).
    pub fn set_input_source(&mut self, source: u8) -> Result<()> {
        if source < INPUT_SOURCE_BLUETOOTH {
            self.send(&vc::INPUT::SOURCE, 0, &[source])?;
            self.state.input_source = source;
            return Ok(());
        }
        // The wireless sources are checked SETs (macOS
        // Commands.setInputSource): the device refuses one with VC_ERR_STATE
        // while its input is off (another console or a reset switched it off
        // since the picker offered it), and the switches are read again.
        let status = self.dev()?.set(&vc::INPUT::SOURCE, 0, &[source], true);
        match status {
            VcStatus::Ok => {
                self.state.input_source = source;
                Ok(())
            }
            VcStatus::VcState => {
                self.fetch_wireless_sources();
                let _ = self.fetch_input_sources();
                Err(DeviceError::from(status))
            }
            s => Err(DeviceError::from(s)),
        }
    }

    /// RADIO.PRESENCE, then RADIO.WL_SOURCES on a board with a radio (every
    /// 1.1.7 build carries the RADIO page, so a plain Pico on a radio build
    /// must not offer Bluetooth). Nothing else on the page is read without a
    /// radio.
    pub fn fetch_wireless_sources(&mut self) {
        let Ok(dev) = self.dev() else { return };
        // A lost read says nothing: what was known stands.
        let Ok(present) = crate::wifi::radio::radio_presence(&dev) else { return };
        let rows = if present && dev.implements(&vc::RADIO::WL_SOURCES) != Some(false) {
            dev.get(&vc::RADIO::WL_SOURCES, 0).ok().and_then(|d| WirelessSource::table(&d))
        } else {
            None
        };
        let needs_update = present
            && dev.implements(&vc::RADIO::WL_SOURCES) == Some(false)
            && dev.implements(&vc::RADIO::BT_AUDIO_STATUS) == Some(true);
        let s = &mut self.state;
        s.bluetooth_needs_update = needs_update;
        s.radio_present = present;
        s.wireless_sources_supported = rows.is_some();
        s.wireless_sources = rows.unwrap_or_default();
        let bt = &s.wireless_sources[WIRELESS_SOURCE_BLUETOOTH as usize];
        s.bluetooth_supported = bt.is_input();
        s.bluetooth_enabled = bt.settings & WIRELESS_ENABLED != 0;
    }

    /// Store one wireless input's settings (`WIRELESS_*` bits; RADIO.WL_SOURCES,
    /// USB only). The device applies them once written: the row reads `queued`
    /// until then. VC_ERR_STATE to turn off the source that is the input.
    pub fn set_wireless_source(&mut self, source: u8, settings: u8) -> Result<()> {
        let status = self.dev()?.set(&vc::RADIO::WL_SOURCES, 0, &[source, settings], true);
        self.fetch_wireless_sources();
        let _ = self.fetch_input_sources();
        if status == VcStatus::Ok { Ok(()) } else { Err(status.into()) }
    }

    /// Which sources this board can offer, and which it accepts now
    /// (INPUT.SOURCES; also announced as NOTIFY 0x16).
    pub fn fetch_input_sources(&mut self) -> Result<()> {
        let r = self.dev().and_then(|d| match d.implements(&vc::INPUT::SOURCES) {
            Some(false) => Err(VcStatus::VcUnknown.into()),
            _ => d.get_min(&vc::INPUT::SOURCES, 0, 4),
        });
        self.state.input_sources_supported = r.is_ok();
        self.apply_input_sources(&r?);
        Ok(())
    }

    /// Two u16s, valid then selectable. A source that cannot exist is never
    /// offered.
    pub(crate) fn apply_input_sources(&mut self, d: &[u8]) {
        let valid = read_u16_le(d, 0);
        self.state.input_sources_supported = true;
        self.state.input_sources_valid = valid;
        self.state.input_sources_selectable = read_u16_le(d, 2) & valid;
    }

    /// After an input block changed; a board without the masks is not asked.
    fn refresh_input_sources(&mut self) {
        if self.state.input_sources_supported {
            let _ = self.fetch_input_sources();
        }
    }

    pub fn set_psybass_enabled(&mut self, enabled: bool) -> Result<()> {
        self.state.psybass_enabled = enabled;
        self.send(&vc::FX::PSYBASS_ENABLE, 0, &[enabled as u8])
    }

    /// Set one psybass parameter (`PSYBASS_PARAM_*`), clamped to its range.
    pub fn set_psybass_param(&mut self, param: u8, value: f32) -> Result<()> {
        let (cmd, v) = match param {
            PSYBASS_PARAM_CUTOFF => (vc::FX::PSYBASS_CUTOFF, value.clamp(30.0, 300.0)),
            PSYBASS_PARAM_HARMONICS => (vc::FX::PSYBASS_HARMONICS, value.clamp(-24.0, 12.0)),
            PSYBASS_PARAM_DRIVE => (vc::FX::PSYBASS_DRIVE, value.clamp(0.0, 18.0)),
            PSYBASS_PARAM_CHARACTER => (vc::FX::PSYBASS_CHARACTER, value.clamp(0.0, 100.0)),
            PSYBASS_PARAM_ORIGINAL => (vc::FX::PSYBASS_ORIGINAL, value.clamp(-60.0, 0.0)),
            _ => return Err(DeviceError::InvalidArgument),
        };
        let s = &mut self.state;
        match param {
            PSYBASS_PARAM_CUTOFF => s.psybass_cutoff_hz = v,
            PSYBASS_PARAM_HARMONICS => s.psybass_harmonics_db = v,
            PSYBASS_PARAM_DRIVE => s.psybass_drive_db = v,
            PSYBASS_PARAM_CHARACTER => s.psybass_character_pct = v,
            _ => s.psybass_original_db = v,
        }
        self.send(&cmd, 0, &v.to_le_bytes())
    }

    // ═══════════════════════════════════════════════════════════════
    // Stereo upmixer, subharmonic synth, tube modeller
    // ═══════════════════════════════════════════════════════════════

    /// Set upmixer parameter `id` (`UPMIX_PARAM_*`) of profile 0.
    pub fn set_upmix_param(&mut self, id: u8, value: f32) -> Result<()> {
        self.set_upmix_profile_param(0, id, value)
    }

    /// Set parameter `id` (`UPMIX_PARAM_*`, 0..17) of upmixer profile
    /// `profile` (macOS `setUpmixParam(profile:)`). The firmware stores the
    /// raw float and refuses an out-of-range source or count, so the value is
    /// clamped here; enable, modes, sources and counts are whole numbers and
    /// presence travels in half-dB steps.
    pub fn set_upmix_profile_param(&mut self, profile: u8, id: u8, value: f32) -> Result<()> {
        let i = id as usize;
        if i >= UPMIX_PROFILE_PARAM_COUNT || profile as usize >= crate::upmix::UPMIX_NUM_PROFILES || !value.is_finite() {
            return Err(DeviceError::InvalidArgument);
        }
        let (lo, hi) = upmix_param_limits(i);
        let mut v = value.clamp(lo, hi);
        if id <= UPMIX_PARAM_SURROUND_MODE || (UPMIX_PARAM_SOURCE_A..=UPMIX_PARAM_ACTIVE_COUNTS).contains(&id) {
            v = v.round();
        } else if id == UPMIX_PARAM_PRESENCE {
            v = (v * 2.0).round() / 2.0;
        }
        let mut p = crate::upmix::profiles(&self.state);
        let prof = &mut p[profile as usize];
        match id {
            UPMIX_PARAM_SOURCE_A => prof.src_a = v as u8,
            UPMIX_PARAM_SOURCE_B => prof.src_b = v as u8,
            UPMIX_PARAM_ACTIVE_COUNTS => prof.active_counts = v as u8 & crate::upmix::UPMIX_COUNTS_MASK,
            UPMIX_PARAM_BACK_OFFSET => prof.back_offset_ms = v,
            _ => prof.base[i] = v,
        }
        crate::upmix::set_profiles(&mut self.state, &p);
        self.send(&UPMIX_COMMANDS[i], profile as u16, &v.to_le_bytes())
    }

    /// Route generated channel `g` (Front A .. Back B) of `profile` to the
    /// outputs in `mask`, with a trim (dB, half-dB steps, -40..+6) and
    /// polarity (FX.UPMIX_ROUTE, wValue = profile << 8 | g). The mask is cut
    /// to the outputs this board has (macOS `setUpmixRoute`).
    pub fn set_upmix_route(&mut self, profile: u8, g: u8, mask: u16, trim_db: f32, invert: bool) -> Result<()> {
        use crate::upmix::{UpmixRoute, UPMIX_NUM_GEN, UPMIX_NUM_PROFILES};
        if profile as usize >= UPMIX_NUM_PROFILES || g as usize >= UPMIX_NUM_GEN || !trim_db.is_finite() {
            return Err(DeviceError::InvalidArgument);
        }
        let outputs = ((1u32 << self.state.num_output_channels.min(16)) - 1) as u16;
        let r = UpmixRoute { out_mask: mask & outputs, trim_q1: UpmixRoute::q1_from_db(trim_db), invert };
        let mut p = crate::upmix::profiles(&self.state);
        p[profile as usize].routes[g as usize] = r;
        crate::upmix::set_profiles(&mut self.state, &p);
        let m = r.out_mask.to_le_bytes();
        self.send(&vc::FX::UPMIX_ROUTE, (profile as u16) << 8 | g as u16, &[m[0], m[1], r.trim_q1 as i8 as u8, r.invert as u8])
    }

    /// Replace a whole profile (a layout template, a reset): the routing
    /// tail first, then the v1 part, so the engine never runs the new modes
    /// with the old routes (macOS `applyUpmixProfile`).
    pub fn apply_upmix_profile(&mut self, profile: u8, prof: &crate::upmix::UpmixProfile) -> Result<()> {
        if profile as usize >= crate::upmix::UPMIX_NUM_PROFILES {
            return Err(DeviceError::InvalidArgument);
        }
        let mut p = crate::upmix::profiles(&self.state);
        let mut q = *prof;
        for (i, b) in q.base.iter_mut().enumerate() {
            let (lo, hi) = UPMIX_LIMITS[i];
            *b = if b.is_finite() { b.clamp(lo, hi) } else { UPMIX_DEFAULTS[i] };
        }
        q.src_a = q.src_a.min(7);
        q.src_b = q.src_b.min(7);
        q.back_offset_ms = if q.back_offset_ms.is_finite() { q.back_offset_ms.clamp(0.0, 10.0) } else { 2.0 };
        p[profile as usize] = q;
        crate::upmix::set_profiles(&mut self.state, &p);
        let q = crate::upmix::profiles(&self.state)[profile as usize];
        let (base, ext) = q.packets();
        self.send(&vc::FX::UPMIX_CONFIG_EXT, profile as u16, &ext)?;
        self.send(&vc::FX::UPMIX_CONFIG, profile as u16, &base)
    }

    /// Read both profiles from the device (FX.UPMIX_CONFIG and
    /// UPMIX_CONFIG_EXT of each), e.g. when the upmixer window opens.
    pub fn fetch_upmix_config(&mut self) -> Result<()> {
        let dev = self.dev()?;
        let mut p = crate::upmix::profiles(&self.state);
        for (k, prof) in p.iter_mut().enumerate() {
            let base = dev.get_min(&vc::FX::UPMIX_CONFIG, k as u16, 44)?;
            let ext = dev.get_min(&vc::FX::UPMIX_CONFIG_EXT, k as u16, 36)?;
            prof.decode_packets(&base, &ext);
        }
        crate::upmix::set_profiles(&mut self.state, &p);
        Ok(())
    }

    /// One profile as the GUI sees it.
    pub fn upmix_profile_info(&self, profile: u8) -> Option<UpmixProfileInfo> {
        let p = crate::upmix::profiles(&self.state).get(profile as usize).copied()?;
        let mut info = UpmixProfileInfo::default();
        info.params[..UPMIX_PARAM_COUNT].copy_from_slice(&p.base);
        info.params[UPMIX_PARAM_SOURCE_A as usize] = p.src_a as f32;
        info.params[UPMIX_PARAM_SOURCE_B as usize] = p.src_b as f32;
        info.params[UPMIX_PARAM_ACTIVE_COUNTS as usize] = p.active_counts as f32;
        info.params[UPMIX_PARAM_BACK_OFFSET as usize] = p.back_offset_ms;
        for (g, r) in p.routes.iter().enumerate() {
            info.route_mask[g] = r.out_mask;
            info.route_trim_db[g] = r.trim_db();
            info.route_invert[g] = r.invert;
        }
        Some(info)
    }

    /// FX.UPMIX_STATUS (32 bytes): the v1 telemetry, then the running
    /// profile, clip bits and the generated channels' peaks.
    pub fn fetch_upmix_status(&self) -> Result<UpmixStatus> {
        read_upmix_status(&self.dev()?)
    }

    // ═══════════════════════════════════════════════════════════════
    // Stereo spatializer
    // ═══════════════════════════════════════════════════════════════

    /// Output pairs the spatializer can run on (2 on RP2040, 4 on RP2350).
    pub fn spatial_pair_count(&self) -> u8 {
        (self.state.num_output_channels / 2).clamp(1, 4)
    }

    /// Set spatializer parameter `id` (`SPATIAL_PARAM_*`): the switch, the
    /// mode (0 width, 1 crosstalk cancellation), the pair mask (cut to the
    /// pairs this board has) or one of the floats, clamped as the firmware
    /// does (macOS `setSpatial*`).
    pub fn set_spatial_param(&mut self, id: u8, value: f32) -> Result<()> {
        if !value.is_finite() {
            return Err(DeviceError::InvalidArgument);
        }
        match id {
            SPATIAL_PARAM_ENABLED => {
                self.state.spatial_enabled = value != 0.0;
                self.send(&vc::FX::SPATIAL_ENABLE, 0, &[self.state.spatial_enabled as u8])
            }
            SPATIAL_PARAM_MODE => {
                self.state.spatial_mode = value.round().clamp(0.0, 1.0) as u8;
                self.send(&vc::FX::SPATIAL_MODE, 0, &[self.state.spatial_mode])
            }
            SPATIAL_PARAM_PAIRS => {
                let all = (1u8 << self.spatial_pair_count()) - 1;
                self.state.spatial_pair_mask = (value.round().clamp(0.0, 255.0) as u8) & all;
                self.send(&vc::FX::SPATIAL_PAIRS, 0, &[self.state.spatial_pair_mask])
            }
            SPATIAL_PARAM_WIDTH..=SPATIAL_PARAM_TRIM => {
                let k = (id - SPATIAL_PARAM_WIDTH) as usize;
                let (lo, hi) = SPATIAL_LIMITS[k];
                let v = value.clamp(lo, hi);
                self.state.spatial[k] = v;
                self.send(&SPATIAL_FLOAT_COMMANDS[k], 0, &v.to_le_bytes())
            }
            _ => Err(DeviceError::InvalidArgument),
        }
    }

    /// Current value of spatializer parameter `id`.
    pub fn spatial_param(&self, id: u8) -> f32 {
        let s = &self.state;
        match id {
            SPATIAL_PARAM_ENABLED => s.spatial_enabled as u8 as f32,
            SPATIAL_PARAM_MODE => s.spatial_mode as f32,
            SPATIAL_PARAM_PAIRS => s.spatial_pair_mask as f32,
            SPATIAL_PARAM_WIDTH..=SPATIAL_PARAM_TRIM => s.spatial[(id - SPATIAL_PARAM_WIDTH) as usize],
            _ => 0.0,
        }
    }

    /// The whole spatializer config in one write (FX.SPATIAL_CONFIG):
    /// a starting point, or a reset (macOS `applySpatialConfig`).
    pub fn apply_spatial_config(&mut self, enabled: bool, mode: u8, pairs: u8, floats: &[f32; SPATIAL_PARAM_COUNT]) -> Result<()> {
        let all = (1u8 << self.spatial_pair_count()) - 1;
        let s = &mut self.state;
        s.spatial_enabled = enabled;
        s.spatial_mode = mode.min(1);
        s.spatial_pair_mask = pairs & all;
        for k in 0..SPATIAL_PARAM_COUNT {
            let (lo, hi) = SPATIAL_LIMITS[k];
            s.spatial[k] = if floats[k].is_finite() { floats[k].clamp(lo, hi) } else { SPATIAL_DEFAULTS[k] };
        }
        let mut d = [0u8; SPATIAL_CONFIG_SIZE];
        d[0] = s.spatial_enabled as u8;
        d[1] = s.spatial_mode;
        d[2] = s.spatial_pair_mask;
        for k in 0..SPATIAL_PARAM_COUNT {
            d[4 + 4 * k..8 + 4 * k].copy_from_slice(&s.spatial[k].to_le_bytes());
        }
        self.send(&vc::FX::SPATIAL_CONFIG, 0, &d)
    }

    /// Read the spatializer config from the device (FX.SPATIAL_CONFIG).
    pub fn fetch_spatial_config(&mut self) -> Result<()> {
        let d = self.get_min(&vc::FX::SPATIAL_CONFIG, 0, SPATIAL_CONFIG_SIZE)?;
        let s = &mut self.state;
        s.spatial_enabled = d[0] != 0;
        s.spatial_mode = d[1].min(1);
        s.spatial_pair_mask = d[2];
        for k in 0..SPATIAL_PARAM_COUNT {
            s.spatial[k] = f32::from_le_bytes([d[4 + 4 * k], d[5 + 4 * k], d[6 + 4 * k], d[7 + 4 * k]]);
        }
        Ok(())
    }

    /// Set subharmonic synth parameter `id` (`SUBHARM_PARAM_*`), clamped.
    pub fn set_subharm_param(&mut self, id: u8, value: f32) -> Result<()> {
        let i = id as usize;
        if i >= SUBHARM_PARAM_COUNT {
            return Err(DeviceError::InvalidArgument);
        }
        let (lo, hi) = SUBHARM_LIMITS[i];
        let whole = matches!(id, SUBHARM_PARAM_ENABLED | SUBHARM_PARAM_MASK | SUBHARM_PARAM_SELECT | SUBHARM_PARAM_LINK);
        let v = if whole { value.round().clamp(lo, hi) } else { value.clamp(lo, hi) };
        self.state.subharm[i] = v;
        let cmd = &SUBHARM_COMMANDS[i];
        match id {
            SUBHARM_PARAM_MASK => self.send(cmd, 0, &(v as u16).to_le_bytes()),
            _ if whole => self.send(cmd, 0, &[v as u8]),
            _ => self.send(cmd, 0, &v.to_le_bytes()),
        }
    }

    /// Mute the program on the subharm outputs so the sub is heard alone.
    pub fn set_subharm_solo(&mut self, solo: bool) -> Result<()> {
        self.state.subharm_solo = solo;
        self.send(&vc::FX::SUBHARM_SOLO, 0, &[solo as u8])
    }

    pub(crate) fn fetch_subharm_solo_internal(&mut self) {
        if let Ok(v) = self.get_u8(&vc::FX::SUBHARM_SOLO, 0) {
            self.state.subharm_solo = v != 0;
        }
    }

    /// How far the current settings can push the signal above its input, dB.
    pub fn fetch_subharm_headroom(&self) -> Result<f32> {
        read_subharm_headroom(&self.dev()?)
    }

    /// Decaying peak of the synthesized sub on each output, 0..1.
    pub fn fetch_subharm_meter(&self) -> Result<[f32; MAX_OUTPUTS]> {
        read_subharm_meter(&self.dev()?, self.state.num_output_channels as usize)
    }

    /// Set tube parameter `idx` (`TUBE_PARAM_*`), clamped. Mirrors the
    /// firmware: choosing a tube type copies its character row, and editing a
    /// character value makes the type Custom (our own writes are not echoed).
    pub fn set_tube_param(&mut self, idx: u8, value: f32) -> Result<()> {
        let i = idx as usize;
        if i >= TUBE_PARAM_COUNT {
            return Err(DeviceError::InvalidArgument);
        }
        let (lo, hi) = TUBE_LIMITS[i];
        let whole = matches!(
            idx,
            TUBE_PARAM_ENABLED | TUBE_PARAM_MASK | TUBE_PARAM_TYPE | TUBE_PARAM_RECTIFIER | TUBE_PARAM_XFMR
        );
        let v = if whole { value.round().clamp(lo, hi) } else { value.clamp(lo, hi) };
        let t = &mut self.state.tube;
        let character = TUBE_PARAM_BIAS as usize..=TUBE_PARAM_SAG as usize;
        if idx == TUBE_PARAM_TYPE && v >= 1.0 {
            t[character].copy_from_slice(&TUBE_ROWS[v as usize - 1]);
        } else if character.contains(&i) && t[i] != v {
            t[TUBE_PARAM_TYPE as usize] = 0.0;
        }
        t[i] = v;
        self.send(&TUBE_COMMANDS[i], 0, &v.to_le_bytes())
    }

    // ═══════════════════════════════════════════════════════════════
    // DAC hardware mute, LG Sound Sync, UART / I2C control
    // ═══════════════════════════════════════════════════════════════

    /// Send a DAC mute config. The device validates and applies it later in
    /// its main loop, so read it back with `fetch_dac_mute` about 150 ms
    /// afterwards.
    pub fn set_dac_mute(&mut self, enabled: bool, active_low: bool, pin: u8, hold_ms: u16, release_ms: u16) -> Result<()> {
        let mut d = [0u8; 16];
        d[0] = enabled as u8;
        d[1] = active_low as u8;
        d[2] = pin;
        d[4..6].copy_from_slice(&hold_ms.to_le_bytes());
        d[6..8].copy_from_slice(&release_ms.to_le_bytes());
        self.send(&vc::OUTPUT::DAC_MUTE_CONFIG, 0, &d)?;
        // Shown at once; the caller reads back what the device kept
        let s = &mut self.state;
        (s.dac_mute_enabled, s.dac_mute_active_low, s.dac_mute_pin) = (enabled, active_low, pin);
        (s.dac_mute_hold_ms, s.dac_mute_release_ms) = (hold_ms, release_ms);
        Ok(())
    }

    /// Read the DAC mute config the device is using (also the support probe).
    pub fn fetch_dac_mute(&mut self) -> Result<()> {
        let d = self.get_min(&vc::OUTPUT::DAC_MUTE_CONFIG, 0, 8)?;
        let s = &mut self.state;
        s.dac_mute_supported = true;
        s.read_dac_mute(&d);
        // Keep the raw image in step: a later bulk SET would re-apply it
        if s.bulk_valid {
            s.bulk_raw[OFF_DAC_HW_MUTE..OFF_DAC_HW_MUTE + 8].copy_from_slice(&d[..8]);
        }
        Ok(())
    }

    // ═══════════════════════════════════════════════════════════════
    // Output latency (OUTPUT.LATENCY*, macOS fetchOutputLatency)
    // ═══════════════════════════════════════════════════════════════

    /// Read the latency status (12 bytes; a refusal or short reply means the
    /// firmware predates the setting).
    pub fn fetch_latency_status(&self) -> Result<LatencyStatus> {
        read_latency_status(&self.dev()?)
    }

    /// Read the latency status and option table into the state. A failed
    /// status read marks the setting unsupported, which hides it.
    pub fn fetch_output_latency(&mut self) -> Result<()> {
        let status = match self.fetch_latency_status() {
            Ok(s) => s,
            Err(e) => {
                self.state.latency_supported = false;
                return Err(e);
            }
        };
        let len = (status.option_count as usize).min(MAX_LATENCY_OPTIONS) * 8;
        let options = self.dev()?.get_len(&vc::OUTPUT::LATENCY_OPTIONS, 0, len as u16).map(|d| LatencyOption::table(&d));
        let s = &mut self.state;
        s.latency = status;
        // A failed table read keeps the last table
        if let Ok(t) = options {
            s.latency_options = [LatencyOption::default(); MAX_LATENCY_OPTIONS];
            s.latency_options[..t.len()].copy_from_slice(&t);
            s.latency_option_count = t.len() as u8;
        }
        s.latency_supported = true;
        Ok(())
    }

    /// Select a latency option. The device stores it and restarts the
    /// outputs on its main loop, reporting `pending` until then: poll
    /// `fetch_latency_status`, then `fetch_output_latency`. Options with
    /// `LATENCY_FLAG_NOT_PWM` are refused (VC_ERR_STATE) while a slot is PWM.
    pub fn set_output_latency(&mut self, id: u8) -> Result<()> {
        self.send(&vc::OUTPUT::LATENCY, 0, &[id])?;
        // Stored at once (the poll then reads what it runs as)
        self.state.latency.requested_id = id;
        Ok(())
    }

    /// Any output slot in use is PWM (macOS `anySlotIsPWM`): one that does
    /// not run limits nothing.
    pub fn any_slot_pwm(&self) -> bool {
        let n = (self.state.num_pin_outputs as usize).min(MAX_PHYSICAL_OUTPUTS);
        (0..n).any(|k| self.state.output_types[k] == OUTPUT_TYPE_PWM && self.state.output_slot_in_use(k))
    }

    // ═══════════════════════════════════════════════════════════════
    // Main output count and switch (OUTPUT.SLOT_COUNT, OUTPUT.ENABLE)
    // ═══════════════════════════════════════════════════════════════

    /// OUTPUT.ENABLE exists in RP2350 builds only.
    pub fn has_output_switch(&self) -> bool {
        self.dev().ok().and_then(|d| d.implements_set(&vc::OUTPUT::ENABLE)).unwrap_or(self.state.platform_id == 1)
    }

    /// How many output slots run, 1..slots. A PIN_CONFIG_* status; an accepted
    /// change is live only after `await_output_block`.
    pub fn set_output_slot_count(&mut self, count: u8) -> Result<u8> {
        if count == 0 || count > self.state.num_pin_outputs {
            return Ok(PIN_CONFIG_INVALID_PARAM);
        }
        let st = self.pin_action(&vc::OUTPUT::SLOT_COUNT, 0, &[count], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.output_slot_count = count;
        }
        Ok(st)
    }

    /// The main outputs' switch. As `set_output_slot_count`.
    pub fn set_outputs_enabled(&mut self, on: bool) -> Result<u8> {
        if !self.has_output_switch() {
            return Ok(PIN_CONFIG_INVALID_OUTPUT);
        }
        let st = self.pin_action(&vc::OUTPUT::ENABLE, 0, &[on as u8], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.outputs_on = on;
        }
        Ok(st)
    }

    /// Read what runs now. True once it is what was last accepted.
    pub fn fetch_output_block(&mut self) -> Result<bool> {
        let count = self.get_u8(&vc::OUTPUT::SLOT_COUNT, 0)?;
        let on = if self.has_output_switch() { self.get_u8(&vc::OUTPUT::ENABLE, 0)? != 0 } else { true };
        (self.state.output_slot_count_live, self.state.outputs_on_live) = (count, on);
        Ok(!self.state.output_block_pending())
    }

    /// Wait until the device has made an accepted change (3 s at most): only
    /// then are the pins of a stopped slot free. False when it never did; the
    /// state then shows what runs.
    pub fn await_output_block(&mut self) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(true) = self.fetch_output_block() {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                self.give_up_output_block();
                return false;
            }
            thread::sleep(Duration::from_millis(30));
        }
    }

    /// The accepted change never came: show what runs.
    pub fn give_up_output_block(&mut self) {
        let s = &mut self.state;
        (s.output_slot_count, s.outputs_on) = (s.output_slot_count_live, s.outputs_on_live);
    }

    // ═══════════════════════════════════════════════════════════════
    // Board and input source names (macOS fetchDeviceName / fetchInputSourceNames)
    // ═══════════════════════════════════════════════════════════════

    /// Read the board name. Supported only when the reply is 32 bytes.
    pub fn fetch_device_name(&mut self) -> Result<()> {
        let r = self.dev().and_then(|d| d.get_len(&vc::SYS::DEVICE_NAME, 0, NAME_LEN as u16));
        let s = &mut self.state;
        match r {
            Ok(d) if d.len() == NAME_LEN => {
                s.device_name_supported = true;
                s.device_name = decode_name(&d);
                Ok(())
            }
            Ok(d) => {
                s.device_name_supported = false;
                s.device_name = [0; NAME_LEN];
                Err(DeviceError::ShortRead { expected: NAME_LEN, actual: d.len() })
            }
            Err(e) => {
                s.device_name_supported = false;
                s.device_name = [0; NAME_LEN];
                Err(e)
            }
        }
    }

    /// Store the board name (sanitized; empty clears it). The device writes
    /// flash on its main loop and echoes the name as NOTIFY 0x10.
    pub fn set_device_name(&mut self, name: &str) -> Result<()> {
        if !self.state.device_name_supported {
            return Err(DeviceError::InvalidArgument);
        }
        let clean = sanitize_name(name);
        let mut d = [0u8; NAME_LEN];
        d[..clean.len()].copy_from_slice(clean.as_bytes());
        self.state.device_name = d;
        self.send(&vc::SYS::DEVICE_NAME, 0, &d)
    }

    /// The sources that can carry a name: 0..=6, plus Bluetooth (7) on a
    /// build with the radio.
    fn named_sources(&self) -> Result<Vec<u8>> {
        // Bluetooth's slot exists only on radio builds; a build without it
        // skips the read (macOS fetchInputSourceNames)
        let bluetooth = self.dev()?.implements(&vc::RADIO::BT_AUDIO_STATUS) != Some(false);
        let mut v: Vec<u8> = (0..INPUT_SOURCE_BLUETOOTH).collect();
        if bluetooth {
            v.push(INPUT_SOURCE_BLUETOOTH);
        }
        Ok(v)
    }

    /// Read every source name. Source 0's reply decides support; a later
    /// failed read leaves that source on its built-in name.
    pub fn fetch_source_names(&mut self) -> Result<()> {
        let mut names = [[0u8; NAME_LEN]; SOURCE_NAME_SLOTS];
        let mut supported = false;
        let dev = self.dev();
        if let Ok(dev) = &dev {
            for src in self.named_sources()? {
                let d = dev.get_len(&vc::INPUT::SOURCE_NAME, src as u16, NAME_LEN as u16);
                let ok = matches!(&d, Ok(d) if d.len() == NAME_LEN);
                if src == 0 {
                    if !ok {
                        break;
                    }
                    supported = true;
                }
                if let (true, Ok(d)) = (ok, d) {
                    names[src as usize] = decode_name(&d);
                }
            }
        }
        self.state.source_names_supported = supported;
        self.state.source_names = names;
        dev.map(|_| ())
    }

    /// Store one source's name (sanitized; empty restores the built-in
    /// one). Echoed as NOTIFY 0x0F once it is in flash.
    pub fn set_source_name(&mut self, source: u8, name: &str) -> Result<()> {
        if !self.state.source_names_supported || source as usize >= SOURCE_NAME_SLOTS {
            return Err(DeviceError::InvalidArgument);
        }
        let clean = sanitize_name(name);
        let mut d = [0u8; NAME_LEN];
        d[..clean.len()].copy_from_slice(clean.as_bytes());
        self.state.source_names[source as usize] = d;
        self.send(&vc::INPUT::SOURCE_NAME, source as u16, &d)
    }

    /// Pulse the mute output for about a second. 0 = started, 3 = disabled.
    pub fn test_dac_mute(&self) -> Result<u8> {
        self.pin_action(&vc::OUTPUT::DAC_MUTE_TEST, 0, &[], &[(VcStatus::VcState, 3)])
    }

    /// LG Sound Sync on or off (live; saved with the preset).
    pub fn set_lg_sound_sync(&mut self, enabled: bool) -> Result<()> {
        self.state.lg_sound_sync_enabled = enabled;
        self.send(&vc::INPUT::LG_SOUND_SYNC_ENABLE, 0, &[enabled as u8])
    }

    pub fn fetch_lg_status(&self) -> Result<LgStatus> {
        let d = self.get_min(&vc::INPUT::LG_SOUND_SYNC_STATUS, 0, 4)?;
        Ok(LgStatus { enabled: d[0] != 0, present: d[1] != 0, volume: d[2], muted: d[3] != 0 })
    }

    /// Read both control interface configs and their status. A device that
    /// does not answer the status request has no control interfaces.
    pub fn fetch_ctrl_ifaces(&mut self) -> Result<()> {
        let st = match self.get_min(&vc::XPORT::STATUS, 0, 5) {
            Ok(d) => d,
            Err(e) => {
                self.state.ctrl_iface_supported = false;
                return Err(e);
            }
        };
        let u = self.get_min(&vc::XPORT::UART_CONFIG, 0, 8)?;
        let i = self.get_min(&vc::XPORT::I2C_CONFIG, 0, 4)?;
        let s = &mut self.state;
        s.ctrl_iface_supported = true;
        s.ctrl_status = CtrlIfaceStatus {
            uart_last_status: st[0],
            uart_live: st[1] != 0,
            i2c_last_status: st[2],
            i2c_live: st[3] != 0,
            protocol_version: st[4],
        };
        s.uart = UartConfig {
            enabled: u[0] != 0,
            tx_pin: u[1],
            rx_pin: u[2],
            notify: u[3] != 0,
            baud: u32::from_le_bytes([u[4], u[5], u[6], u[7]]),
        };
        s.i2c = I2cConfig { enabled: i[0] != 0, sda_pin: i[1], scl_pin: i[2], address: i[3] };
        Ok(())
    }

    /// Send a UART config; the device applies it later (read the outcome
    /// with `fetch_ctrl_ifaces` about 250 ms afterwards). 1.1.7 refuses a bad
    /// baud or pin at once: that refusal comes back as a PIN_CONFIG_* code
    /// (0xFF for no verdict); PIN_CONFIG_SUCCESS means it was accepted.
    pub fn set_uart(&mut self, c: UartConfig) -> Result<u8> {
        let status = self.dev()?.set(&vc::XPORT::UART_CONFIG, 0, &c.encode(), true);
        Ok(ctrl_iface_refusal(status).unwrap_or(PIN_CONFIG_SUCCESS))
    }

    /// `set_uart` for the I2C target interface.
    pub fn set_i2c(&mut self, c: I2cConfig) -> Result<u8> {
        let status = self.dev()?.set(&vc::XPORT::I2C_CONFIG, 0, &c.encode(), true);
        Ok(ctrl_iface_refusal(status).unwrap_or(PIN_CONFIG_SUCCESS))
    }

    /// Bit k: psybass processes output k.
    pub fn set_psybass_mask(&mut self, mask: u16) -> Result<()> {
        self.state.psybass_output_mask = mask;
        self.send(&vc::FX::PSYBASS_MASK, 0, &mask.to_le_bytes())
    }

    // ═══════════════════════════════════════════════════════════════
    // Matrix Mixer
    // ═══════════════════════════════════════════════════════════════

    pub fn set_matrix_route(&mut self, input: u8, output: u8, enabled: bool, gain: f32, invert: bool) -> Result<()> {
        let (i, o) = (input as usize, output as usize);
        if i >= MAX_INPUTS || o >= MAX_OUTPUTS {
            return Err(DeviceError::InvalidArgument);
        }
        let gain = quantize_route_gain(gain);
        self.state.matrix_routing[i][o] = enabled;
        self.state.matrix_gain[i][o] = gain;
        self.state.matrix_invert[i][o] = invert;
        let packet = matrix_route_packet(enabled, gain, invert);
        self.send(&vc::ROUTE::MATRIX_ROUTE, matrix_route_wvalue(input, output), &packet)
    }

    // ═══════════════════════════════════════════════════════════════
    // Outputs
    // ═══════════════════════════════════════════════════════════════

    /// Enable/disable an output. The firmware may refuse an enable that
    /// conflicts with the Core 1 EQ worker, so the result is read back rather
    /// than assumed.
    pub fn set_output_enable(&mut self, output: u8, enabled: bool) -> Result<bool> {
        if output as usize >= MAX_OUTPUTS {
            return Err(DeviceError::InvalidArgument);
        }
        let sent = self.send(&vc::ROUTE::OUTPUT_ENABLE, output as u16, &[enabled as u8]);
        let actual = match self.get_u8(&vc::ROUTE::OUTPUT_ENABLE, output as u16) {
            Ok(v) => v != 0,
            Err(_) => {
                sent?;
                enabled
            }
        };
        self.state.output_enabled[output as usize] = actual;
        self.fetch_core1_mode_internal();
        Ok(actual)
    }

    pub fn set_output_gain(&mut self, output: u8, db: f32) -> Result<()> {
        if output as usize >= MAX_OUTPUTS {
            return Err(DeviceError::InvalidArgument);
        }
        let val = quantize_gain(db);
        self.store_output_gain(output, val);
        self.send(&vc::ROUTE::OUTPUT_GAIN, output as u16, &val.to_le_bytes())
    }

    pub fn set_output_mute(&mut self, output: u8, muted: bool) -> Result<()> {
        if output as usize >= MAX_OUTPUTS {
            return Err(DeviceError::InvalidArgument);
        }
        self.store_mute(output, muted);
        self.send(&vc::ROUTE::OUTPUT_MUTE, output as u16, &[muted as u8])
    }

    pub fn set_output_delay(&mut self, output: u8, ms: f32) -> Result<()> {
        if output as usize >= MAX_OUTPUTS {
            return Err(DeviceError::InvalidArgument);
        }
        let val = quantize_delay(ms).clamp(0.0, self.max_delay_ms());
        self.store_output_delay(output, val);
        self.send(&vc::ROUTE::OUTPUT_DELAY, output as u16, &val.to_le_bytes())
    }

    // ═══════════════════════════════════════════════════════════════
    // Output Limiter
    // ═══════════════════════════════════════════════════════════════

    /// Set one limiter parameter (`LIMITER_PARAM_*`) of `output`, or of every
    /// output when `output` is `LIMITER_ALL_OUTPUTS`. Values are clamped the
    /// way the firmware clamps them.
    pub fn set_limiter_param(&mut self, output: u8, param: u8, value: f32) -> Result<()> {
        let value = match param {
            LIMITER_PARAM_ENABLED => (value != 0.0) as u8 as f32,
            LIMITER_PARAM_THRESHOLD_DB => value.clamp(-30.0, 0.0),
            LIMITER_PARAM_RELEASE_MS => value.clamp(10.0, 1000.0),
            LIMITER_PARAM_LINK_GROUP => value.round().clamp(0.0, 4.0),
            _ => return Err(DeviceError::InvalidArgument),
        };
        let outputs: Vec<usize> = if output == LIMITER_ALL_OUTPUTS {
            (0..self.state.num_output_channels as usize).collect()
        } else if (output as usize) < MAX_OUTPUTS {
            vec![output as usize]
        } else {
            return Err(DeviceError::InvalidArgument);
        };
        let count = (self.state.num_output_channels as usize).min(MAX_OUTPUTS);
        let s = &mut self.state;
        if output == LIMITER_ALL_OUTPUTS || param != LIMITER_PARAM_LINK_GROUP {
            // An enable, threshold or release edit reaches every member of
            // the output's link group, as the firmware does (macOS
            // `LimiterGang.edit`). Every output for the all-outputs form.
            let group = if output == LIMITER_ALL_OUTPUTS { 0 } else { s.limiter_link_group[output as usize] };
            for o in 0..MAX_OUTPUTS {
                let member = outputs.contains(&o) || (group != 0 && o < count && s.limiter_link_group[o] == group);
                if !member {
                    continue;
                }
                match param {
                    LIMITER_PARAM_ENABLED => s.limiter_enabled[o] = value != 0.0,
                    LIMITER_PARAM_THRESHOLD_DB => s.limiter_threshold_db[o] = value,
                    LIMITER_PARAM_RELEASE_MS => s.limiter_release_ms[o] = value,
                    _ => s.limiter_link_group[o] = value as u8,
                }
            }
        } else {
            // Joining a group adopts the settings of its lowest-numbered other
            // member; the first member keeps its own and leaving keeps the
            // current ones (macOS `LimiterGang.setGroup`).
            let o = output as usize;
            let g = value as u8;
            s.limiter_link_group[o] = g;
            if g != 0 {
                if let Some(p) = (0..count).find(|&k| k != o && s.limiter_link_group[k] == g) {
                    s.limiter_enabled[o] = s.limiter_enabled[p];
                    s.limiter_threshold_db[o] = s.limiter_threshold_db[p];
                    s.limiter_release_ms[o] = s.limiter_release_ms[p];
                }
            }
        }
        self.send(&LIMITER_COMMANDS[param as usize], output as u16, &value.to_le_bytes())
    }

    /// Current gain reduction per output in dB (positive = reducing).
    pub fn fetch_limiter_meter(&mut self) -> Result<[f32; MAX_OUTPUTS]> {
        read_limiter_meter(&self.dev()?, self.state.num_output_channels as usize)
    }

    // ═══════════════════════════════════════════════════════════════
    // Core 1 Mode
    // ═══════════════════════════════════════════════════════════════

    pub fn fetch_core1_mode(&mut self) -> Result<u8> {
        let v = self.get_u8(&vc::SYS::CORE1_MODE, 0)?;
        self.state.core1_mode = v;
        Ok(v)
    }

    pub(crate) fn fetch_core1_mode_internal(&mut self) {
        if let Err(e) = self.fetch_core1_mode() {
            warn!("Failed to fetch core1 mode: {e}");
        }
    }

    pub fn check_core1_conflict(&mut self, output: u8) -> Result<bool> {
        Ok(self.get_u8(&vc::ROUTE::OUTPUT_ENABLE_CONFLICT, output as u16)? != 0)
    }

    // ═══════════════════════════════════════════════════════════════
    // Pins
    // ═══════════════════════════════════════════════════════════════
    //
    // The 1.1.6 write-as-read setters are SETs now; their PIN_CONFIG_*
    // answer is recovered from the result. The state follows only on success.

    /// Set the GPIO of a physical output slot (the left pin of a PWM slot).
    /// PIN_RESET_TO_DEFAULT restores the platform default.
    pub fn set_output_pin(&mut self, slot: u8, pin: u8) -> Result<u8> {
        let status = self.pin_action(&vc::OUTPUT::PIN, slot as u16, &[pin], &[])?;
        if status == PIN_CONFIG_SUCCESS {
            if pin == PIN_RESET_TO_DEFAULT {
                // Reset to the platform default: read back which pin that is
                self.fetch_output_pin(slot)?;
            } else if let Some(p) = self.state.output_pins.get_mut(slot as usize) {
                *p = pin;
            }
            // The device moves the right pin to the new left pin's partner
            // when the pair breaks (macOS re-reads OUTPUT.PIN_R too).
            let _ = self.fetch_output_pin_r(slot);
        }
        Ok(status)
    }

    pub fn fetch_output_pin_r(&mut self, slot: u8) -> Result<u8> {
        let v = self.get_u8(&vc::OUTPUT::PIN_R, slot as u16)?;
        if let Some(p) = self.state.output_pins_r.get_mut(slot as usize) {
            *p = v;
        }
        Ok(v)
    }

    /// A slot's PWM right pin; it must pair with the left pin whatever the
    /// slot type. PIN_RESET_TO_DEFAULT restores the left pin's partner.
    pub fn set_output_pin_r(&mut self, slot: u8, pin: u8) -> Result<u8> {
        let status = self.pin_action(&vc::OUTPUT::PIN_R, slot as u16, &[pin], &[])?;
        if status == PIN_CONFIG_SUCCESS {
            if pin == PIN_RESET_TO_DEFAULT {
                self.fetch_output_pin_r(slot)?;
            } else if let Some(p) = self.state.output_pins_r.get_mut(slot as usize) {
                *p = pin;
            }
        }
        Ok(status)
    }

    /// A slot's PWM quality level, 0 Low, 1 Medium, 2 High (stored for every
    /// slot type, applied on the main loop).
    pub fn set_pwm_level(&mut self, slot: u8, level: u8) -> Result<()> {
        if level > 2 || slot as usize >= MAX_PHYSICAL_OUTPUTS {
            return Err(DeviceError::InvalidArgument);
        }
        self.state.pwm_levels[slot as usize] = level;
        self.send(&vc::OUTPUT::PWM_LEVEL, slot as u16, &[level])
    }

    pub fn fetch_output_pin(&mut self, slot: u8) -> Result<u8> {
        let v = self.get_u8(&vc::OUTPUT::PIN, slot as u16)?;
        if let Some(p) = self.state.output_pins.get_mut(slot as usize) {
            *p = v;
        }
        Ok(v)
    }

    /// Slot type: 0 = S/PDIF, 1 = I2S, 2 = PWM.
    pub fn set_output_type(&mut self, slot: u8, kind: u8) -> Result<u8> {
        let st = self.pin_action(&vc::OUTPUT::TYPE, slot as u16, &[kind], &[(VcStatus::VcValue, 1)])?;
        if st == PIN_CONFIG_SUCCESS {
            if let Some(t) = self.state.output_types.get_mut(slot as usize) {
                *t = kind;
            }
        }
        Ok(st)
    }

    /// I2S bit clock pin (LRCLK = pin + 1). role 0 = master / shared pair,
    /// 1 = the slave pair used in split mode.
    pub fn set_i2s_bck_pin(&mut self, role: u8, pin: u8) -> Result<u8> {
        let st = self.pin_action(&vc::CLOCK::I2S_BCK_PIN, role as u16, &[pin], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            // 0xFF restores the default: store the pin it resolved to
            let pin = if pin == PIN_RESET_TO_DEFAULT { self.get_u8(&vc::CLOCK::I2S_BCK_PIN, role as u16)? } else { pin };
            if role == 0 { self.state.i2s_bck_pin = pin } else { self.state.i2s_bck_pin_slave = pin }
        }
        Ok(st)
    }

    /// 0 = master and slave share the clock pins, 1 = separate pins.
    pub fn set_i2s_clock_pin_mode(&mut self, mode: u8) -> Result<u8> {
        let st = self.pin_action(&vc::CLOCK::I2S_CLOCK_PIN_MODE, 0, &[mode], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.i2s_clock_pin_mode = mode;
        }
        Ok(st)
    }

    pub fn set_mck_enabled(&mut self, enabled: bool) -> Result<u8> {
        let st = self.pin_action(&vc::CLOCK::MCK_ENABLE, 0, &[enabled as u8], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.mck_enabled = enabled;
        }
        Ok(st)
    }

    pub fn set_mck_pin(&mut self, pin: u8) -> Result<u8> {
        let st = self.pin_action(&vc::CLOCK::MCK_PIN, 0, &[pin], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.mck_pin = if pin == PIN_RESET_TO_DEFAULT { self.get_u8(&vc::CLOCK::MCK_PIN, 0)? } else { pin };
        }
        Ok(st)
    }

    /// 0 = 128 x fs, 1 = 256 x fs.
    pub fn set_mck_multiplier(&mut self, mult: u8) -> Result<u8> {
        let st = self.pin_action(&vc::CLOCK::MCK_MULTIPLIER, 0, &[mult.min(1)], &[(VcStatus::VcValue, 1)])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.mck_multiplier = mult.min(1);
        }
        Ok(st)
    }

    /// ADAT optical output (RP2350; INVALID_OUTPUT on RP2040).
    pub fn set_adat_out_enabled(&mut self, enabled: bool) -> Result<u8> {
        let st = self.pin_action(&vc::OUTPUT::ADAT_TX_ENABLE, 0, &[enabled as u8], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.adat_out_enabled = enabled;
        }
        Ok(st)
    }

    pub fn set_adat_out_pin(&mut self, pin: u8) -> Result<u8> {
        let st = self.pin_action(&vc::OUTPUT::ADAT_TX_PIN, 0, &[pin], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.adat_out_pin = if pin == PIN_RESET_TO_DEFAULT { self.get_u8(&vc::OUTPUT::ADAT_TX_PIN, 0)? } else { pin };
        }
        Ok(st)
    }

    pub fn fetch_adat_out_status(&self) -> Result<AdatOutStatus> {
        read_adat_out_status(&self.dev()?)
    }

    // ── Inputs (the device's wiring, or the preset's own) ──

    /// S/PDIF input `index` (0-3) RX pin. PIN_RESET_TO_DEFAULT resets it.
    pub fn set_spdif_rx_pin(&mut self, index: u8, pin: u8) -> Result<u8> {
        let st = self.pin_action(&vc::INPUT::SPDIF_RX_PIN, index as u16, &[pin], &[])?;
        if st == PIN_CONFIG_SUCCESS && (index as usize) < 4 {
            self.state.spdif_rx_pins[index as usize] =
                if pin == PIN_RESET_TO_DEFAULT { self.get_u8(&vc::INPUT::SPDIF_RX_PIN, index as u16)? } else { pin };
        }
        Ok(st)
    }

    /// Enable S/PDIF input `index` (1-3; input 0 is always on). 1.1.7 has no
    /// per-input enable: the S/PDIF block holds inputs 1..INPUT.SPDIF_RX_COUNT
    /// while INPUT.SPDIF_RX_ENABLE is on, so enabling input N means a count
    /// of at least N + 1 and disabling it a count of N (the 1.1.7 legacy
    /// adapter `spdif_input_enable_legacy`). Returns a PIN_CONFIG_* status.
    pub fn set_spdif_input_enabled(&mut self, index: u8, enabled: bool) -> Result<u8> {
        if index == 0 || index > 3 {
            return Ok(PIN_CONFIG_INVALID_OUTPUT);
        }
        let current = self.get_u8(&vc::INPUT::SPDIF_RX_COUNT, 0).unwrap_or(self.state.spdif_rx_count).clamp(1, 4);
        let count = if enabled { current.max(index + 1) } else { current.min(index) };
        let mut st = PIN_CONFIG_SUCCESS;
        if count != current {
            st = self.pin_action(&vc::INPUT::SPDIF_RX_COUNT, 0, &[count], &[])?;
        }
        if st == PIN_CONFIG_SUCCESS {
            self.state.spdif_rx_count = count;
            if enabled && self.state.input_enable_mask & INPUT_ENABLE_SPDIF == 0 {
                st = self.pin_action(&vc::INPUT::SPDIF_RX_ENABLE, 0, &[1], &[])?;
                if st == PIN_CONFIG_SUCCESS {
                    self.state.input_enable_mask |= INPUT_ENABLE_SPDIF;
                }
            }
            self.state.derive_input_flags();
            self.refresh_input_sources();
        }
        Ok(st)
    }

    /// Switch an input block (`INPUT_ENABLE_SPDIF` / `_I2S` / `_ADAT` bit)
    /// in the state after the device accepted it.
    fn set_block_bit(&mut self, bit: u8, on: bool) {
        if on {
            self.state.input_enable_mask |= bit;
        } else {
            self.state.input_enable_mask &= !bit;
        }
        self.state.derive_input_flags();
        self.refresh_input_sources();
    }

    /// The S/PDIF input block switch (INPUT.SPDIF_RX_ENABLE). On, inputs
    /// 1..count hold their pins and are selectable; refused (OUTPUT_ACTIVE)
    /// while a S/PDIF input is the source. Returns a PIN_CONFIG_* status.
    pub fn set_spdif_rx_enable(&mut self, on: bool) -> Result<u8> {
        let st = self.pin_action(&vc::INPUT::SPDIF_RX_ENABLE, 0, &[on as u8], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.set_block_bit(INPUT_ENABLE_SPDIF, on);
        }
        Ok(st)
    }

    /// S/PDIF inputs in the block, 1..4 (INPUT.SPDIF_RX_COUNT). Settable while
    /// the block is off; a raise while on claims the new pins as one unit, a
    /// cut below the live source is refused (OUTPUT_ACTIVE).
    pub fn set_spdif_rx_count(&mut self, count: u8) -> Result<u8> {
        let st = self.pin_action(&vc::INPUT::SPDIF_RX_COUNT, 0, &[count], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.spdif_rx_count = count.clamp(1, 4);
            self.state.derive_input_flags();
            self.refresh_input_sources();
        }
        Ok(st)
    }

    /// The I2S input block switch (INPUT.I2S_RX_ENABLE). On reserves the
    /// clock pair and the counted data pins (PIN_IN_USE on a clash); off is
    /// refused (OUTPUT_ACTIVE) while I2S is the source.
    pub fn set_i2s_input_enable(&mut self, on: bool) -> Result<u8> {
        let st = self.pin_action(&vc::INPUT::I2S_RX_ENABLE, 0, &[on as u8], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.set_block_bit(INPUT_ENABLE_I2S, on);
        }
        Ok(st)
    }

    pub fn fetch_i2s_input_enable(&mut self) -> Result<bool> {
        let on = self.get_u8(&vc::INPUT::I2S_RX_ENABLE, 0)? != 0;
        self.set_block_bit(INPUT_ENABLE_I2S, on);
        Ok(on)
    }

    /// Whether the device would accept `source` now (firmware
    /// `input_source_selectable`, macOS `inputSourceSelectable`): its block is
    /// on and, for S/PDIF, within the count; ADAT also needs a pin. The device
    /// says so itself in INPUT.SOURCES.
    pub fn input_source_selectable(&self, source: u8) -> bool {
        let s = &self.state;
        if s.input_sources_supported {
            return source < 16 && s.input_sources_selectable & (1 << source) != 0;
        }
        match source {
            INPUT_SOURCE_USB => true,
            INPUT_SOURCE_I2S => s.input_enable_mask & INPUT_ENABLE_I2S != 0,
            INPUT_SOURCE_ADAT => {
                s.platform_id == 1 && s.input_enable_mask & INPUT_ENABLE_ADAT != 0 && s.adat_input_pin != 0xFF
            }
            // A radio build with the Bluetooth sink switched on (macOS
            // inputSourceSelectable).
            INPUT_SOURCE_BLUETOOTH => s.bluetooth_supported && s.bluetooth_enabled,
            INPUT_SOURCE_AIRPLAY | INPUT_SOURCE_VBAN => {
                let w = &s.wireless_sources[(source - INPUT_SOURCE_BLUETOOTH) as usize];
                w.is_input() && w.settings & WIRELESS_ENABLED != 0
            }
            _ => match spdif_index(source) {
                Some(i) => s.input_enable_mask & INPUT_ENABLE_SPDIF != 0 && i < s.spdif_rx_count.clamp(1, 4),
                None => false,
            },
        }
    }

    /// INPUT.SOURCE, waiting for the verdict. A PIN_CONFIG_* status
    /// (OUTPUT_ACTIVE when the source's block is off), 0xFF for none.
    pub fn set_input_source_and_wait(&mut self, source: u8) -> Result<u8> {
        let status = self.dev()?.set(&vc::INPUT::SOURCE, 0, &[source], true);
        if status == VcStatus::Ok {
            self.state.input_source = source;
        }
        Ok(LegacyStatusFamily::Pin.byte(status, &[]).unwrap_or(0xFF))
    }

    /// AC-3 / DTS decode (INPUT.DECODE_CONFIG): enable, DRC mode (0 off,
    /// 1 full, 2 half), dialnorm (0 ignore, 1 apply). Out-of-range values are
    /// clamped, as the firmware refuses them.
    pub fn set_decode_config(&mut self, enabled: bool, drc: u8, dialnorm: u8) -> Result<()> {
        let (drc, dialnorm) = (drc.min(2), dialnorm.min(1));
        self.state.decode_config = [enabled as u8, drc, dialnorm];
        self.send(&vc::INPUT::DECODE_CONFIG, 0, &[enabled as u8, drc, dialnorm, 0])
    }

    /// Read the decode settings (INPUT.DECODE_CONFIG). It answers on both
    /// platforms from 1.1.7 (only RP2350 decodes); a board that refuses it
    /// has no decoding section (macOS `fetchDecodeConfig`).
    pub fn fetch_decode_config(&mut self) -> Result<()> {
        let r = self.get_min(&vc::INPUT::DECODE_CONFIG, 0, 4);
        // The bulk image already proved the feature: a failed read is
        // transient (macOS `fetchDecodeConfig`)
        self.state.decode_supported = r.is_ok() || self.state.format_version == WIRE_FORMAT_VERSION;
        let d = r?;
        // Out-of-range fields read as the defaults (macOS `DecodeConfig.fromData`)
        let drc = if d[1] <= DECODE_DRC_HALF { d[1] } else { DECODE_DRC_FULL };
        let dn = if d[2] <= DECODE_DIALNORM_APPLY { d[2] } else { DECODE_DIALNORM_APPLY };
        self.state.decode_config = [(d[0] != 0) as u8, drc, dn];
        Ok(())
    }

    /// Read the S/PDIF receiver's bitstream view
    /// (INPUT.SPDIF_RX_BITSTREAM_STATUS); a build without it is not asked.
    pub fn fetch_bitstream_status(&mut self) -> Result<SpdifBitstreamStatus> {
        let r = read_bitstream_status(&self.dev()?);
        self.adopt_bitstream_status(r.as_ref().ok());
        r
    }

    /// What a read of it answered; None when the device has no such view.
    pub fn adopt_bitstream_status(&mut self, st: Option<&SpdifBitstreamStatus>) {
        self.state.bitstream_supported = st.is_some();
        self.state.bitstream = st.copied().unwrap_or_default();
    }

    /// Master-mode rate for I2S and ADAT: 0 = 44.1k, 1 = 48k, 2 = 96k.
    pub fn set_input_rate(&mut self, index: u8) -> Result<()> {
        let index = if index > 2 { 1 } else { index };
        let hz: u32 = match index { 0 => 44_100, 2 => 96_000, _ => 48_000 };
        self.state.i2s_input_rate = index;
        self.send(&vc::INPUT::I2S_RX_RATE, 0, &hz.to_le_bytes())
    }

    /// The rate the pipeline runs at now, Hz (SYS.SYSTEM_STATUS).
    pub fn fetch_input_rate(&self) -> Result<u32> {
        let d = self.get_min(&vc::SYS::SYSTEM_STATUS, 0, 8)?;
        Ok(read_u32_le(&d, 4))
    }

    /// I2S input data pin of `pair` (0-3).
    pub fn set_i2s_rx_pin(&mut self, pair: u8, pin: u8) -> Result<u8> {
        let st = self.pin_action(&vc::INPUT::I2S_RX_PIN, pair as u16, &[pin], &[])?;
        if st == PIN_CONFIG_SUCCESS && (pair as usize) < 4 {
            self.state.i2s_rx_pins[pair as usize] =
                if pin == PIN_RESET_TO_DEFAULT { self.get_u8(&vc::INPUT::I2S_RX_PIN, pair as u16)? } else { pin };
        }
        Ok(st)
    }

    /// I2S input channels: 2, 4, 6 or 8.
    pub fn set_i2s_input_channels(&mut self, channels: u8) -> Result<u8> {
        let st = self.pin_action(&vc::INPUT::I2S_RX_CHANNELS, 0, &[channels],
                                 &[(VcStatus::VcValue, 1), (VcStatus::VcUnsupported, 3)])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.i2s_input_channels = channels;
        }
        Ok(st)
    }

    /// 0 = master, 1 = slave (applied later in the main loop).
    pub fn set_i2s_clock_mode(&mut self, mode: u8) -> Result<()> {
        self.state.i2s_clock_mode = mode.min(1);
        self.send(&vc::CLOCK::I2S_CLOCK_MODE, 0, &[mode.min(1)])
    }

    pub fn fetch_i2s_slave_status(&self) -> Result<InputLockStatus> {
        read_i2s_slave_status(&self.dev()?)
    }

    /// ADAT input (RP2350): needs a data pin before it can be enabled.
    pub fn set_adat_input_enabled(&mut self, enabled: bool) -> Result<u8> {
        let st = self.pin_action(&vc::INPUT::ADAT_RX_ENABLE, 0, &[enabled as u8], &[(VcStatus::VcState, 2)])?;
        if st == PIN_CONFIG_SUCCESS {
            self.set_block_bit(INPUT_ENABLE_ADAT, enabled);
        }
        Ok(st)
    }

    /// ADAT input data pin; 0xFF clears it (only while disabled).
    pub fn set_adat_input_pin(&mut self, pin: u8) -> Result<u8> {
        let st = self.pin_action(&vc::INPUT::ADAT_RX_PIN, 0, &[pin], &[(VcStatus::VcState, 2)])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.adat_input_pin = pin;
        }
        Ok(st)
    }

    /// 0 = master, 1 = slave (applied later in the main loop).
    pub fn set_adat_input_clock_mode(&mut self, mode: u8) -> Result<u8> {
        let st = self.pin_action(&vc::INPUT::ADAT_RX_CLOCK_MODE, 0, &[mode], &[])?;
        if st == PIN_CONFIG_SUCCESS {
            self.state.adat_input_clock_mode = mode;
        }
        Ok(st)
    }

    pub fn fetch_adat_input_status(&self) -> Result<InputLockStatus> {
        read_adat_input_status(&self.dev()?)
    }

    /// Runs `body` holding the device lock (spec 7.7; macOS
    /// `withDeviceLock`): another console cannot interleave its writes with a
    /// flow of several. None, and `body` not run, when it was refused; the
    /// reason is `link::client::lock::refusal_message()`. A USB board nobody
    /// shares has no one to lock out.
    pub fn with_device_lock<T>(&mut self, reason: &str, timeout: Duration, body: impl FnOnce(&mut Self) -> T) -> Option<T> {
        let Some(t) = self.device_manager.transport() else { return Some(body(self)) };
        let _guard = crate::link::client::lock::acquire(&t, reason, timeout)?;
        Some(body(self))
    }

    // ═══════════════════════════════════════════════════════════════
    // Channel Names
    // ═══════════════════════════════════════════════════════════════

    pub fn set_channel_name(&mut self, ch: u8, name: &str) -> Result<()> {
        if ch as usize >= MAX_CHANNELS {
            return Err(DeviceError::InvalidArgument);
        }
        let buf = name_to_bytes(name);
        self.state.channel_names[ch as usize] = buf;
        self.send(&vc::ROUTE::CHANNEL_NAME, ch as u16, &buf)
    }

    pub fn fetch_channel_name(&mut self, ch: u8) -> Result<String> {
        if ch as usize >= MAX_CHANNELS {
            return Err(DeviceError::InvalidArgument);
        }
        let data = self.get_min(&vc::ROUTE::CHANNEL_NAME, ch as u16, 1)?;
        let mut buf = [0u8; CHANNEL_NAME_LEN];
        let len = data.len().min(CHANNEL_NAME_LEN - 1);
        buf[..len].copy_from_slice(&data[..len]);
        self.state.channel_names[ch as usize] = buf;
        Ok(name_from_bytes(&buf))
    }

    // ═══════════════════════════════════════════════════════════════
    // Flash / System
    // ═══════════════════════════════════════════════════════════════

    /// "Save params": save the live state to the active preset slot (the
    /// retired SAVE_PARAMS, as STORE.PRESET_ACTIVE + STORE.PRESET_SAVE).
    /// Returns a FLASH_* code.
    /// Under the device lock, refused as FLASH_ERR_WRITE (macOS). An unnamed
    /// slot gets a name ("Preset N").
    pub fn save_params(&mut self) -> Result<u8> {
        self.with_device_lock("Saving to flash", Duration::from_secs(5), |c| {
            let slot = c.get_preset_active()?;
            if (slot as usize) < MAX_PRESETS && c.state.preset_names[slot as usize][0] == 0 {
                c.set_preset_name(slot, &format!("Preset {}", slot + 1))?;
            }
            Ok(match c.save_preset_unlocked(slot)? {
                PRESET_OK => FLASH_OK,
                _ => FLASH_ERR_WRITE,
            })
        })
        .unwrap_or(Ok(FLASH_ERR_WRITE))
    }

    /// Revert to saved: reload the active preset through the deferred,
    /// S/PDIF-safe preset load. Returns a FLASH_* code.
    pub fn load_params(&mut self) -> Result<u8> {
        let slot = self.state.active_preset_slot;
        Ok(match self.load_preset(slot)? {
            PRESET_OK => FLASH_OK,
            PRESET_ERR_CRC => FLASH_ERR_CRC,
            _ => FLASH_ERR_WRITE,
        })
    }

    /// Restart the device into its USB bootloader (for firmware updates):
    /// SYS.ENTER_BOOTLOADER on a paged board, the old 0xF0 on a 1.1.6 one.
    /// The device drops off the bus, so the transfer may report an error.
    pub fn enter_bootloader(&mut self) -> Result<()> {
        let Some(t) = self.device_manager.transport() else {
            return Err(DeviceError::NotConnected);
        };
        // A board on a DSPi Link hub would be left in BOOTSEL on the hub's
        // side, where nothing here can flash it (macOS e5c9bbe:
        // `enterBootloaderForInstall` refuses a remote board)
        if t.caps().is_remote {
            return Err(DeviceError::Status(VcStatus::Unsupported));
        }
        match t.protocol() {
            ProtocolState::Legacy(_) => {
                let status = t.enter_legacy_bootloader();
                log::info!("Legacy bootloader request: {status:?}");
            }
            ProtocolState::Paged { .. } => {
                let dev = self.dev()?;
                // Held so no other session writes to a board about to vanish;
                // it dies with the hub's router when the board drops off the
                // bus, or lapses (macOS `enterBootloaderForInstall`).
                if !t.acquire_lock("Installing firmware", crate::link::client::notices::MAX_LOCK_TIMEOUT) {
                    return Err(DeviceError::Status(VcStatus::Locked));
                }
                // A reboot right after the status stage can read as an error.
                let status = dev.set(&vc::SYS::ENTER_BOOTLOADER, 0, &[], false);
                log::info!("Bootloader request: {status:?}");
            }
            _ => return Err(DeviceError::Status(VcStatus::Unsupported)),
        }
        Ok(())
    }

    /// Clear the device's sticky clip flags. The flags themselves arrive with
    /// MEAS.LEVELS, so only the clear is sent (as macOS `clearClips`).
    pub fn clear_clips(&mut self) -> Result<()> {
        self.send(&vc::MEAS::CLIP_CLEAR, 0, &[])
    }
}

/// macOS `roundMasterVolume` (Commands.swift).
/// FX.UPMIX_STATUS bytes (macOS `fetchUpmixStatus`): Q14 correlation and
/// balance, Q15 gains, the running profile (0xFF none), clip bits and the
/// seven Q15 peaks. A 12-byte v1 reply leaves the v2 fields empty.
pub(crate) fn parse_upmix_status(d: &[u8]) -> Result<UpmixStatus> {
    if d.len() < 12 {
        return Err(DeviceError::ShortRead { expected: 12, actual: d.len() });
    }
    let q14 = |o: usize| i16::from_le_bytes([d[o], d[o + 1]]) as f32 / 16384.0;
    let q15 = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]) as f32 / 32767.0;
    let mut st = UpmixStatus {
        active: d[0] != 0,
        parked_reason: d[1],
        correlation: q14(2),
        balance: q14(4),
        center_gain: q15(6),
        ls_gain: q15(8),
        rs_gain: q15(10),
        active_profile: -1,
        gen_clip: 0,
        gen_peak: [0.0; 7],
    };
    if d.len() >= 32 {
        st.active_profile = if d[16] == 0xFF { -1 } else { d[16].min(1) as i8 };
        st.gen_clip = d[17];
        for g in 0..7 {
            st.gen_peak[g] = q15(18 + 2 * g);
        }
    }
    Ok(st)
}

pub(crate) fn round_master_volume(db: f32) -> f32 {
    if db.is_nan() || db <= MASTER_VOL_MUTE_DB {
        return MASTER_VOL_MUTE_DB;
    }
    if db >= 0.0 {
        return 0.0;
    }
    let r = if db > -10.0 {
        (db * 10.0).round() / 10.0
    } else if db > -40.0 {
        (db * 2.0).round() / 2.0
    } else {
        db.round()
    };
    if r == 0.0 { 0.0 } else { r }
}

/// The PIN_CONFIG_* byte for a refused control-interface SET, 0xFF for no
/// verdict, None when the device accepted it (macOS `ctrlIfaceRefusal`).
fn ctrl_iface_refusal(status: VcStatus) -> Option<u8> {
    if status == VcStatus::Ok {
        return None;
    }
    Some(LegacyStatusFamily::Pin.byte(status, &[]).unwrap_or(0xFF))
}

/// Failure while reading the bulk image.
enum FetchError {
    Device(DeviceError),
    Bulk(BulkError),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Band gains keep 0.001 dB (macOS), whatever the type; an imported
    /// -3.24 used to become -3.2.
    #[test]
    fn band_gains_keep_their_decimals() {
        let mut c = DspiCore::new();
        for t in [FILTER_PEAKING, FILTER_LOWSHELF, FILTER_LINKWITZ_TRANSFORM] {
            let _ = c.set_filter(0, 0, FilterParams { filter_type: t, freq: 100.0, q: 1.0, gain: -3.2436, qp: 0.7, bypass: false });
            assert!((c.state.filters[0][0].gain - -3.244).abs() < 1e-5, "type {t}: {}", c.state.filters[0][0].gain);
        }
    }

    /// Bypass Master EQ covers inputs 1 and 2 only.
    #[test]
    fn master_bypass_flattens_the_first_input_pair() {
        let mut c = DspiCore::new();
        assert!((0..MAX_CHANNELS as u8).all(|ch| !c.channel_eq_bypassed(ch)));
        c.state.bypass = true;
        let flat: Vec<u8> = (0..MAX_CHANNELS as u8).filter(|&ch| c.channel_eq_bypassed(ch)).collect();
        assert_eq!(flat, [0, 1]);
    }

    // Not connected: the state still changes, the send fails.
    #[test]
    fn tube_type_and_character_follow_the_firmware_rules() {
        let mut c = DspiCore::new();
        let _ = c.set_tube_param(TUBE_PARAM_TYPE, 16.0);
        assert_eq!(&c.state.tube[4..8], &TUBE_ROWS[15]);
        let _ = c.set_tube_param(TUBE_PARAM_BIAS, 12.0); // same value: type stays
        assert_eq!(c.state.tube[TUBE_PARAM_TYPE as usize], 16.0);
        let _ = c.set_tube_param(TUBE_PARAM_SAG, 40.0);
        assert_eq!(c.state.tube[TUBE_PARAM_TYPE as usize], 0.0);
        let _ = c.set_tube_param(TUBE_PARAM_TYPE, 0.0); // Custom keeps the values
        assert_eq!(c.state.tube[TUBE_PARAM_SAG as usize], 40.0);
    }

    #[test]
    fn tool_params_are_clamped_and_rounded() {
        let mut c = DspiCore::new();
        let _ = c.set_upmix_param(UPMIX_PARAM_PRESENCE, 3.3);
        assert_eq!(c.state.upmix[UPMIX_PARAM_PRESENCE as usize], 3.5);
        let _ = c.set_upmix_param(UPMIX_PARAM_CENTER_MODE, 7.0);
        assert_eq!(c.state.upmix[UPMIX_PARAM_CENTER_MODE as usize], 2.0);
        let _ = c.set_subharm_param(SUBHARM_PARAM_HOLD, 10.0);
        assert_eq!(c.state.subharm[SUBHARM_PARAM_HOLD as usize], 50.0);
        let _ = c.set_tube_param(TUBE_PARAM_RECTIFIER, 2.6);
        assert_eq!(c.state.tube[TUBE_PARAM_RECTIFIER as usize], 3.0);
    }

    /// The board reports a mute that is off as all zeros; the pin and timings
    /// chosen for it stay, or switching it on again would claim GPIO 0.
    #[test]
    fn a_dac_mute_switched_off_keeps_its_pin() {
        let (mut c, _t) = mock_core(|_| Ok(vec![0; 16]));
        c.set_dac_mute(false, true, 9, 20, 10).unwrap();
        c.fetch_dac_mute().unwrap();
        let s = &c.state;
        assert_eq!((s.dac_mute_enabled, s.dac_mute_active_low, s.dac_mute_pin, s.dac_mute_hold_ms, s.dac_mute_release_ms), (false, true, 9, 20, 10));
        let mut image = crate::protocol::encode_bulk(&c.state);
        image[0] = WIRE_FORMAT_VERSION;
        image[OFF_DAC_HW_MUTE..OFF_DAC_HW_MUTE + 8].fill(0);
        crate::protocol::decode_bulk(&image, &mut c.state).unwrap();
        assert_eq!((c.state.dac_mute_enabled, c.state.dac_mute_pin), (false, 9));
        // One that is on is taken as reported
        let (mut c, _t) = mock_core(|_| Ok([&[1u8, 0, 6, 0, 50, 0, 5, 0][..], &[0; 8]].concat()));
        c.fetch_dac_mute().unwrap();
        assert_eq!((c.state.dac_mute_enabled, c.state.dac_mute_active_low, c.state.dac_mute_pin, c.state.dac_mute_hold_ms), (true, false, 6, 50));
    }

    fn mock_core(answer: impl FnMut(&crate::transport::CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> + Send + 'static)
        -> (DspiCore, std::sync::Arc<crate::transport::mock::MockTransport>) {
        let t = crate::transport::mock::MockTransport::new(answer);
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        (c, t)
    }

    /// A board on another bulk format (beta 3 spoke V38, 5920 bytes; a later
    /// one may be shorter than ours) is told apart by the version byte, whatever
    /// its length, and nothing is asked of it after that.
    #[test]
    fn another_format_is_a_version_verdict_whatever_its_length() {
        for (version, len, verdict) in [
            (38u8, 5920usize, COMPAT_FIRMWARE_TOO_OLD),
            (38, 2048, COMPAT_FIRMWARE_TOO_OLD),
            (WIRE_FORMAT_VERSION + 1, 6000, COMPAT_FIRMWARE_TOO_NEW),
            (WIRE_FORMAT_VERSION + 1, 100, COMPAT_FIRMWARE_TOO_NEW),
            (WIRE_FORMAT_VERSION, 100, COMPAT_FIRMWARE_TOO_OLD),
        ] {
            let t = crate::transport::mock::MockTransport::new(|r| {
                assert_eq!(r.id(), vc::SYS::PLATFORM.id, "asked of a board that only takes the update");
                Ok(vec![1, 1, 0x17, 9, 3, 0, 0, 0][..(r.w_length as usize).min(8)].to_vec())
            });
            let mut image = vec![0u8; len];
            image[0] = version;
            *t.bulk.lock().unwrap() = image;
            let mut c = DspiCore::new();
            c.device_manager.attach_for_test(t.clone());
            c.fetch_all().unwrap();
            assert_eq!(c.state.compat, verdict, "V{version}, {len} bytes");
            if version != WIRE_FORMAT_VERSION {
                assert_eq!(c.state.format_version, version);
            }
        }
    }

    /// A board without a radio is asked RADIO.PRESENCE and nothing else on
    /// the RADIO page; with one, the Bluetooth row of WL_SOURCES decides
    /// whether it is an input, unless the device lists its sources itself.
    /// Firmware with a Bluetooth input but without RADIO.WL_SOURCES asks for
    /// an update on the Inputs page (macOS `BluetoothInputSection.isSupported`).
    #[test]
    fn a_bluetooth_input_from_before_its_settings_asks_for_an_update() {
        for (fitted, bt_status, want) in [(true, true, true), (true, false, false), (false, true, false)] {
            let (mut c, t) = mock_core(move |_| Ok(vec![if fitted { 0 } else { 1 }, 1, 0, 0, 0, 0, 0, 0]));
            let bit = |ids: &[u16]| {
                let mut b = vec![0u8; 64];
                ids.iter().for_each(|id| b[(id & 0xFF) as usize / 8] |= 1 << (id % 8));
                b
            };
            let mut ids = vec![vc::RADIO::PRESENCE.id];
            if bt_status {
                ids.push(vc::RADIO::BT_AUDIO_STATUS.id);
            }
            let mut set = crate::transport::CommandSet::default();
            set.record(vc::RADIO::PRESENCE.page(), &bit(&ids));
            *t.commands.lock().unwrap() = Some(set);
            c.fetch_wireless_sources();
            assert_eq!(c.state.bluetooth_needs_update, want);
            assert!(!c.state.bluetooth_supported);
        }
    }

    #[test]
    fn bluetooth_follows_the_radio() {
        use crate::transport::Dir;
        for (fitted, bt) in [(false, 0x07u8), (true, 0x00), (true, 0x07)] {
            let (mut c, t) = mock_core(move |r| {
                if r.dir == Dir::Set {
                    return Ok(vec![]);
                }
                if r.id() == vc::RADIO::PRESENCE.id {
                    return Ok(vec![if fitted { 0 } else { 1 }, 1, 0, 0, 0, 0, 0, 0]);
                }
                if r.id() == vc::RADIO::WL_SOURCES.id {
                    let mut d = vec![3, 4, 0, 0];
                    d.extend([bt, bt, WIRELESS_CAP_BUILT | WIRELESS_CAP_INPUT, 0]);
                    d.extend([0; 8]);
                    return Ok(d);
                }
                Ok(vec![0; r.w_length as usize])
            });
            c.fetch_wireless_sources();
            let radio: Vec<u16> = t.requests().iter().map(|r| r.id()).filter(|id| id >> 8 == vc::RADIO::PRESENCE.id >> 8).collect();
            assert_eq!(c.state.radio_present, fitted);
            if fitted {
                assert_eq!(radio, vec![vc::RADIO::PRESENCE.id, vc::RADIO::WL_SOURCES.id]);
                assert!(c.state.bluetooth_supported);
                assert_eq!(c.state.bluetooth_enabled, bt & 1 != 0);
                assert_eq!(c.input_source_selectable(INPUT_SOURCE_BLUETOOTH), bt & 1 != 0);
            } else {
                assert_eq!(radio, vec![vc::RADIO::PRESENCE.id]);
                assert!(!c.state.bluetooth_supported && !c.state.bluetooth_enabled);
                assert!(!c.input_source_selectable(INPUT_SOURCE_BLUETOOTH));
            }
        }
    }

    #[test]
    fn names_are_read_and_written() {
        use crate::transport::Dir;
        let (mut c, t) = mock_core(|r| {
            if r.dir == Dir::Set {
                return Ok(vec![]);
            }
            let mut d = vec![0u8; 32];
            if r.id() == vc::SYS::DEVICE_NAME.id {
                d[..6].copy_from_slice(b"Studio");
            } else if r.id() == vc::INPUT::SOURCE_NAME.id && r.w_value == 1 {
                d[..2].copy_from_slice(b"TV");
            } else if r.id() == vc::INPUT::SOURCE_NAME.id && r.w_value == 3 {
                return Err(VcStatus::VcAddress);
            }
            Ok(d)
        });
        c.fetch_source_names().unwrap();
        c.fetch_device_name().unwrap();
        assert!(c.state.source_names_supported && c.state.device_name_supported);
        assert_eq!(&c.state.source_names[1][..3], b"TV\0");
        assert_eq!(c.state.source_names[3], [0; NAME_LEN]);
        assert_eq!(&c.state.device_name[..7], b"Studio\0");
        // No command bitmap: Bluetooth's slot is read too (7 reads + 0..6)
        let reads = t.requests().iter().filter(|r| r.id() == vc::INPUT::SOURCE_NAME.id).count();
        assert_eq!(reads, 8);

        c.set_source_name(2, "  Desk\u{e9} mixer  ").unwrap();
        c.set_device_name(&"N".repeat(40)).unwrap();
        let sets: Vec<_> = t.requests().into_iter().filter(|r| r.dir == Dir::Set).collect();
        assert_eq!((sets[0].id(), sets[0].w_value, sets[0].payload.len()), (vc::INPUT::SOURCE_NAME.id, 2, 32));
        assert_eq!(&sets[0].payload[..13], b"  Desk mixer ");
        assert_eq!((sets[1].payload[30], sets[1].payload[31]), (b'N', 0));
        assert_eq!(&c.state.source_names[2][..6], b"  Desk");
    }

    #[test]
    fn upmix_profile_params_routes_and_whole_profiles() {
        use crate::transport::Dir;
        let (mut c, t) = mock_core(|_| Ok(vec![]));
        decode_bulk(&crate::protocol::tests::v42_image(), &mut c.state).unwrap();
        c.state.num_output_channels = 8;
        // Profile 1's source, counts and back offset: rounded, clamped, addressed by profile
        c.set_upmix_profile_param(1, UPMIX_PARAM_SOURCE_A, 4.4).unwrap();
        c.set_upmix_profile_param(1, UPMIX_PARAM_ACTIVE_COUNTS, 99.0).unwrap();
        c.set_upmix_profile_param(1, UPMIX_PARAM_BACK_OFFSET, 25.0).unwrap();
        c.set_upmix_profile_param(1, UPMIX_PARAM_STRENGTH, 60.0).unwrap();
        assert!(c.set_upmix_profile_param(2, UPMIX_PARAM_STRENGTH, 1.0).is_err());
        assert!(c.set_upmix_profile_param(0, 18, 1.0).is_err());
        let p1 = c.upmix_profile_info(1).unwrap();
        assert_eq!(p1.params[14], 4.0);
        assert_eq!(p1.params[16], 15.0);
        assert_eq!(p1.params[17], 10.0);
        assert_eq!(p1.params[UPMIX_PARAM_STRENGTH as usize], 60.0);
        // Profile 0 untouched by profile 1's edits
        let before = c.upmix_profile_info(0).unwrap();
        assert_eq!(before.params[UPMIX_PARAM_STRENGTH as usize], c.state.upmix[UPMIX_PARAM_STRENGTH as usize]);
        let sets: Vec<_> = t.requests().into_iter().filter(|r| r.dir == Dir::Set).collect();
        assert_eq!((sets[0].id(), sets[0].w_value), (vc::FX::UPMIX_SOURCE_A.id, 1));
        assert_eq!(sets[0].payload, 4.0f32.to_le_bytes());
        assert_eq!(sets[2].id(), vc::FX::UPMIX_BACK_OFFSET.id);

        // A route: mask cut to the outputs, trim to half-dB and -40..+6
        c.set_upmix_route(1, 5, 0xFFFF, -50.2, true).unwrap();
        let p1 = c.upmix_profile_info(1).unwrap();
        assert_eq!((p1.route_mask[5], p1.route_trim_db[5], p1.route_invert[5]), (0x00FF, -40.0, true));
        let r = t.requests().into_iter().filter(|r| r.dir == Dir::Set).last().unwrap();
        assert_eq!((r.id(), r.w_value), (vc::FX::UPMIX_ROUTE.id, 0x0105));
        assert_eq!(r.payload, vec![0xFF, 0x00, (-80i8) as u8, 1]);

        // A whole profile: EXT first, then CONFIG, and it reads back the same
        let mut info = c.upmix_profile_info(0).unwrap();
        info.params[..UPMIX_PARAM_COUNT].copy_from_slice(&UPMIX_DEFAULTS);
        info.params[UPMIX_PARAM_ENABLED as usize] = 1.0;
        info.params[UPMIX_PARAM_CENTER_MODE as usize] = 0.0;
        info.route_mask[2] = 0x0004;
        info.route_trim_db[2] = -3.0;
        c.apply_upmix_profile(0, &crate::upmix::UpmixProfile::from_info(&info)).unwrap();
        assert_eq!(c.upmix_profile_info(0).unwrap(), info);
        let sets: Vec<_> = t.requests().into_iter().filter(|r| r.dir == Dir::Set).collect();
        let n = sets.len();
        assert_eq!((sets[n - 2].id(), sets[n - 2].payload.len()), (vc::FX::UPMIX_CONFIG_EXT.id, 36));
        assert_eq!((sets[n - 1].id(), sets[n - 1].payload.len()), (vc::FX::UPMIX_CONFIG.id, 44));
        assert_eq!(&sets[n - 2].payload[8 + 8..8 + 12], &[0x04, 0x00, (-6i8) as u8, 0]);
        // Profile 0's v1 part sits in `upmix`, so the bulk image carries it
        assert_eq!(c.state.upmix[UPMIX_PARAM_ENABLED as usize], 1.0);
    }

    #[test]
    fn upmix_config_is_read_back_from_both_profiles() {
        let (mut c, t) = mock_core(|r| {
            let p = r.w_value as u8;
            if r.id() == vc::FX::UPMIX_CONFIG.id {
                let mut d = vec![0u8; 44];
                d[0] = 1;
                d[1] = p;
                d[4..8].copy_from_slice(&(50.0f32 + p as f32).to_le_bytes());
                Ok(d)
            } else {
                let mut d = vec![0u8; 36];
                d[0] = 2 + p;
                d[1] = 3;
                d[2] = 0x02;
                d[4..8].copy_from_slice(&4.0f32.to_le_bytes());
                d[8 + 4 * 6] = 0x80; // Back B on output 8
                Ok(d)
            }
        });
        c.state.num_output_channels = 8;
        c.fetch_upmix_config().unwrap();
        assert_eq!(t.requests().len(), 4);
        for p in 0..2u8 {
            let i = c.upmix_profile_info(p).unwrap();
            assert_eq!((i.params[0], i.params[1], i.params[3]), (1.0, p as f32, 50.0 + p as f32));
            assert_eq!((i.params[14], i.params[15], i.params[16], i.params[17]), (2.0 + p as f32, 3.0, 2.0, 4.0));
            assert_eq!(i.route_mask[6], 0x80);
        }
    }

    #[test]
    fn upmix_status_v2_fields() {
        let mut d = vec![0u8; 32];
        d[0] = 1;
        d[2..4].copy_from_slice(&8192i16.to_le_bytes());
        d[16] = 1;
        d[17] = 0x05;
        d[18 + 4..18 + 6].copy_from_slice(&32767u16.to_le_bytes());
        let st = parse_upmix_status(&d).unwrap();
        assert!(st.active);
        assert_eq!((st.correlation, st.active_profile, st.gen_clip), (0.5, 1, 0x05));
        assert_eq!(st.gen_peak[2], 1.0);
        d[16] = 0xFF;
        assert_eq!(parse_upmix_status(&d).unwrap().active_profile, -1);
        // A v1 reply: no running profile
        assert_eq!(parse_upmix_status(&d[..12]).unwrap().active_profile, -1);
        assert!(parse_upmix_status(&d[..8]).is_err());
    }

    #[test]
    fn spatial_params_clamped_masked_and_sent() {
        use crate::transport::Dir;
        let (mut c, t) = mock_core(|r| {
            if r.dir == Dir::Set {
                return Ok(vec![]);
            }
            let mut d = vec![0u8; 32];
            d[0] = 1;
            d[1] = 1;
            d[2] = 0x03;
            for k in 0..7 {
                d[4 + 4 * k..8 + 4 * k].copy_from_slice(&(k as f32 + 1.0).to_le_bytes());
            }
            Ok(d)
        });
        c.state.num_output_channels = 4; // RP2040: two pairs
        c.set_spatial_param(SPATIAL_PARAM_PAIRS, 15.0).unwrap();
        assert_eq!(c.state.spatial_pair_mask, 0x03);
        c.set_spatial_param(SPATIAL_PARAM_MODE, 5.0).unwrap();
        assert_eq!(c.state.spatial_mode, 1);
        c.set_spatial_param(SPATIAL_PARAM_ATTEN, 1.0).unwrap();
        assert_eq!(c.spatial_param(SPATIAL_PARAM_ATTEN), 2.5);
        c.set_spatial_param(SPATIAL_PARAM_TRIM, 3.0).unwrap();
        assert_eq!(c.state.spatial[6], 0.0);
        assert!(c.set_spatial_param(10, 0.0).is_err());
        let sets: Vec<_> = t.requests().into_iter().filter(|r| r.dir == Dir::Set).collect();
        assert_eq!((sets[0].id(), sets[0].payload.clone()), (vc::FX::SPATIAL_PAIRS.id, vec![0x03]));
        assert_eq!((sets[2].id(), sets[2].payload.clone()), (vc::FX::SPATIAL_ATTEN.id, 2.5f32.to_le_bytes().to_vec()));

        c.apply_spatial_config(true, 0, 0xFF, &[300.0, 50.0, 10.0, 12.0, 4.0, 50.0, -1.0]).unwrap();
        let r = t.requests().into_iter().filter(|r| r.dir == Dir::Set).last().unwrap();
        assert_eq!((r.id(), r.payload.len(), r.payload[2]), (vc::FX::SPATIAL_CONFIG.id, 32, 0x03));
        assert_eq!(c.state.spatial[..3], [200.0, 50.0, 100.0]);

        c.fetch_spatial_config().unwrap();
        assert!(c.state.spatial_enabled);
        assert_eq!(c.state.spatial, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
    }

    #[test]
    fn decode_config_and_bitstream_status() {
        use crate::transport::Dir;
        let (mut c, _t) = mock_core(|r| {
            if r.dir == Dir::Set {
                return Ok(vec![]);
            }
            if r.id() == vc::INPUT::DECODE_CONFIG.id {
                return Ok(vec![0, 7, 0, 0]);
            }
            let mut d = vec![0u8; 16];
            d[0] = SPDIF_FORMAT_AC3;
            d[1] = 1;
            d[3] = SPDIF_BS_FLAG_DECODE_ACTIVE;
            d[6..8].copy_from_slice(&1536u16.to_le_bytes());
            d[8..12].copy_from_slice(&70000u32.to_le_bytes());
            d[12] = 41;
            d[14] = 0x17;
            Ok(d)
        });
        assert_eq!(c.state.decode_config(), (true, 1, 1), "absent section: on, full, apply");
        c.fetch_decode_config().unwrap();
        assert!(c.state.decode_supported);
        assert_eq!(c.state.decode_config(), (false, DECODE_DRC_FULL, DECODE_DIALNORM_IGNORE));
        c.set_decode_config(true, 9, 9).unwrap();
        assert_eq!(c.state.decode_config(), (true, DECODE_DRC_HALF, DECODE_DIALNORM_APPLY));

        let st = c.fetch_bitstream_status().unwrap();
        assert!(c.state.bitstream_supported && st.is_decoding());
        assert_eq!((st.burst_period, st.burst_count, st.decode_cpu_pct, st.acmod_flags), (1536, 70000, 41, 0x17));
        c.state.input_source = INPUT_SOURCE_SPDIF;
        assert!(c.state.spdif_decode_active());
        c.state.input_source = INPUT_SOURCE_USB;
        assert!(!c.state.spdif_decode_active());
        // A return to PCM clears the codec fields
        let mut s = st;
        s.apply(SPDIF_FORMAT_PCM, 0xFF, false, 0);
        assert_eq!((s.decode_cpu_pct, s.acmod_flags, s.burst_count), (0, 0, 70000));
    }

    #[test]
    fn decode_config_refused_means_unsupported() {
        let (mut c, _t) = mock_core(|_| Err(VcStatus::VcUnknown));
        c.state.format_version = 0;
        assert!(c.fetch_decode_config().is_err());
        assert!(!c.state.decode_supported);
        // The bulk image proved it: a failed read changes nothing
        c.state.format_version = WIRE_FORMAT_VERSION;
        assert!(c.fetch_decode_config().is_err());
        assert!(c.state.decode_supported);
        assert!(c.fetch_bitstream_status().is_err());
        assert!(!c.state.bitstream_supported);
    }

    #[test]
    fn short_name_reply_means_unsupported() {
        let (mut c, _t) = mock_core(|_| Ok(vec![0, 0, 0x80, 0x3F]));
        let _ = c.fetch_source_names();
        let _ = c.fetch_device_name();
        assert!(!c.state.source_names_supported && !c.state.device_name_supported);
        assert!(c.set_device_name("x").is_err());
    }

    #[test]
    fn latency_is_read_and_a_pwm_refusal_reported() {
        use crate::transport::Dir;
        let (mut c, t) = mock_core(|r| {
            if r.dir == Dir::Set {
                return if r.payload == [2] { Err(VcStatus::VcState) } else { Ok(vec![]) };
            }
            if r.id() == vc::OUTPUT::LATENCY_STATUS.id {
                return Ok(vec![5, 5, 0xA0, 0x0F, 192, 0, 16, 0, 0, 2, 0, 0]);
            }
            Ok(vec![2, 0x03, 0xE8, 0x03, 0x4D, 0x01, 0xA0, 0x0F, 5, 0x80, 0xA0, 0x0F, 0xE8, 0x03, 0xA0, 0x0F])
        });
        c.fetch_output_latency().unwrap();
        assert!(c.state.latency_supported);
        assert_eq!((c.state.latency.requested_id, c.state.latency.target_frames, c.state.latency_option_count), (5, 192, 2));
        assert_eq!(c.state.latency_options[0].flags & LATENCY_FLAG_NOT_PWM, LATENCY_FLAG_NOT_PWM);
        let table = t.requests().into_iter().find(|r| r.id() == vc::OUTPUT::LATENCY_OPTIONS.id).unwrap();
        assert_eq!(table.w_length, 16);
        assert!(c.set_output_latency(2).is_err());
        assert!(c.set_output_latency(6).is_ok());
    }
}

/// The meters (MEAS.LEVELS) of a board with `num_ch` channels: a read of
/// the device only, so it runs without the core's lock.
pub fn read_status(dev: &Device, num_ch: usize) -> Result<SystemStatus> {
    let len = (num_ch * 2 + 7) as u16;
    let data = dev.poll(&vc::MEAS::LEVELS, 0, len)?;
    parse_status(&data, num_ch).ok_or(DeviceError::ShortRead { expected: len as usize, actual: data.len() })
}

/// Each output limiter's gain reduction (dB), as [`read_status`].
pub fn read_limiter_meter(dev: &Device, outputs: usize) -> Result<[f32; MAX_OUTPUTS]> {
    let n = outputs.min(MAX_OUTPUTS);
    let data = dev.poll(&vc::DYN::LIMITER_METERS, 0, (n * 2) as u16)?;
    let mut gr = [0.0f32; MAX_OUTPUTS];
    for (k, v) in gr.iter_mut().enumerate().take(n.min(data.len() / 2)) {
        *v = u16::from_le_bytes([data[2 * k], data[2 * k + 1]]) as f32 / 100.0;
    }
    Ok(gr)
}

// ═══════════════════════════════════════════════════════════════════
// Meter reads on a board handle, for callers that read without the core's
// lock (the FFI's meter and status polls, from a worker over a hub or Wi-Fi)
// ═══════════════════════════════════════════════════════════════════

/// The upmixer's live telemetry (FX.UPMIX_STATUS).
pub(crate) fn read_upmix_status(dev: &Device) -> Result<UpmixStatus> {
    let d = dev.poll(&vc::FX::UPMIX_STATUS, 0, 32)?;
    parse_upmix_status(&d)
}

/// The S/PDIF bitstream view.
pub(crate) fn read_bitstream_status(dev: &Device) -> Result<SpdifBitstreamStatus> {
    if dev.implements(&vc::INPUT::SPDIF_RX_BITSTREAM_STATUS) == Some(false) {
        return Err(DeviceError::Status(VcStatus::VcUnknown));
    }
    let d = dev.poll(&vc::INPUT::SPDIF_RX_BITSTREAM_STATUS, 0, SPDIF_BITSTREAM_STATUS_SIZE as u16)?;
    SpdifBitstreamStatus::parse(&d).ok_or(DeviceError::ShortRead { expected: SPDIF_BITSTREAM_STATUS_SIZE, actual: d.len() })
}

/// The lock of the I2S input while it follows an external clock.
pub(crate) fn read_i2s_slave_status(dev: &Device) -> Result<InputLockStatus> {
    let d = dev.get_min(&vc::CLOCK::I2S_SLAVE_STATUS, 0, 12)?;
    Ok(InputLockStatus {
        state: d[0],
        clock_mode: d[1],
        detected_rate: read_u32_le(&d, 4),
        measured_hz: read_u32_le(&d, 8),
        rate_ok: true,
        lock_count: d[2],
        loss_count: d[3],
    })
}

/// The ADAT input's lock.
pub(crate) fn read_adat_input_status(dev: &Device) -> Result<InputLockStatus> {
    let d = dev.get_min(&vc::INPUT::ADAT_RX_STATUS, 0, 20)?;
    Ok(InputLockStatus {
        state: d[0],
        clock_mode: d[1],
        detected_rate: read_u32_le(&d, 12),
        measured_hz: read_u32_le(&d, 16),
        rate_ok: d[4] != 0,
        lock_count: d[5],
        loss_count: d[6],
    })
}

/// The ADAT output's state.
pub(crate) fn read_adat_out_status(dev: &Device) -> Result<AdatOutStatus> {
    let d = dev.get_min(&vc::OUTPUT::ADAT_TX_STATUS, 0, 8)?;
    Ok(AdatOutStatus {
        enabled: d[0] != 0,
        active: d[1] != 0,
        pin: d[2],
        rate_ok: d[3] != 0,
        resync_count: read_u16_le(&d, 4),
        slip_count: read_u16_le(&d, 6),
    })
}

/// The subharmonic synth's headroom in dB.
pub(crate) fn read_subharm_headroom(dev: &Device) -> Result<f32> {
    dev.get_f32(&vc::FX::SUBHARM_HEADROOM, 0)
}

/// Decaying peak of the synthesized sub on each of `outputs`, 0..1.
pub(crate) fn read_subharm_meter(dev: &Device, outputs: usize) -> Result<[f32; MAX_OUTPUTS]> {
    let n = outputs.min(MAX_OUTPUTS);
    let d = dev.poll(&vc::FX::SUBHARM_METER, 0, (n * 2) as u16)?;
    let mut out = [0.0f32; MAX_OUTPUTS];
    for (o, v) in out.iter_mut().enumerate().take(n.min(d.len() / 2)) {
        *v = read_u16_le(&d, o * 2) as f32 / 32767.0;
    }
    Ok(out)
}

/// The output latency status (cheap; polled for `pending` after a set).
pub(crate) fn read_latency_status(dev: &Device) -> Result<LatencyStatus> {
    let d = dev.get_len(&vc::OUTPUT::LATENCY_STATUS, 0, 12)?;
    LatencyStatus::parse(&d).ok_or(DeviceError::ShortRead { expected: 12, actual: d.len() })
}
