//! Device statistics for the System Statistics window: the general status
//! counters, buffer fill levels with their watermarks, and the S/PDIF
//! receiver. All polled; none is in the bulk image, and only the buffer
//! watermarks can be reset.
//!
//! The 1.1.6 status sub-queries (`STAT_*`, kept as the app's counter ids)
//! are split over the SYS telemetry commands in 1.1.7; `fetch_stat` maps
//! each one. The PDM counters are retired and read as 0.

use crate::protocol::*;
use crate::registry::vc;
use crate::transport::{DeviceError, Result};
use crate::DspiCore;

/// Status counter ids (the 1.1.6 sub-query numbers; cumulative since boot).
pub const STAT_PDM_RING_OVERRUNS: u16 = 3;
pub const STAT_PDM_RING_UNDERRUNS: u16 = 4;
pub const STAT_PDM_DMA_OVERRUNS: u16 = 5;
pub const STAT_PDM_DMA_UNDERRUNS: u16 = 6;
pub const STAT_SPDIF_OVERRUNS: u16 = 7;
pub const STAT_SPDIF_UNDERRUNS: u16 = 8;
pub const STAT_CLOCK_HZ: u16 = 13;
pub const STAT_CORE_MV: u16 = 14;
pub const STAT_SAMPLE_RATE: u16 = 15;
/// Centi-degrees C, signed (an i16 widened to u32).
pub const STAT_TEMPERATURE: u16 = 16;
/// S/PDIF DMA starvations: total, then instances 0-3 (18-21).
pub const STAT_STARVATION_TOTAL: u16 = 17;
pub const STAT_STARVATION_FIRST: u16 = 18;
pub const STAT_USB_RING_OVERRUNS: u16 = 22;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SpdifBufferStats {
    pub free: u8,
    pub prepared: u8,
    pub playing: u8,
    /// Consumer pipeline fill now, and its lowest and highest since the
    /// watermarks were reset, in %.
    pub fill_pct: u8,
    pub min_pct: u8,
    pub max_pct: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PdmBufferStats {
    pub dma_fill_pct: u8,
    pub dma_min_pct: u8,
    pub dma_max_pct: u8,
    pub ring_fill_pct: u8,
    pub ring_min_pct: u8,
    pub ring_max_pct: u8,
}

/// SYS.BUFFER_STATS (44 bytes). The PDM block is retired in 1.1.7: those
/// bytes are reserved, `pdm_active` is always false and `pdm` zero.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BufferStats {
    pub num_spdif: u8,
    pub pdm_active: bool,
    pub streaming: bool,
    pub sequence: u16,
    pub spdif: [SpdifBufferStats; 4],
    pub pdm: PdmBufferStats,
}

impl BufferStats {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 44 {
            return None;
        }
        let mut s = Self {
            num_spdif: b[0].min(4),
            pdm_active: false,
            streaming: b[1] & 2 != 0,
            sequence: read_u16_le(b, 2),
            ..Default::default()
        };
        for (i, o) in s.spdif.iter_mut().enumerate() {
            let r = &b[4 + 8 * i..];
            *o = SpdifBufferStats { free: r[0], prepared: r[1], playing: r[2], fill_pct: r[3], min_pct: r[4], max_pct: r[5] };
        }
        Some(s)
    }
}

/// INPUT.SPDIF_RX_STATUS (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SpdifRxStatus {
    /// 0 inactive, 1 acquiring, 2 locked, 3 relocking.
    pub state: u8,
    /// InputSource: 0 USB, 1 S/PDIF, 2 I2S, 3 ADAT, 4-6 S/PDIF 2-4.
    pub input_source: u8,
    pub lock_count: u8,
    pub loss_count: u8,
    /// Hz when locked (else the receiver's raw estimate or 0).
    pub sample_rate: u32,
    pub parity_errors: u32,
    pub fifo_fill_pct: u16,
    /// Receiver library debug: 0 no signal, 1 waiting stable, 2 stable;
    /// and its stable / lost callback counts (4 bits each).
    pub lib_state: u8,
    pub stable_callbacks: u8,
    pub lost_callbacks: u8,
}

impl SpdifRxStatus {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 16 {
            return None;
        }
        Some(Self {
            state: b[0],
            input_source: b[1],
            lock_count: b[2],
            loss_count: b[3],
            sample_rate: read_u32_le(b, 4),
            parity_errors: read_u32_le(b, 8),
            fifo_fill_pct: read_u16_le(b, 12),
            lib_state: b[14],
            stable_callbacks: b[15] >> 4,
            lost_callbacks: b[15] & 0x0F,
        })
    }
}

/// The Statistics window's counters, each struct read once per poll so the
/// per-instance starvation counts and their total come from one snapshot
/// (as the macOS StatsView reads them). A `has_*` false means that read
/// failed and its fields are zero.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StatsSnapshot {
    /// SYS.SYSTEM_STATUS
    pub has_system: bool,
    pub clock_hz: u32,
    pub sample_rate: u32,
    pub core_mv: u32,
    /// Hundredths of a degree C.
    pub temperature_centi: i32,
    /// SYS.SPDIF_TX_STATS
    pub has_spdif_tx: bool,
    pub spdif_underruns: u32,
    pub starvation_total: u32,
    pub starvation: [u32; 4],
    /// SYS.USB_AUDIO_STATUS
    pub has_usb: bool,
    pub usb_ring_overruns: u32,
}

impl StatsSnapshot {
    fn apply_system(&mut self, d: &[u8]) {
        if d.len() >= 12 {
            self.has_system = true;
            self.clock_hz = read_u32_le(d, 0);
            self.sample_rate = read_u32_le(d, 4);
            self.core_mv = read_u16_le(d, 8) as u32;
            self.temperature_centi = i16::from_le_bytes([d[10], d[11]]) as i32;
        }
    }

    fn apply_spdif_tx(&mut self, d: &[u8]) {
        if d.len() >= 24 {
            self.has_spdif_tx = true;
            self.spdif_underruns = read_u32_le(d, 0);
            self.starvation_total = read_u32_le(d, 4);
            for (i, v) in self.starvation.iter_mut().enumerate() {
                *v = read_u32_le(d, 8 + 4 * i);
            }
        }
    }

    fn apply_usb(&mut self, d: &[u8]) {
        if d.len() >= 8 {
            self.has_usb = true;
            self.usb_ring_overruns = read_u32_le(d, 4);
        }
    }
}

impl DspiCore {
    /// Every counter of the Statistics window: one read of each struct.
    pub fn fetch_stats(&self) -> Result<StatsSnapshot> {
        let dev = self.dev()?;
        let mut s = StatsSnapshot::default();
        if let Ok(d) = dev.poll(&vc::SYS::SYSTEM_STATUS, 0, 16) {
            s.apply_system(&d);
        }
        if let Ok(d) = dev.poll(&vc::SYS::SPDIF_TX_STATS, 0, 24) {
            s.apply_spdif_tx(&d);
        }
        if let Ok(d) = dev.poll(&vc::SYS::USB_AUDIO_STATUS, 0, 16) {
            s.apply_usb(&d);
        }
        Ok(s)
    }

    /// One status counter (`STAT_*`), from the SYS telemetry it moved to.
    pub fn fetch_stat(&self, which: u16) -> Result<u32> {
        let dev = self.dev()?;
        let read = |cmd: &crate::registry::VendorCommand, len: u16| dev.poll(cmd, 0, len);
        let u32_at = |d: &[u8], off: usize| -> Result<u32> {
            if d.len() < off + 4 {
                return Err(DeviceError::ShortRead { expected: off + 4, actual: d.len() });
            }
            Ok(read_u32_le(d, off))
        };
        match which {
            STAT_PDM_RING_OVERRUNS..=STAT_SPDIF_OVERRUNS => Ok(0),
            STAT_SPDIF_UNDERRUNS => u32_at(&read(&vc::SYS::SPDIF_TX_STATS, 24)?, 0),
            STAT_STARVATION_TOTAL..=21 => {
                u32_at(&read(&vc::SYS::SPDIF_TX_STATS, 24)?, 4 + 4 * (which - STAT_STARVATION_TOTAL) as usize)
            }
            STAT_USB_RING_OVERRUNS => u32_at(&read(&vc::SYS::USB_AUDIO_STATUS, 16)?, 4),
            STAT_CLOCK_HZ | STAT_SAMPLE_RATE | STAT_CORE_MV | STAT_TEMPERATURE => {
                let d = read(&vc::SYS::SYSTEM_STATUS, 16)?;
                if d.len() < 12 {
                    return Err(DeviceError::ShortRead { expected: 12, actual: d.len() });
                }
                Ok(match which {
                    STAT_CLOCK_HZ => read_u32_le(&d, 0),
                    STAT_SAMPLE_RATE => read_u32_le(&d, 4),
                    STAT_CORE_MV => read_u16_le(&d, 8) as u32,
                    _ => i16::from_le_bytes([d[10], d[11]]) as i32 as u32,
                })
            }
            _ => Err(DeviceError::InvalidArgument),
        }
    }

    pub fn fetch_buffer_stats(&self) -> Result<BufferStats> {
        let b = self.dev()?.poll(&vc::SYS::BUFFER_STATS, 0, 44)?;
        BufferStats::parse(&b).ok_or(DeviceError::ShortRead { expected: 44, actual: b.len() })
    }

    /// Start the buffer watermarks again from now.
    pub fn reset_buffer_stats(&self) -> Result<()> {
        self.send(&vc::SYS::STATS_RESET, 0, &[0x01])
    }

    pub fn fetch_spdif_rx_status(&self) -> Result<SpdifRxStatus> {
        let b = self.dev()?.poll(&vc::INPUT::SPDIF_RX_STATUS, 0, 16)?;
        SpdifRxStatus::parse(&b).ok_or(DeviceError::ShortRead { expected: 16, actual: b.len() })
    }

    /// The 24 bytes of IEC 60958 channel status of the locked S/PDIF input.
    pub fn fetch_spdif_rx_channel_status(&self) -> Result<[u8; 24]> {
        let b = self.get_min(&vc::INPUT::SPDIF_RX_CH_STATUS, 0, 24)?;
        let mut out = [0u8; 24];
        out.copy_from_slice(&b[..24]);
        Ok(out)
    }

    /// GPIO of S/PDIF receiver `index` (0-3).
    pub fn fetch_spdif_rx_pin(&self, index: u8) -> Result<u8> {
        Ok(self.get_min(&vc::INPUT::SPDIF_RX_PIN, index as u16, 1)?[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_snapshot_layout() {
        let mut s = StatsSnapshot::default();
        let mut sys = [0u8; 16];
        sys[..4].copy_from_slice(&150_000_000u32.to_le_bytes());
        sys[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        sys[8..10].copy_from_slice(&1100u16.to_le_bytes());
        sys[10..12].copy_from_slice(&(-250i16).to_le_bytes());
        s.apply_system(&sys);
        let mut tx = [0u8; 24];
        for (i, v) in [3u32, 10, 1, 2, 3, 4].iter().enumerate() {
            tx[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        s.apply_spdif_tx(&tx);
        s.apply_usb(&[0, 0, 0, 0, 9, 0, 0, 0]);
        assert_eq!((s.clock_hz, s.sample_rate, s.core_mv, s.temperature_centi), (150_000_000, 48_000, 1100, -250));
        assert_eq!((s.spdif_underruns, s.starvation_total, s.starvation), (3, 10, [1, 2, 3, 4]));
        assert_eq!(s.usb_ring_overruns, 9);
        assert!(s.has_system && s.has_spdif_tx && s.has_usb);
    }

    #[test]
    fn buffer_stats_layout() {
        let mut b = [0u8; 44];
        b[..4].copy_from_slice(&[4, 3, 0x34, 0x12]);
        b[4..10].copy_from_slice(&[10, 4, 1, 37, 25, 50]);
        b[36..42].copy_from_slice(&[12, 5, 30, 7, 2, 20]);
        let s = BufferStats::parse(&b).unwrap();
        assert_eq!((s.num_spdif, s.pdm_active, s.streaming, s.sequence), (4, false, true, 0x1234));
        assert_eq!(s.spdif[0], SpdifBufferStats { free: 10, prepared: 4, playing: 1, fill_pct: 37, min_pct: 25, max_pct: 50 });
        assert_eq!(s.pdm, PdmBufferStats::default());
        assert!(BufferStats::parse(&b[..43]).is_none());
    }

    #[test]
    fn spdif_rx_status_unpacks_debug_bytes() {
        let mut b = [0u8; 16];
        b[..4].copy_from_slice(&[2, 1, 3, 1]);
        b[4..8].copy_from_slice(&48000u32.to_le_bytes());
        b[8..12].copy_from_slice(&7u32.to_le_bytes());
        b[12..14].copy_from_slice(&52u16.to_le_bytes());
        b[14] = 2;
        b[15] = 0x31;
        let s = SpdifRxStatus::parse(&b).unwrap();
        assert_eq!((s.state, s.sample_rate, s.parity_errors, s.fifo_fill_pct), (2, 48000, 7, 52));
        assert_eq!((s.lib_state, s.stable_callbacks, s.lost_callbacks), (2, 3, 1));
    }
}
