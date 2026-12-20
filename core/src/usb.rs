//! The USB transport: vendor control transfers on interface 2 via libusb
//! (rusb), the protocol probe and gate, SYS.LAST_RESULT refusal reasons, the
//! chunked bulk parameter sessions and the notification endpoint reader.
//! Mirrors the macOS Console's `USBDevice.swift` and `USBNotificationReader.swift`.
//!
//! Nothing outside this file calls rusb control or bulk functions on an open
//! DSPi: the command layer, the analyser, statistics and the signal generator
//! all go through `transport::Transport`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use log::{debug, info, warn};
use rusb::{DeviceHandle, GlobalContext};

use crate::protocol::{REQ_TYPE_IN, REQ_TYPE_OUT};
use crate::registry::vc;
use crate::transport::*;

pub use crate::transport::{DeviceError as UsbError, Result};

/// Bounded so a wedged device cannot hold the bus for good; comfortably
/// longer than a flash-busy window (macOS `transferTimeoutMs`).
const TIMEOUT: Duration = Duration::from_millis(1500);

/// Bytes per STORE.ALL_PARAMS_CHUNK transfer. Linux usbfs caps a control
/// transfer at one page (4096), so the single-shot STORE.ALL_PARAMS (5920)
/// cannot be used here.
pub const BULK_CHUNK_SIZE: usize = 2048;

/// Bulk IN notification endpoint on the vendor interface.
pub const NOTIFY_ENDPOINT: u8 = 0x83;
const NOTIFY_PACKET_MAX: usize = 64;
/// The firmware sends a keep-alive after 100 ms idle, so reads return often
/// and a stop request is seen quickly.
const NOTIFY_READ_TIMEOUT: Duration = Duration::from_millis(200);
/// ParamSources this host writes with on its own USB link.
const USB_OWN_SOURCES: [u8; 2] = [PARAM_SRC_HOST_SET, PARAM_SRC_BULK_SET];

/// `UsbTransport::refusal_reason` with the transfer passed in: SYS.LAST_RESULT
/// is read only after a paged request to a paged board. An unprobed, legacy
/// or unsupported board, and a page-0 request, never get it (it would be a
/// paged request they don't understand).
fn refusal_reason_with(
    req: &CmdRequest,
    state: &ProtocolState,
    read: impl FnOnce(&CmdRequest) -> std::result::Result<Vec<u8>, ()>,
) -> LinkStatus {
    if req.page() == 0 || !state.is_paged() {
        return LinkStatus::Error;
    }
    match read(&CmdRequest::get(&vc::SYS::LAST_RESULT, 0, 8)) {
        Ok(reply) => last_result_status(&reply, req),
        Err(_) => LinkStatus::Error,
    }
}

struct Inner {
    protocol: ProtocolState,
    commands: Option<CommandSet>,
}

/// One open DSPi on USB. Dropped (or `close`d) when the connection ends; a
/// new connection is a new transport with a new generation.
pub struct UsbTransport {
    handle: Arc<DeviceHandle<GlobalContext>>,
    /// The device lock: one request at a time, held across a chunked bulk
    /// session (any other vendor request would tear it down on the device)
    /// and across a STALL and its SYS.LAST_RESULT read.
    bus: Mutex<()>,
    inner: Mutex<Inner>,
    generation: u64,
    connected: AtomicBool,
    /// Pre-May-2026 firmware on Raspberry Pi's vendor id: never probed with
    /// a paged request.
    legacy_vid: bool,
    reader: Mutex<Option<NotifyReader>>,
    sink: Arc<dyn NotificationSink>,
}

fn status_for(e: rusb::Error) -> LinkStatus {
    match e {
        // Only a real STALL is `Error`: the probe takes it to mean "this
        // board refused the request".
        rusb::Error::Pipe => LinkStatus::Error,
        rusb::Error::Timeout => LinkStatus::Timeout,
        rusb::Error::NoDevice | rusb::Error::NotFound => LinkStatus::NoDevice,
        // Unknown failures count as transient (macOS does the same).
        _ => LinkStatus::Timeout,
    }
}

impl UsbTransport {
    /// Wrap an opened handle with interface 2 claimed, probe what the board
    /// speaks (retrying while it boots), read its command set if paged and
    /// start the notification reader. Blocks for up to about 1.5 s.
    pub fn open(handle: DeviceHandle<GlobalContext>, legacy_vid: bool, sink: Arc<dyn NotificationSink>) -> Arc<Self> {
        let t = Arc::new(Self {
            handle: Arc::new(handle),
            bus: Mutex::new(()),
            inner: Mutex::new(Inner { protocol: ProtocolState::Unknown, commands: None }),
            generation: next_generation(),
            connected: AtomicBool::new(true),
            legacy_vid,
            reader: Mutex::new(None),
            sink,
        });
        for delay in OPEN_PROBE_DELAYS_MS {
            if delay > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            if t.probe() != ProbeOutcome::NotReady {
                break;
            }
        }
        info!("DSPi protocol: {:?}", t.protocol());
        t
    }

    /// The connection is gone: refuse everything from now on.
    pub fn close(&self) {
        self.connected.store(false, Ordering::SeqCst);
        self.reader.lock().unwrap().take();
    }

    /// One probe attempt; records the outcome (and the command set of a
    /// paged board) unless it is NotReady.
    fn probe(&self) -> ProbeOutcome {
        let outcome = if self.legacy_vid {
            // Old firmware on the old vendor id: only GET_PLATFORM.
            match self.exec(&CmdRequest::legacy_get(legacy_opcode::GET_PLATFORM, 7)) {
                Ok(r) => crate::protocol::parse_platform(&r).map(ProbeOutcome::Legacy).unwrap_or(ProbeOutcome::NotReady),
                Err(_) => ProbeOutcome::NotReady,
            }
        } else {
            run_probe(|req| self.exec(req))
        };
        let state = match &outcome {
            ProbeOutcome::Paged { major, minor } => ProtocolState::Paged { major: *major, minor: *minor },
            ProbeOutcome::Unsupported { major } => ProtocolState::Unsupported { major: *major },
            ProbeOutcome::Legacy(p) => ProtocolState::Legacy(*p),
            ProbeOutcome::NotReady => return outcome,
        };
        self.inner.lock().unwrap().protocol = state;
        if state.is_paged() {
            let cmd = vc::SYS::PAGE_COMMANDS;
            let set = CommandSet::read(|page| self.exec(&CmdRequest::get(&cmd, page as u16, 64)));
            self.inner.lock().unwrap().commands = Some(set);
            // Notifications only from a board that speaks the paged protocol
            let mut reader = self.reader.lock().unwrap();
            if reader.is_none() {
                *reader = Some(NotifyReader::start(Arc::clone(&self.handle), Arc::clone(&self.sink)));
            }
        }
        outcome
    }

    /// One control transfer; the caller holds the bus lock.
    fn transfer(&self, req: &CmdRequest) -> std::result::Result<Vec<u8>, rusb::Error> {
        match req.dir {
            Dir::Get => {
                let mut buf = vec![0u8; req.w_length as usize];
                let n = self.handle.read_control(REQ_TYPE_IN, req.b_request, req.w_value, req.w_index, &mut buf, TIMEOUT)?;
                buf.truncate(n);
                Ok(buf)
            }
            Dir::Set => {
                self.handle.write_control(REQ_TYPE_OUT, req.b_request, req.w_value, req.w_index, &req.payload, TIMEOUT)?;
                Ok(Vec::new())
            }
        }
    }

    /// `exec` with the bus lock already held.
    fn exec_locked(&self, req: &CmdRequest) -> std::result::Result<Vec<u8>, LinkStatus> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(LinkStatus::NoDevice);
        }
        let state = self.protocol();
        if !gate_admits(req, &state) {
            return Err(gate_refusal(&state));
        }
        // Always the vendor interface in wIndex's low byte.
        debug_assert_eq!(req.w_index & 0xFF, crate::protocol::VENDOR_INTERFACE as u16);
        match self.transfer(req) {
            Ok(d) => Ok(d),
            Err(e) => {
                let status = status_for(e);
                if status == LinkStatus::NoDevice {
                    self.connected.store(false, Ordering::SeqCst);
                }
                if status != LinkStatus::Error {
                    return Err(status);
                }
                Err(self.refusal_reason(req, &state))
            }
        }
    }

    /// Why a paged request was STALLed, from SYS.LAST_RESULT read under the
    /// same lock so no other request of ours lands in between. Only paged
    /// requests to a paged board have a record; anything else is `Error`.
    fn refusal_reason(&self, req: &CmdRequest, state: &ProtocolState) -> LinkStatus {
        refusal_reason_with(req, state, |lr| self.transfer(lr).map_err(|_| ()))
    }

    /// One chunk request of a bulk session, with the offset-0 busy retry.
    fn chunk(&self, req: &CmdRequest) -> std::result::Result<Vec<u8>, LinkStatus> {
        let mut r = self.exec_locked(req);
        if req.w_value == 0 {
            for delay in RETRY_DELAYS_MS {
                match r {
                    Err(s) if s.is_retryable() => {
                        thread::sleep(Duration::from_millis(delay));
                        r = self.exec_locked(req);
                    }
                    _ => break,
                }
            }
        }
        r
    }
}

impl Transport for UsbTransport {
    fn session(&self) -> SessionId {
        USB_SESSION
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn exec(&self, req: &CmdRequest) -> std::result::Result<Vec<u8>, LinkStatus> {
        let _bus = self.bus.lock().unwrap_or_else(|e| e.into_inner());
        self.exec_locked(req)
    }

    /// STORE.ALL_PARAMS_CHUNK GETs at offsets 0, 2048, ... under one hold of
    /// the device lock. Offset 0 snapshots the parameters on the device.
    fn read_bulk(&self, len: usize) -> std::result::Result<Vec<u8>, LinkStatus> {
        let cmd = vc::STORE::ALL_PARAMS_CHUNK;
        let _bus = self.bus.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let off = out.len();
            let n = BULK_CHUNK_SIZE.min(len - off);
            let chunk = self.chunk(&CmdRequest::get(&cmd, off as u16, n as u16))?;
            if chunk.is_empty() {
                return Err(LinkStatus::Error);
            }
            out.extend_from_slice(&chunk);
        }
        out.truncate(len);
        Ok(out)
    }

    /// STORE.ALL_PARAMS_CHUNK SETs in order under one hold of the device
    /// lock; the device applies the image once the last chunk lands.
    fn write_bulk(&self, blob: &[u8]) -> LinkStatus {
        let cmd = vc::STORE::ALL_PARAMS_CHUNK;
        let _bus = self.bus.lock().unwrap_or_else(|e| e.into_inner());
        for (i, part) in blob.chunks(BULK_CHUNK_SIZE).enumerate() {
            if let Err(s) = self.chunk(&CmdRequest::set(&cmd, (i * BULK_CHUNK_SIZE) as u16, part)) {
                return s;
            }
        }
        LinkStatus::Ok
    }

    fn protocol(&self) -> ProtocolState {
        self.inner.lock().unwrap().protocol
    }

    fn implements(&self, cmd: &crate::registry::VendorCommand, set: bool) -> Option<bool> {
        self.inner.lock().unwrap().commands.as_ref().and_then(|c| c.implements(cmd, set))
    }

    /// The old ENTER_BOOTLOADER (an IN transfer answering 01, then a reboot
    /// into BOOTSEL), only to a board classified legacy on this connection.
    fn enter_legacy_bootloader(&self) -> LinkStatus {
        if !self.protocol().is_legacy() {
            return LinkStatus::Unsupported;
        }
        match self.exec(&CmdRequest::legacy_get(legacy_opcode::ENTER_BOOTLOADER, 1)) {
            Ok(_) => LinkStatus::Ok,
            Err(s) => s,
        }
    }

    fn reprobe(&self) -> ProtocolState {
        if self.protocol() == ProtocolState::Unknown && self.is_connected() {
            self.probe();
        }
        self.protocol()
    }
}

impl Drop for UsbTransport {
    fn drop(&mut self) {
        self.close();
    }
}

/// The thread reading the notification endpoint of one connection.
struct NotifyReader {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl NotifyReader {
    fn start(handle: Arc<DeviceHandle<GlobalContext>>, sink: Arc<dyn NotificationSink>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("dspi-notify".into())
            .spawn(move || notify_loop(&handle, sink.as_ref(), &flag))
            .ok();
        Self { stop, thread }
    }
}

impl Drop for NotifyReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn notify_loop(handle: &DeviceHandle<GlobalContext>, sink: &dyn NotificationSink, stop: &AtomicBool) {
    let mut buf = [0u8; NOTIFY_PACKET_MAX];
    while !stop.load(Ordering::SeqCst) {
        match handle.read_bulk(NOTIFY_ENDPOINT, &mut buf, NOTIFY_READ_TIMEOUT) {
            // Everything but the 1-byte keep-alive goes to the monitor log;
            // only v2 packets are delivered (the v1 master volume has a v2 twin)
            Ok(n) if n > 1 => {
                let p = &buf[..n];
                debug!("Notification {p:02x?}");
                sink.record(p);
                if n >= 4 && p[0] == 0x02 {
                    sink.deliver(p, attributed_origin(p, USB_SESSION, &USB_OWN_SOURCES));
                }
            }
            Ok(_) | Err(rusb::Error::Timeout) | Err(rusb::Error::Interrupted) => {}
            Err(rusb::Error::Pipe) => {
                let _ = handle.clear_halt(NOTIFY_ENDPOINT);
            }
            Err(rusb::Error::NoDevice) | Err(rusb::Error::NotFound) => break,
            Err(e) => {
                warn!("Notification endpoint read failed: {e}");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    debug!("Notification reader stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PlatformInfo;

    /// The STALL path of `exec_locked`: LAST_RESULT only for a paged request
    /// to a paged board, matched to the request it explains.
    #[test]
    fn refusal_reason_reads_last_result_only_from_a_paged_board() {
        let req = CmdRequest::set(&vc::INPUT::SOURCE, 0, &[2]);
        for state in [ProtocolState::Unknown, ProtocolState::Legacy(PlatformInfo::default()), ProtocolState::Unsupported { major: 2 }] {
            let r = refusal_reason_with(&req, &state, |_| panic!("LAST_RESULT sent to {state:?}"));
            assert_eq!(r, LinkStatus::Error, "{state:?}");
        }
        let paged = ProtocolState::Paged { major: 1, minor: 0 };
        let old = CmdRequest::legacy_get(0x7F, 7);
        assert_eq!(refusal_reason_with(&old, &paged, |_| panic!("page 0 has no record")), LinkStatus::Error);
        // The record names the request: its code is the reason
        let id = req.id().to_le_bytes();
        let mut asked = None;
        let r = refusal_reason_with(&req, &paged, |lr| {
            asked = Some(lr.id());
            Ok(vec![id[0], id[1], 0, LinkStatus::VcState as u8, 0, 0, 0, 0])
        });
        assert_eq!((r, asked), (LinkStatus::VcState, Some(vc::SYS::LAST_RESULT.id)));
        // A record of another request, or no answer, is no reason
        assert_eq!(refusal_reason_with(&req, &paged, |_| Ok(vec![0xFF, 0xFF, 0, 0x14, 0, 0, 0, 0])), LinkStatus::Error);
        assert_eq!(refusal_reason_with(&req, &paged, |_| Err(())), LinkStatus::Error);
    }
}
