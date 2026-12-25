//! The control engine's messages over one BLE connection (macOS
//! `BLECarrier.swift`): fragments out, notifications put together, and BYE
//! acknowledged before the disconnect.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use super::central::{Central, Path, PathEvent};
use super::framing::{self, Reassembler};
use crate::transport::{LinkKind, PARAM_SRC_BLE};
use crate::wifi::carrier::{Carrier, CarrierEvent, CarrierSink, CarrierSource};

/// BLE paths open or opening in this process, and who wants to know. Nothing
/// scans while there is one: a connected device does not advertise, and the
/// radio is better spent on it.
#[derive(Default)]
pub struct LivePaths {
    count: AtomicUsize,
    changed: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl LivePaths {
    pub fn any(&self) -> bool {
        self.count.load(Ordering::SeqCst) > 0
    }

    pub fn on_change(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.changed.lock().unwrap() = Some(f);
    }

    fn step(&self, up: bool) {
        if up {
            self.count.fetch_add(1, Ordering::SeqCst);
        } else {
            self.count.fetch_sub(1, Ordering::SeqCst);
        }
        let f = self.changed.lock().unwrap().clone();
        if let Some(f) = f {
            f();
        }
    }
}

struct LiveGuard(Arc<LivePaths>);

impl LiveGuard {
    fn new(p: &Arc<LivePaths>) -> LiveGuard {
        p.step(true);
        LiveGuard(Arc::clone(p))
    }
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.step(false);
    }
}

/// One connection's state, shared with the central's thread. A replaced
/// connection keeps its own, so its late events change nothing here.
#[derive(Default)]
struct Attempt {
    fragment_data: Option<usize>,
    rx: Reassembler,
    closed: bool,
    live: Option<LiveGuard>,
}

pub struct BleCarrier {
    address: String,
    central: Arc<dyn Central>,
    live: Arc<LivePaths>,
    timeout: Duration,
    bye_wait: Duration,
    path: Option<(Box<dyn Path>, Arc<Mutex<Attempt>>)>,
}

impl BleCarrier {
    pub fn new(address: &str, central: Arc<dyn Central>, live: Arc<LivePaths>) -> BleCarrier {
        BleCarrier { address: address.to_string(), central, live, timeout: super::CONNECT_TIMEOUT, bye_wait: super::BYE_WAIT, path: None }
    }

    /// The fragments of a message for the open path, None when there is none
    /// or the message is larger than the device takes.
    fn cut(&self, message: &[u8]) -> Option<Vec<Vec<u8>>> {
        if message.len() > framing::MAX_MESSAGE {
            log::warn!("[BLE] a {} byte message does not fit and was not sent", message.len());
            return None;
        }
        let (_, a) = self.path.as_ref()?;
        let a = a.lock().unwrap();
        let data = a.fragment_data.filter(|_| !a.closed)?;
        Some(framing::fragments(message, data))
    }
}

impl Carrier for BleCarrier {
    /// Returns at once; `Opened` or `Lost` follows.
    fn open(&mut self, sink: CarrierSink) -> Result<(), String> {
        self.close();
        let attempt = Arc::new(Mutex::new(Attempt { live: Some(LiveGuard::new(&self.live)), ..Attempt::default() }));
        let (a, s, address) = (Arc::clone(&attempt), Arc::clone(&sink), self.address.clone());
        let path = self.central.connect(&self.address, self.timeout, Arc::new(move |ev| {
            // The sink and the guard run with the lock released.
            let mut ended = None;
            let out = {
                let mut a = a.lock().unwrap();
                if a.closed {
                    return;
                }
                match ev {
                    PathEvent::Ready { fragment_data } => {
                        a.fragment_data = Some(fragment_data);
                        Some(CarrierEvent::Opened)
                    }
                    PathEvent::Fragment(f) => a.rx.feed(&f).map(CarrierEvent::Message),
                    PathEvent::Closed(why) => {
                        log::info!("[BLE] {address}: {why}");
                        a.closed = true;
                        ended = a.live.take();
                        Some(CarrierEvent::Lost)
                    }
                }
            };
            drop(ended);
            if let Some(e) = out {
                s(e);
            }
        }));
        match path {
            Some(p) => self.path = Some((p, attempt)),
            None => {
                let live = attempt.lock().unwrap().live.take();
                drop(live);
                sink(CarrierEvent::Lost);
            }
        }
        Ok(())
    }

    /// A message sent before the path is up is dropped: the engine sends it
    /// again on `Opened`.
    fn send(&mut self, message: &[u8]) -> bool {
        if let Some(f) = self.cut(message) {
            if let Some((p, _)) = &self.path {
                p.write(f, None);
            }
        }
        true
    }

    fn send_final(&mut self, message: &[u8]) {
        let Some(f) = self.cut(message) else { return };
        let Some((p, _)) = &self.path else { return };
        let (tx, rx) = mpsc::channel();
        p.write(f, Some(Box::new(move || {
            let _ = tx.send(());
        })));
        let _ = rx.recv_timeout(self.bye_wait);
    }

    fn close(&mut self) {
        if let Some((p, a)) = self.path.take() {
            let live = {
                let mut a = a.lock().unwrap();
                a.closed = true;
                a.live.take()
            };
            p.cancel();
            drop(live);
        }
    }
}

impl Drop for BleCarrier {
    fn drop(&mut self) {
        self.close();
    }
}

/// [`crate::wifi::transport::ConnectOptions::via`] for a device on BLE.
pub struct BleSource {
    address: String,
    central: Arc<dyn Central>,
    live: Arc<LivePaths>,
}

impl BleSource {
    pub fn new(address: &str, central: Arc<dyn Central>, live: Arc<LivePaths>) -> BleSource {
        BleSource { address: address.to_string(), central, live }
    }
}

impl CarrierSource for BleSource {
    fn name(&self) -> String {
        format!("ble {}", self.address)
    }

    fn carrier(&self) -> Box<dyn Carrier> {
        Box::new(BleCarrier::new(&self.address, Arc::clone(&self.central), Arc::clone(&self.live)))
    }

    fn link_kind(&self) -> LinkKind {
        LinkKind::Ble
    }

    fn own_source(&self) -> u8 {
        PARAM_SRC_BLE
    }

    fn max_set(&self) -> usize {
        framing::MAX_SET
    }

    fn connect_window(&self) -> Duration {
        super::CONNECT_WINDOW
    }
}
