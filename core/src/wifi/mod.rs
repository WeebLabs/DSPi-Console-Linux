//! Wi-Fi devices: DSPi units on the network, controlled over the firmware's
//! UDP control protocol (DSPi 1.1.7, `ctrl_wire`).
//!
//! Layers, bottom up:
//!
//! - [`wire`]: the datagram codec (requests, replies, notifications,
//!   control-taken, telemetry, DISCOVER), byte-exact with `ctrl_wire.c`.
//! - [`engine`]: the control link's state machine, sans-IO (sequence numbers,
//!   resends, the disposable lane for display reads, HELLO/take/IN_USE,
//!   liveness), and [`link`], which runs it on a UDP socket.
//! - [`telemetry`]: the push subscription that serves meters and the analyser.
//! - [`transport`]: the link as a [`crate::transport::Transport`], so the rest
//!   of the core talks to a Wi-Fi device as it does to USB.
//! - [`radio`]: the RADIO page (Wi-Fi status, join/forget/scan, control
//!   config, Bluetooth) and [`adoption`], which puts a device on the network
//!   over USB.
//! - [`store`] / [`secret`]: control tokens (Secret Service, else a 0600 file)
//!   and the records of adopted devices.
//! - [`discovery`]: DISCOVER rounds and mDNS; [`controller`]: routes, the
//!   device the core is on over Wi-Fi or Bluetooth, moves between the two,
//!   automatic connects, and a board waited for ([`sleep`]).
//! - [`ffi`]: the C ABI (`dspi_wifi_*`, `dspi_radio_*`).
//!
//! Tokens and passphrases are never logged: requests print with the token
//! hidden, and nothing here formats a token or key into a message.

pub mod adoption;
pub mod carrier;
pub mod clock;
pub mod controller;
pub mod discovery;
pub mod engine;
pub mod ffi;
pub mod inputs;
pub mod link;
pub mod radio;
pub mod secret;
pub mod sleep;
pub mod sources;
pub mod store;
pub mod telemetry;
pub mod transport;
pub mod wire;

#[cfg(all(test, not(dspi_no_fake_wire)))]
pub(crate) mod fake;
