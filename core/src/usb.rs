//! The USB transport: vendor control transfers on interface 2 via libusb
//! (rusb), the protocol probe and gate, SYS.LAST_RESULT refusal reasons, the
//! chunked bulk parameter sessions and the notification endpoint reader.
//! Mirrors the macOS Console's `USBDevice.swift` and `USBNotificationReader.swift`.
//!
//! Nothing outside this file calls rusb control or bulk functions on an open
//! DSPi: the command layer, the analyser, statistics and the signal generator
//! all go through `transport::Transport`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use rusb::{DeviceHandle, GlobalContext};

use crate::attribution::{WriterFifo, ATTRIBUTION_WINDOW};
use crate::link::hub::router::is_non_notifying_set;
use crate::link::client::notices::{self, lock_text};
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
) -> VcStatus {
    if req.page() == 0 || !state.is_paged() {
        return VcStatus::Error;
    }
    match read(&CmdRequest::get(&vc::SYS::LAST_RESULT, 0, 8)) {
        Ok(reply) => last_result_status(&reply, req),
        Err(_) => VcStatus::Error,
    }
}

struct Inner {
    protocol: ProtocolState,
    commands: Option<CommandSet>,
}

/// Who gets this board's notifications, and who wrote what: shared with the
/// endpoint reader.
///
/// Every SET reaching the board (the local UI's and, while the board is
/// shared, every hub session's) is recorded under the device lock just
/// before it goes out, so the queue is in the order the board ran them; the
/// reader gives each host-sourced notification to the oldest writer still
/// within the window. The local UI drops the echo of its own writes
/// (origin 1) and applies everyone else's; the hub relays each packet to
/// its clients with the same origin (macOS: the local UI is session 1 on
/// the hub, which attributes every write on the board).
struct Delivery {
    sink: Arc<dyn NotificationSink>,
    writers: Mutex<WriterFifo>,
    /// The hub sharing this board, if any.
    tap: Mutex<Option<Arc<dyn LinkTap>>>,
    /// The local UI is on this board (not on one reached through a hub
    /// while this one stays shared).
    local: AtomicBool,
    /// A request of the local UI was refused while another console held the
    /// hub's lock: what it changed meanwhile (a restore, say) was announced
    /// while the UI could not read it.
    refused: AtomicBool,
}

impl Delivery {
    fn tap(&self) -> Option<Arc<dyn LinkTap>> {
        self.tap.lock().unwrap().clone()
    }

    /// The hub's say over a request of the local UI. The first one let
    /// through after a refusal re-reads the whole state (a synthetic
    /// BULK_INVALIDATED): the notifications the lock holder's writes raised
    /// arrived while the UI's re-read was refused, so its state can be stale.
    fn admit_local(&self, req: &CmdRequest) -> LocalAdmission {
        let Some(tap) = self.tap() else { return LocalAdmission::Run };
        let a = tap.admit_local(req);
        if a == LocalAdmission::Locked {
            self.refused.store(true, Ordering::SeqCst);
        } else if self.refused.swap(false, Ordering::SeqCst) && self.local.load(Ordering::SeqCst) {
            self.sink.deliver(&crate::wifi::controller::RESYNC_PACKET, 0);
        }
        a
    }

    /// One packet from the endpoint (keep-alives already dropped).
    fn packet(&self, p: &[u8]) {
        let local = self.local.load(Ordering::SeqCst);
        if local {
            self.sink.record(p);
        }
        if p.len() < 4 || p[0] != 0x02 {
            return;
        }
        let origin = match attribution_source(p) {
            Some(src) if USB_OWN_SOURCES.contains(&src) => {
                self.writers.lock().unwrap().consume(Instant::now(), ATTRIBUTION_WINDOW)
            }
            _ => 0,
        };
        if local {
            self.sink.deliver(p, origin);
        }
        if let Some(tap) = self.tap() {
            tap.notification(p, origin);
        }
    }

    /// Records `session` as the writer of `req` if it is a SET the board
    /// notifies.
    fn record(&self, req: &CmdRequest, session: SessionId) -> Option<crate::attribution::WriterToken> {
        if req.dir != Dir::Set || is_non_notifying_set(req.id()) {
            return None;
        }
        Some(self.writers.lock().unwrap().record(session, req.id(), req.w_value as u32, Instant::now()))
    }

    fn rollback(&self, token: Option<crate::attribution::WriterToken>) {
        if let Some(t) = token {
            self.writers.lock().unwrap().rollback(t);
        }
    }
}

/// One open DSPi on USB. Dropped (or `close`d) when the connection ends; a
/// new connection is a new transport with a new generation.
pub struct UsbTransport {
    handle: Arc<DeviceHandle<GlobalContext>>,
    /// The device lock: one request at a time, held across a chunked bulk
    /// session (any other vendor request would tear it down on the device)
    /// and across a STALL and its SYS.LAST_RESULT read. Taken in turn: a
    /// worker's run of reads (a Control Surfaces refresh) lets the UI's
    /// status poll in between, rather than winning the lock back each time.
    bus: FairLock,
    inner: Mutex<Inner>,
    generation: u64,
    connected: AtomicBool,
    /// Pre-May-2026 firmware on Raspberry Pi's vendor id: never probed with
    /// a paged request.
    legacy_vid: bool,
    reader: Mutex<Option<NotifyReader>>,
    delivery: Arc<Delivery>,
}

/// A lock handed over in the order it was asked for (a ticket lock). A plain
/// mutex lets the thread that just released it take it again at once, so a
/// thread issuing requests back to back can hold the bus for its whole run
/// while another waits for one request.
#[derive(Default)]
pub(crate) struct FairLock {
    /// (next ticket, ticket being served)
    turn: Mutex<(u64, u64)>,
    cv: Condvar,
}

pub(crate) struct FairGuard<'a>(&'a FairLock);

impl FairLock {
    pub(crate) fn lock(&self) -> FairGuard<'_> {
        let mut t = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        let mine = t.0;
        t.0 += 1;
        while t.1 != mine {
            t = self.cv.wait(t).unwrap_or_else(|e| e.into_inner());
        }
        FairGuard(self)
    }
}

impl Drop for FairGuard<'_> {
    fn drop(&mut self) {
        let mut t = self.0.turn.lock().unwrap_or_else(|e| e.into_inner());
        t.1 += 1;
        drop(t);
        self.0.cv.notify_all();
    }
}

fn status_for(e: rusb::Error) -> VcStatus {
    match e {
        // Only a real STALL is `Error`: the probe takes it to mean "this
        // board refused the request".
        rusb::Error::Pipe => VcStatus::Error,
        rusb::Error::Timeout => VcStatus::Timeout,
        rusb::Error::NoDevice | rusb::Error::NotFound => VcStatus::NoDevice,
        // Unknown failures count as transient (macOS does the same).
        _ => VcStatus::Timeout,
    }
}

impl UsbTransport {
    /// Wrap an opened handle with interface 2 claimed, probe what the board
    /// speaks (retrying while it boots), read its command set if paged and
    /// start the notification reader. Blocks for up to about 1.5 s.
    /// `local`: the UI is on this board (see [`UsbTransport::set_local_delivery`]).
    /// `started` gets the transport before the first request, for `abandon`.
    pub fn open(handle: DeviceHandle<GlobalContext>, legacy_vid: bool, sink: Arc<dyn NotificationSink>, local: bool,
                started: impl FnOnce(&Arc<Self>)) -> Arc<Self> {
        let t = Arc::new(Self {
            handle: Arc::new(handle),
            bus: FairLock::default(),
            inner: Mutex::new(Inner { protocol: ProtocolState::Unknown, commands: None }),
            generation: next_generation(),
            connected: AtomicBool::new(true),
            legacy_vid,
            reader: Mutex::new(None),
            delivery: Arc::new(Delivery {
                sink,
                writers: Mutex::new(WriterFifo::default()),
                tap: Mutex::new(None),
                local: AtomicBool::new(local),
                refused: AtomicBool::new(false),
            }),
        });
        started(&t);
        for delay in OPEN_PROBE_DELAYS_MS {
            if !pause_while_open(&*t, delay) || t.probe() != ProbeOutcome::NotReady {
                break;
            }
        }
        info!("DSPi protocol: {:?}", t.protocol());
        t
    }

    /// Refuse everything from now on, and tell nobody anything more. Returns
    /// at once; `close` also waits for the notification reader.
    pub fn abandon(&self) {
        self.connected.store(false, Ordering::SeqCst);
        self.delivery.local.store(false, Ordering::SeqCst);
        self.delivery.tap.lock().unwrap().take();
    }

    /// The connection is gone.
    pub fn close(&self) {
        self.abandon();
        self.reader.lock().unwrap().take();
    }

    /// Whether the local UI gets this board's notifications (and logs them in
    /// the Interrupt Monitor). Off while it drives a board through a hub and
    /// this one stays open only to be shared.
    pub fn set_local_delivery(&self, on: bool) {
        self.delivery.local.store(on, Ordering::SeqCst);
    }

    /// One request of `session` under the bus lock, recorded as a writer.
    fn exec_recorded(&self, req: &CmdRequest, session: SessionId) -> std::result::Result<Vec<u8>, VcStatus> {
        let _bus = self.bus.lock();
        let token = self.delivery.record(req, session);
        let r = self.exec_locked(req);
        if r.is_err() {
            self.delivery.rollback(token);
        }
        r
    }

    /// The hub's checks for a command of the local UI, when it shares this
    /// board.
    fn admit_local(&self, req: &CmdRequest) -> LocalAdmission {
        self.delivery.admit_local(req)
    }

    /// STORE.ALL_PARAMS_CHUNK GETs at offsets 0, 2048, ... under one hold of
    /// the device lock. Offset 0 snapshots the parameters on the device.
    fn read_bulk_unchecked(&self, len: usize) -> std::result::Result<Vec<u8>, VcStatus> {
        let cmd = vc::STORE::ALL_PARAMS_CHUNK;
        let _bus = self.bus.lock();
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let off = out.len();
            let n = BULK_CHUNK_SIZE.min(len - off);
            let chunk = match self.chunk(&CmdRequest::get(&cmd, off as u16, n as u16)) {
                Ok(c) if !c.is_empty() => c,
                // The end of another format's shorter image: its version says so
                _ if out.first().is_some_and(|&v| v != crate::protocol::WIRE_FORMAT_VERSION) => return Ok(out),
                Ok(_) => return Err(VcStatus::Error),
                Err(s) => return Err(s),
            };
            out.extend_from_slice(&chunk);
        }
        out.truncate(len);
        Ok(out)
    }

    fn write_bulk_recorded(&self, blob: &[u8], session: SessionId) -> VcStatus {
        let cmd = vc::STORE::ALL_PARAMS_CHUNK;
        let _bus = self.bus.lock();
        // One image, one BULK_INVALIDATED (source BULK_SET) once the last
        // chunk lands: one writer.
        let token = self.delivery.record(&CmdRequest::set(&vc::STORE::ALL_PARAMS, 0, &[]), session);
        for (i, part) in blob.chunks(BULK_CHUNK_SIZE).enumerate() {
            if let Err(s) = self.chunk(&CmdRequest::set(&cmd, (i * BULK_CHUNK_SIZE) as u16, part)) {
                self.delivery.rollback(token);
                return s;
            }
        }
        VcStatus::Ok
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
                *reader = Some(NotifyReader::start(Arc::clone(&self.handle), Arc::clone(&self.delivery)));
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
    fn exec_locked(&self, req: &CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(VcStatus::NoDevice);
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
                if status == VcStatus::NoDevice {
                    self.connected.store(false, Ordering::SeqCst);
                }
                if status != VcStatus::Error {
                    return Err(status);
                }
                Err(self.refusal_reason(req, &state))
            }
        }
    }

    /// Why a paged request was STALLed, from SYS.LAST_RESULT read under the
    /// same lock so no other request of ours lands in between. Only paged
    /// requests to a paged board have a record; anything else is `Error`.
    fn refusal_reason(&self, req: &CmdRequest, state: &ProtocolState) -> VcStatus {
        refusal_reason_with(req, state, |lr| self.transfer(lr).map_err(|_| ()))
    }

    /// One chunk request of a bulk session, with the offset-0 busy retry.
    fn chunk(&self, req: &CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> {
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

    /// The local UI's command. While the board is shared, the hub's lock
    /// and analyser arbitration apply to it as to any session.
    fn exec(&self, req: &CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> {
        match self.admit_local(req) {
            LocalAdmission::Run => self.exec_recorded(req, USB_SESSION),
            LocalAdmission::AnswerOk => Ok(Vec::new()),
            LocalAdmission::Locked => {
                notices::shared().post_lock(lock_text::LOCKED);
                Err(VcStatus::Locked)
            }
        }
    }

    /// A hub session's command; the hub's router already checked it.
    fn exec_as(&self, req: &CmdRequest, session: SessionId) -> std::result::Result<Vec<u8>, VcStatus> {
        if session == USB_SESSION {
            return self.exec(req);
        }
        self.exec_recorded(req, session)
    }

    /// The whole image for the local UI (the hub's lock applies).
    fn read_bulk(&self, len: usize) -> std::result::Result<Vec<u8>, VcStatus> {
        if self.admit_local(&CmdRequest::get(&vc::STORE::ALL_PARAMS, 0, len.min(u16::MAX as usize) as u16)) == LocalAdmission::Locked {
            notices::shared().post_lock(lock_text::LOCKED);
            return Err(VcStatus::Locked);
        }
        self.read_bulk_unchecked(len)
    }

    fn read_bulk_as(&self, len: usize, session: SessionId) -> std::result::Result<Vec<u8>, VcStatus> {
        if session == USB_SESSION {
            return self.read_bulk(len);
        }
        self.read_bulk_unchecked(len)
    }

    /// STORE.ALL_PARAMS_CHUNK SETs in order under one hold of the device
    /// lock; the device applies the image once the last chunk lands.
    fn write_bulk(&self, blob: &[u8]) -> VcStatus {
        let whole = CmdRequest::set(&vc::STORE::ALL_PARAMS, 0, &[]);
        match self.admit_local(&whole) {
            LocalAdmission::Run | LocalAdmission::AnswerOk => self.write_bulk_recorded(blob, USB_SESSION),
            LocalAdmission::Locked => {
                notices::shared().post_lock(lock_text::LOCKED);
                VcStatus::Locked
            }
        }
    }

    fn write_bulk_as(&self, blob: &[u8], session: SessionId) -> VcStatus {
        if session == USB_SESSION {
            return self.write_bulk(blob);
        }
        self.write_bulk_recorded(blob, session)
    }

    fn set_link_tap(&self, tap: Option<Arc<dyn LinkTap>>) {
        *self.delivery.tap.lock().unwrap() = tap;
    }

    fn attributes_writes(&self) -> bool {
        true
    }

    /// The hub's lock, as the local UI, while the board is shared; with no
    /// hub there is nobody to lock out.
    fn acquire_lock(&self, _reason: &str, timeout: Duration) -> bool {
        notices::shared().note(lock_text::LOCKED);
        match self.delivery.tap() {
            Some(tap) => {
                let ok = tap.acquire_local_lock(timeout);
                if !ok {
                    notices::shared().post_lock(lock_text::LOCKED);
                }
                ok
            }
            None => true,
        }
    }

    fn release_lock(&self) {
        if let Some(tap) = self.delivery.tap() {
            tap.release_local_lock();
        }
    }

    fn protocol(&self) -> ProtocolState {
        self.inner.lock().unwrap().protocol
    }

    fn implements(&self, cmd: &crate::registry::VendorCommand, set: bool) -> Option<bool> {
        self.inner.lock().unwrap().commands.as_ref().and_then(|c| c.implements(cmd, set))
    }

    /// The old ENTER_BOOTLOADER (an IN transfer answering 01, then a reboot
    /// into BOOTSEL), only to a board classified legacy on this connection.
    fn enter_legacy_bootloader(&self) -> VcStatus {
        if !self.protocol().is_legacy() {
            return VcStatus::Unsupported;
        }
        match self.exec(&CmdRequest::legacy_get(legacy_opcode::ENTER_BOOTLOADER, 1)) {
            Ok(_) => VcStatus::Ok,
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
    fn start(handle: Arc<DeviceHandle<GlobalContext>>, delivery: Arc<Delivery>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("dspi-notify".into())
            .spawn(move || notify_loop(&handle, &delivery, &flag))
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

fn notify_loop(handle: &DeviceHandle<GlobalContext>, delivery: &Delivery, stop: &AtomicBool) {
    let mut buf = [0u8; NOTIFY_PACKET_MAX];
    // Failures in a row: reported to the monitor once they last a second
    let mut failures = 0u32;
    delivery.sink.reader_error(None);
    while !stop.load(Ordering::SeqCst) {
        match handle.read_bulk(NOTIFY_ENDPOINT, &mut buf, NOTIFY_READ_TIMEOUT) {
            // Everything but the 1-byte keep-alive goes to the monitor log;
            // only v2 packets are delivered (the v1 master volume has a v2 twin)
            Ok(n) if n > 1 => {
                let p = &buf[..n];
                debug!("Notification {p:02x?}");
                delivery.packet(p);
                reader_works(delivery, &mut failures);
            }
            Ok(_) | Err(rusb::Error::Timeout) | Err(rusb::Error::Interrupted) => reader_works(delivery, &mut failures),
            Err(rusb::Error::Pipe) => {
                let _ = handle.clear_halt(NOTIFY_ENDPOINT);
            }
            Err(rusb::Error::NoDevice) | Err(rusb::Error::NotFound) => break,
            Err(e) => {
                failures += 1;
                if failures == 10 {
                    delivery.sink.reader_error(Some(&format!("The device's notifications can't be read: {e}")));
                }
                warn!("Notification endpoint read failed: {e}");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    debug!("Notification reader stopped");
}

fn reader_works(delivery: &Delivery, failures: &mut u32) {
    if *failures >= 10 {
        delivery.sink.reader_error(None);
    }
    *failures = 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PlatformInfo;

    #[derive(Default)]
    struct Collect {
        delivered: Mutex<Vec<(Vec<u8>, SessionId)>>,
        recorded: Mutex<usize>,
    }

    impl NotificationSink for Collect {
        fn deliver(&self, packet: &[u8], origin: SessionId) {
            self.delivered.lock().unwrap().push((packet.to_vec(), origin));
        }
        fn record(&self, _packet: &[u8]) {
            *self.recorded.lock().unwrap() += 1;
        }
    }

    /// The origins it heard; the hub's lock held by another console.
    #[derive(Default)]
    struct Tap(Mutex<Vec<SessionId>>, AtomicBool);

    impl LinkTap for Tap {
        fn notification(&self, _packet: &[u8], origin: SessionId) {
            self.0.lock().unwrap().push(origin);
        }
        fn admit_local(&self, _req: &CmdRequest) -> LocalAdmission {
            if self.1.load(Ordering::SeqCst) {
                LocalAdmission::Locked
            } else {
                LocalAdmission::Run
            }
        }
        fn acquire_local_lock(&self, _timeout: Duration) -> bool {
            true
        }
        fn release_local_lock(&self) {}
    }

    fn param_changed(seq: u8, source: u8) -> Vec<u8> {
        vec![0x02, 0x02, 0, seq, 16, 0, 4, 0, source, 0, 0, 0, 0, 0, 0xA0, 0xC1]
    }

    fn delivery(local: bool) -> (Delivery, Arc<Collect>, Arc<Tap>) {
        let sink = Arc::new(Collect::default());
        let tap = Arc::new(Tap::default());
        let d = Delivery {
            sink: sink.clone(),
            writers: Mutex::new(WriterFifo::default()),
            tap: Mutex::new(Some(tap.clone() as Arc<dyn LinkTap>)),
            local: AtomicBool::new(local),
            refused: AtomicBool::new(false),
        };
        (d, sink, tap)
    }

    /// The board's writers in the order they reached it: the local UI's
    /// echo is its own (1), a hub session's is that session's, and a knob
    /// is nobody's. The hub gets each with the same origin.
    #[test]
    fn notifications_carry_the_writer_to_the_ui_and_the_hub() {
        let (d, sink, tap) = delivery(true);
        let vol = CmdRequest::set(&vc::ROUTE::USER_VOLUME, 0, &[0, 0, 0xA0, 0xC1]);
        d.record(&vol, USB_SESSION);
        d.record(&CmdRequest::set(&vc::ROUTE::USER_VOLUME, 1, &[0; 4]), 7);
        assert!(d.record(&CmdRequest::set(&vc::MEAS::RTA_STOP, 0, &[]), 7).is_none(), "never notifies");
        d.packet(&param_changed(1, PARAM_SRC_HOST_SET));
        d.packet(&param_changed(2, PARAM_SRC_HOST_SET));
        d.packet(&param_changed(3, 0));
        let origins: Vec<_> = sink.delivered.lock().unwrap().iter().map(|(_, o)| *o).collect();
        assert_eq!(origins, vec![USB_SESSION, 7, 0]);
        assert_eq!(*tap.0.lock().unwrap(), vec![USB_SESSION, 7, 0]);
        assert!(is_own_write(origins[0], USB_SESSION) && !is_own_write(origins[1], USB_SESSION));
    }

    #[test]
    fn a_board_kept_open_for_sharing_feeds_only_the_hub() {
        let (d, sink, tap) = delivery(false);
        d.packet(&param_changed(1, 0));
        assert!(sink.delivered.lock().unwrap().is_empty());
        assert_eq!(*sink.recorded.lock().unwrap(), 0, "nor the Interrupt Monitor");
        assert_eq!(tap.0.lock().unwrap().len(), 1);
    }

    /// While another console holds the hub's lock the local UI's re-reads
    /// are refused; once one gets through, the state is read again once.
    #[test]
    fn the_first_request_after_a_lock_refusal_re_reads_the_state() {
        let (d, sink, tap) = delivery(true);
        let get = CmdRequest::get(&vc::ROUTE::MASTER_VOLUME, 0, 4);
        assert_eq!(d.admit_local(&get), LocalAdmission::Run);
        assert!(sink.delivered.lock().unwrap().is_empty(), "no refusal, no re-read");
        tap.1.store(true, Ordering::SeqCst);
        assert_eq!(d.admit_local(&get), LocalAdmission::Locked);
        assert_eq!(d.admit_local(&get), LocalAdmission::Locked);
        assert!(sink.delivered.lock().unwrap().is_empty(), "not while the lock is held");
        tap.1.store(false, Ordering::SeqCst);
        assert_eq!(d.admit_local(&get), LocalAdmission::Run);
        assert_eq!(d.admit_local(&get), LocalAdmission::Run);
        let got = sink.delivered.lock().unwrap().clone();
        assert_eq!(got.len(), 1, "one re-read");
        assert_eq!((got[0].0[1], got[0].1), (0x03, 0), "a BULK_INVALIDATED of nobody's");
    }

    #[test]
    fn a_failed_write_gives_its_attribution_back() {
        let (d, sink, _) = delivery(true);
        let t = d.record(&CmdRequest::set(&vc::ROUTE::USER_VOLUME, 0, &[0; 4]), 9);
        d.rollback(t);
        d.packet(&param_changed(1, PARAM_SRC_HOST_SET));
        assert_eq!(sink.delivered.lock().unwrap()[0].1, 0);
    }

    /// The STALL path of `exec_locked`: LAST_RESULT only for a paged request
    /// to a paged board, matched to the request it explains.
    #[test]
    fn refusal_reason_reads_last_result_only_from_a_paged_board() {
        let req = CmdRequest::set(&vc::INPUT::SOURCE, 0, &[2]);
        for state in [ProtocolState::Unknown, ProtocolState::Legacy(PlatformInfo::default()), ProtocolState::Unsupported { major: 2 }] {
            let r = refusal_reason_with(&req, &state, |_| panic!("LAST_RESULT sent to {state:?}"));
            assert_eq!(r, VcStatus::Error, "{state:?}");
        }
        let paged = ProtocolState::Paged { major: 1, minor: 0 };
        let old = CmdRequest::legacy_get(0x7F, 7);
        assert_eq!(refusal_reason_with(&old, &paged, |_| panic!("page 0 has no record")), VcStatus::Error);
        // The record names the request: its code is the reason
        let id = req.id().to_le_bytes();
        let mut asked = None;
        let r = refusal_reason_with(&req, &paged, |lr| {
            asked = Some(lr.id());
            Ok(vec![id[0], id[1], 0, VcStatus::VcState as u8, 0, 0, 0, 0])
        });
        assert_eq!((r, asked), (VcStatus::VcState, Some(vc::SYS::LAST_RESULT.id)));
        // A record of another request, or no answer, is no reason
        assert_eq!(refusal_reason_with(&req, &paged, |_| Ok(vec![0xFF, 0xFF, 0, 0x14, 0, 0, 0, 0])), VcStatus::Error);
        assert_eq!(refusal_reason_with(&req, &paged, |_| Err(())), VcStatus::Error);
    }
}

#[cfg(test)]
mod fair_lock_tests {
    use super::FairLock;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    /// How many holds a thread taking `lock` back to back gets in while
    /// another asks for it once, worst of 20 asks.
    fn holds_while_waiting<G>(lock: impl Fn() -> G + Send + Sync + 'static) -> u64 {
        let lock = Arc::new(lock);
        let stop = Arc::new(AtomicBool::new(false));
        let holds = Arc::new(AtomicU64::new(0));
        let (l, s, h) = (Arc::clone(&lock), Arc::clone(&stop), Arc::clone(&holds));
        let busy = std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                let _g = l();
                std::thread::sleep(Duration::from_millis(2));
                h.fetch_add(1, Ordering::SeqCst);
            }
        });
        std::thread::sleep(Duration::from_millis(20));
        let mut worst = 0;
        for _ in 0..20 {
            let before = holds.load(Ordering::SeqCst);
            drop(lock());
            worst = worst.max(holds.load(Ordering::SeqCst) - before);
            std::thread::sleep(Duration::from_millis(3));
        }
        stop.store(true, Ordering::SeqCst);
        busy.join().unwrap();
        worst
    }

    /// A thread taking the lock back to back does not starve one that asks
    /// once: it gets its turn after the hold in progress.
    #[test]
    fn a_waiter_gets_its_turn_between_back_to_back_holds() {
        let lock: &'static FairLock = Box::leak(Box::new(FairLock::default()));
        let worst = holds_while_waiting(move || lock.lock());
        assert!(worst <= 2, "the other thread held it {worst} times meanwhile");
    }
}
