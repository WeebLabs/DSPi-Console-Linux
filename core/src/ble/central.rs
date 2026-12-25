//! What the BLE link needs from the computer's Bluetooth: [`super::bluez`]
//! in the app, a stand-in in tests (macOS `BLECentral`).

use std::sync::Arc;
use std::time::{Duration, Instant};

/// The computer's Bluetooth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RadioState {
    /// Not asked yet.
    Unknown,
    /// No adapter, no bluetoothd or no system bus.
    Unsupported,
    /// BlueZ refuses this process.
    Unauthorized,
    PoweredOff,
    PoweredOn,
}

impl RadioState {
    /// As the status JSON names it.
    pub fn as_str(self) -> &'static str {
        match self {
            RadioState::Unknown => "unknown",
            RadioState::Unsupported => "none",
            RadioState::Unauthorized => "denied",
            RadioState::PoweredOff => "off",
            RadioState::PoweredOn => "on",
        }
    }

    /// What to tell a person, None when there is nothing wrong.
    pub fn message(self) -> Option<&'static str> {
        match self {
            RadioState::Unknown | RadioState::PoweredOn => None,
            RadioState::Unsupported => Some("This computer has no Bluetooth, or its Bluetooth service is not running."),
            RadioState::Unauthorized => Some("This computer does not let DSPi Console use Bluetooth."),
            RadioState::PoweredOff => Some("Bluetooth is off on this computer."),
        }
    }
}

/// One advertisement of the control service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sighting {
    /// `C6:05:…`, upper case.
    pub address: String,
    pub name: Option<String>,
    pub rssi: i16,
    pub at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CentralEvent {
    State(RadioState),
    Sighting(Sighting),
}

/// What happens on one connection, in this order: at most one `Ready`, then
/// `Fragment`s, then one `Closed` (also when it never became ready).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathEvent {
    /// Subscribed; each write may carry this many bytes after our header.
    Ready { fragment_data: usize },
    Fragment(Vec<u8>),
    /// For the log.
    Closed(String),
}

/// Called from the central's own thread; must not block.
pub type CentralSink = Arc<dyn Fn(CentralEvent) + Send + Sync>;
pub type PathSink = Arc<dyn Fn(PathEvent) + Send + Sync>;

/// One connection. Dropping it cancels it.
pub trait Path: Send {
    /// Writes fragments in order. `confirmed`: the last one waits for the
    /// device's acknowledgement; `done` runs once it is there (or the path
    /// closed).
    fn write(&self, fragments: Vec<Vec<u8>>, confirmed: Option<Box<dyn FnOnce() + Send>>);
    /// Disconnects. `Closed` follows.
    fn cancel(&self);
}

/// Every call returns at once.
pub trait Central: Send + Sync {
    fn state(&self) -> RadioState;
    /// Scan for the control service until [`Central::stop_scan`]. A radio
    /// that comes on later starts scanning then.
    fn start_scan(&self);
    fn stop_scan(&self);
    /// Connect and subscribe within `timeout`. None when Bluetooth is not on.
    fn connect(&self, address: &str, timeout: Duration, events: PathSink) -> Option<Box<dyn Path>>;
}
