//! The client side of DSPi Link: reaching boards that other Consoles and
//! bridges share (spec 1.3, client duties). A port of the macOS Console's
//! `LinkClient`, `NetworkTransport`, `CompositeTransport`, `HubBrowser`,
//! `LinkTokenStore` and `DeviceLock`.
//!
//! - [`conn`]: one WebSocket to one hub (session, auth, correlation).
//! - [`network`]: a [`crate::transport::Transport`] over a hub's device,
//!   with the reconnect and pairing policy.
//! - [`browser`]: finds hubs (mDNS, typed addresses).
//! - [`composite`]: every route to every device as one list, and selection.
//! - [`service`]: ties them together on one serial queue for the C ABI.
//! - [`lock`]: the device lock around long operations.

pub mod addr;
pub mod browser;
pub mod composite;
pub mod conn;
pub mod dnssd_browse;
pub mod lock;
pub mod network;
pub mod notices;
pub mod queue;
pub mod service;
pub mod tokens;

#[cfg(test)]
mod browser_tests;
#[cfg(test)]
mod composite_tests;
#[cfg(test)]
pub(crate) mod tests;

use std::sync::OnceLock;

/// The process-wide runtime the client's sockets run on: two workers, made
/// on first use, never torn down (the hub server has its own).
pub fn runtime() -> tokio::runtime::Handle {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("dspi-link-client")
            .enable_all()
            .build()
            .expect("DSPi Link client runtime")
    })
    .handle()
    .clone()
}
