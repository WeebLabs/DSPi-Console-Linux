//! What carries the control protocol's messages for [`super::link::UdpLink`]
//! (macOS `ControlCarrier.swift`): a UDP socket ([`UdpCarrier`]) or the BLE
//! control service ([`crate::ble::carrier::BleCarrier`]), which moves
//! byte-identical messages. The engine owns framing, sequence numbers, HELLO
//! and resends; a carrier only moves whole messages.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

/// What a carrier tells the link, from any thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CarrierEvent {
    /// A path that was not there when `open` returned is up now (a BLE
    /// connection). UDP never says this: its path is up once `open` returns.
    Opened,
    /// One whole message from the device.
    Message(Vec<u8>),
    /// The path is gone and will not come back by itself (a BLE disconnect).
    Lost,
}

/// Takes the events; false once nobody listens any more.
pub type CarrierSink = Arc<dyn Fn(CarrierEvent) -> bool + Send + Sync>;

/// How [`super::transport::WifiTransport::connect`] reaches a device other
/// than by address: it makes one carrier per connection.
pub trait CarrierSource: Send + Sync {
    /// For the log and thread names.
    fn name(&self) -> String;
    fn carrier(&self) -> Box<dyn Carrier>;
    fn link_kind(&self) -> crate::transport::LinkKind;
    /// The source byte the device gives our writes in notifications.
    fn own_source(&self) -> u8;
    /// Longest SET payload that fits one message.
    fn max_set(&self) -> usize;
    /// How long the path may take to come up.
    fn connect_window(&self) -> Duration;
}

pub trait Carrier: Send {
    /// A new path to the device, in place of any there was. Events of the
    /// old path may still arrive at the sink it was opened with.
    fn open(&mut self, sink: CarrierSink) -> Result<(), String>;
    /// One message, best effort: the engine resends on its own schedule.
    /// False when the path broke under it and wants opening again.
    fn send(&mut self, message: &[u8]) -> bool;
    /// The last message (BYE). Returns once it has left, or after a short
    /// bound; [`Carrier::close`] follows.
    fn send_final(&mut self, message: &[u8]) {
        let _ = self.send(message);
    }
    fn close(&mut self);
}

fn bind_for(to: SocketAddrV4, local: Ipv4Addr) -> std::io::Result<UdpSocket> {
    let sock = UdpSocket::bind(SocketAddrV4::new(local, 0))?;
    sock.connect(to)?;
    sock.set_read_timeout(Some(Duration::from_millis(100)))?;
    Ok(sock)
}

/// A connected UDP socket and its receive thread. Each `open` is a new
/// source port, so the device sees a new address.
pub struct UdpCarrier {
    to: SocketAddrV4,
    local: Ipv4Addr,
    sock: Option<Arc<UdpSocket>>,
}

impl UdpCarrier {
    pub fn new(to: SocketAddrV4) -> UdpCarrier {
        let local = if to.ip().is_loopback() { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
        UdpCarrier { to, local, sock: None }
    }

    /// From another loopback address: to the device, another controller path.
    #[cfg(test)]
    pub fn new_from(to: SocketAddrV4, local: Ipv4Addr) -> UdpCarrier {
        UdpCarrier { to, local, sock: None }
    }
}

impl Carrier for UdpCarrier {
    fn open(&mut self, sink: CarrierSink) -> Result<(), String> {
        let sock = Arc::new(bind_for(self.to, self.local).map_err(|e| format!("socket for {}: {e}", self.to))?);
        self.sock = Some(Arc::clone(&sock));
        let name = format!("wifi recv {}", self.to);
        let _ = std::thread::Builder::new().name(name).spawn(move || {
            let mut buf = vec![0u8; 2048];
            loop {
                match sock.recv(&mut buf) {
                    Ok(n) => {
                        if !sink(CarrierEvent::Message(buf[..n].to_vec())) {
                            return;
                        }
                    }
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                    // ICMP port unreachable on a connected socket: a loss, keep listening.
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
                // Ends when the socket is replaced or the link stops (only this
                // thread and the carrier hold it).
                if Arc::strong_count(&sock) == 1 {
                    return;
                }
            }
        });
        Ok(())
    }

    fn send(&mut self, message: &[u8]) -> bool {
        match &self.sock {
            Some(s) => match s.send(message) {
                Ok(_) => true,
                // Refused: the device's port is closed right now; a loss.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => true,
                Err(e) => {
                    log::debug!("[WIFI] send to {}: {e}", self.to);
                    false
                }
            },
            None => false,
        }
    }

    fn close(&mut self) {
        self.sock = None;
    }
}
