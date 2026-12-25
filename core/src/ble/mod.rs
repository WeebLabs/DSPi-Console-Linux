//! Bluetooth LE control of a DSPi: this computer connects to the board's BLE
//! control service through BlueZ and runs the same control protocol as over
//! Wi-Fi (macOS `BLE/`, `ble_control_spec.md`). HELLO, the one controller,
//! the token, telemetry and chunking are the Wi-Fi engine's; only the carrier
//! and the timings differ.
//!
//! ```text
//! WifiTransport ── UdpLink/Engine ── BleCarrier ── Central ── BlueZ (D-Bus)
//!                     (wifi/)        (carrier.rs)  (central.rs)  (bluez.rs)
//!        BleCoordinator: scan rounds, who is in range, records (coordinator.rs)
//! ```
//!
//! - **Nothing touches Bluetooth until it is wanted**: [`BleCoordinator`]
//!   makes the central (and its D-Bus connection) only once a known device has
//!   BLE control on ([`records::BleRecord::control_on`]) or a person asks to
//!   scan. A computer with no adapter, no bluetoothd or no system bus reads as
//!   [`central::RadioState::Unsupported`] and nothing else changes.
//! - A device is addressed by its Bluetooth address (a random static address
//!   the firmware keeps), known from RADIO.BLE_STATUS over USB
//!   ([`BleCoordinator::learn`]) or from the first DISCOVER over BLE.
//! - No pairing: the link is never encrypted and the token is the access
//!   control, as over Wi-Fi.
//!
//! Which link a device uses (USB, Wi-Fi, BLE) and connecting by itself are
//! the caller's policy; see [`BleCoordinator`] for what it offers them.

use std::time::Duration;

use crate::wifi::engine::Tuning;
use crate::wifi::transport::ConnectError;

pub mod bluez;
pub mod carrier;
pub mod central;
pub mod coordinator;
pub mod framing;
pub mod records;

#[cfg(all(test, not(dspi_no_fake_wire)))]
pub(crate) mod mock_bluez;
#[cfg(all(test, not(dspi_no_fake_wire)))]
mod tests;

pub use coordinator::BleCoordinator;

/// The GATT service and its two characteristics (firmware `bt_gatt.c`).
pub const SERVICE_UUID: &str = "dcdd934e-90a2-4b1b-acfe-65cb2a3eb724";
/// Requests: write, and write without response.
pub const COMMAND_UUID: &str = "dcdd934f-90a2-4b1b-acfe-65cb2a3eb724";
/// Replies, notifications and telemetry: notify.
pub const REPLY_UUID: &str = "dcdd9350-90a2-4b1b-acfe-65cb2a3eb724";

/// Scan, connect, discover and subscribe; the device advertises every
/// 152.5 ms (1 s while it plays Bluetooth audio).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a connection may take, its first answer included.
pub const CONNECT_WINDOW: Duration = Duration::from_secs(10);
/// Longest wait for BYE's write to be acknowledged before disconnecting.
pub const BYE_WAIT: Duration = Duration::from_millis(500);
/// A device counts as in range this long after its last advertisement.
pub const SIGHTING_FRESHNESS: Duration = Duration::from_secs(20);
/// Scan rounds: listen this long, then pause, while nothing is connected.
pub const SCAN_ON: Duration = Duration::from_secs(6);
pub const SCAN_OFF: Duration = Duration::from_secs(9);
/// Pause before an unknown advertiser that did not identify is asked again.
pub const IDENTIFY_RETRY: Duration = Duration::from_secs(120);
/// Display polls a hub sends one device over BLE each second: a 60 ms round
/// trip leaves room for the UI's own.
pub const MAX_POLLS_PER_SECOND: u32 = 8;

/// The control engine's timings for BLE (macOS `UDPControlTuning.bluetooth`).
pub fn tuning() -> Tuning {
    let ms = Duration::from_millis;
    Tuning {
        // The device takes one request at a time and the link layer resends.
        resend: vec![ms(1000), ms(2000), ms(3000)],
        poll_deadline: ms(500),
        degraded_after: ms(4500),
        offline_after: ms(8000),
        // The device drops a silent controller after 10 s: this plus the
        // resends stays under it.
        reclaim_after: ms(3500),
        // The device's floor for a controller on BLE.
        telemetry_interval: ms(250),
        telemetry_slow_divider: 2,
        telemetry_stall_after: ms(1500),
        single_flight: true,
        poll_hold: ms(10),
        poll_floor: ms(250),
        chunk_size: framing::CHUNK,
        ..Tuning::default()
    }
}

/// What to tell a person about a failed connection.
pub fn error_message(e: &ConnectError) -> String {
    match e {
        ConnectError::NoAnswer => "Could not reach the device over Bluetooth.".into(),
        ConnectError::WrongDevice { .. } => "Another DSPi answered over Bluetooth.".into(),
        e => e.message(),
    }
}

/// A Bluetooth address as BlueZ writes it (`C6:05:…`, upper case).
pub fn address_text(msb_first: &[u8; 6]) -> String {
    msb_first.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// What a device says about its BLE control over any other link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbFacts {
    /// Stored: BLE control on, open mode.
    pub control_on: bool,
    pub open_mode: bool,
    /// Its own address, None while it has not made one.
    pub address: Option<String>,
}

impl UsbFacts {
    /// From RADIO.CTRL_CONFIG (0x0D40) and RADIO.BLE_STATUS (0x0D48). None
    /// when either is too short.
    pub fn parse(ctrl_config: &[u8], ble_status: &[u8]) -> Option<UsbFacts> {
        const STORED: u8 = 32;
        let (enable, flags) = (*ctrl_config.first()?, *ble_status.first()?);
        let mac: [u8; 6] = ble_status.get(4..10)?.try_into().ok()?;
        let address = (flags & STORED != 0 && mac != [0; 6]).then(|| address_text(&mac));
        Some(UsbFacts { control_on: enable & 2 != 0, open_mode: enable & 4 != 0, address })
    }
}
