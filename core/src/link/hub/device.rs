//! The hub's view of one board: [`HubDevice`].
//!
//! The hub never talks USB itself. A device adapter (the next phase wraps the
//! core's paged `Transport`) implements [`HubDevice::control`], one vendor
//! control transfer with its status, and the trait's default
//! [`HubDevice::execute`] serves a tunnelled request on top of it: the
//! interface byte forced to 2, and a whole-blob `STORE.ALL_PARAMS` (0x0240)
//! moved as a chunked `STORE.ALL_PARAMS_CHUNK` (0x0241) session, since a
//! client sends the blob whole (spec 8.2) and the firmware ends a chunk
//! session if any other request lands between chunks. The router runs one
//! request at a time per device, and the session runs inside
//! [`HubDevice::exclusive`] so the adapter can also keep its own traffic out.
//!
//! Port of the macOS `HubDevice` / `USBHubDevice` and the Windows
//! `IHubDevice` / `UsbHubDevice` / `BulkRead`.

use std::sync::Arc;

use crate::link::frames::{CmdRequest, CmdResponse, Direction, SessionId};
use crate::link::messages::{DeviceInfo, DeviceProtocol, DeviceState, LinkKind};
use crate::link::status::LinkStatus;

/// The vendor interface every tunnelled request goes to (spec 8.2).
pub const VENDOR_INTERFACE: u16 = 2;

/// Paged command ids the hub itself uses or recognises.
pub mod cmd {
    pub const SYS_PROTOCOL_INFO: u16 = 0x0110;
    pub const SYS_LAST_RESULT: u16 = 0x0114;
    pub const SYS_PLATFORM: u16 = 0x0120;
    pub const SYS_SERIAL: u16 = 0x0121;
    pub const SYS_DEVICE_NAME: u16 = 0x0124;
    pub const SYS_ENTER_BOOTLOADER: u16 = 0x0130;
    pub const STORE_ALL_PARAMS: u16 = 0x0240;
    pub const STORE_ALL_PARAMS_CHUNK: u16 = 0x0241;
    pub const OUTPUT_LATENCY: u16 = 0x0420;
    pub const FX_SUBHARM_SOLO: u16 = 0x082B;
    pub const MEAS_LEVELS: u16 = 0x0910;
    pub const MEAS_RTA_CONFIG: u16 = 0x0920;
    pub const MEAS_RTA_BANDS: u16 = 0x0923;
    pub const MEAS_RTA_BINS: u16 = 0x0924;
    pub const MEAS_RTA_BANDS_ALL: u16 = 0x0926;
    pub const MEAS_RTA_START: u16 = 0x0928;
    pub const MEAS_RTA_STOP: u16 = 0x0929;
    pub const MEAS_RTA_RESET: u16 = 0x092A;
    pub const CS_BINDING: u16 = 0x0A23;
    pub const CS_SLOT_NAME: u16 = 0x0A21;
    /// The RADIO page (0x0D): a remote session may not SET it.
    pub const RADIO_PAGE: u8 = 0x0D;
}

/// `SYS.DEVICE_NAME` is a 32-byte field: 31 characters and a NUL.
pub const DEVICE_NAME_LEN: usize = 32;

/// The chunk size of a `STORE.ALL_PARAMS_CHUNK` session, under WinUSB's
/// 4 KB control cap as on Windows (three transfers at V38).
pub const BULK_CHUNK: usize = 2048;

/// The bulk blob header is 16 bytes; `payload_length` is the u16 at 6.
pub const BULK_HEADER_LEN: usize = 16;

/// The identity the hub publishes for one board (spec 7.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubDeviceInfo {
    pub serial: String,
    /// 0 RP2040, 1 RP2350.
    pub platform: u8,
    /// `major.minor.patch`, without the beta; `None` when the platform read
    /// never answered.
    pub firmware: Option<String>,
    /// Byte 6 of the platform reply; `None` when the reply is shorter.
    pub firmware_beta: Option<u8>,
    pub outputs: u8,
    pub inputs: Option<u8>,
    pub wire_version: Option<u8>,
    pub link: LinkKind,
    /// The board's own name: `None` when its firmware cannot store one,
    /// `Some("")` when it can but is unnamed.
    pub board_name: Option<String>,
    /// From `SYS.PROTOCOL_INFO`; `None` for a legacy board.
    pub protocol: Option<DeviceProtocol>,
}

impl HubDeviceInfo {
    pub fn new(serial: impl Into<String>) -> Self {
        HubDeviceInfo {
            serial: serial.into(),
            platform: 0,
            firmware: None,
            firmware_beta: None,
            outputs: 0,
            inputs: None,
            wire_version: None,
            link: LinkKind::Usb,
            board_name: None,
            protocol: None,
        }
    }

    /// Fills platform, firmware, beta and outputs from a platform reply.
    pub fn with_platform(mut self, reply: &[u8]) -> Self {
        if let Some(p) = PlatformReply::parse(reply) {
            self.platform = p.platform;
            self.firmware = Some(p.firmware());
            self.firmware_beta = p.beta;
            self.outputs = p.outputs;
        }
        self
    }

    /// The device object for `device.list` and the device events. A hub
    /// writes `locked_by` as an explicit null when nobody holds the lock.
    pub fn to_device_info(&self, handle: u8, name: &str, state: DeviceState, locked_by: Option<u16>) -> DeviceInfo {
        let mut d = DeviceInfo::new(handle as i64, self.serial.clone());
        d.name = Some(name.to_string());
        d.platform = Some(self.platform as i64);
        d.fw = self.firmware.clone();
        d.fw_beta = self.firmware_beta.map(i64::from);
        d.outputs = Some(self.outputs as i64);
        d.inputs = self.inputs.map(i64::from);
        d.protocol = self.protocol;
        d.wire_version = self.wire_version.map(i64::from);
        d.state = Some(state);
        d.link = Some(self.link.clone());
        d.locked_by = Some(locked_by.map(i64::from));
        d
    }
}

/// `SYS.PLATFORM` (7 bytes; legacy firmware sends 4 or 6): platform id,
/// major, packed minor/patch nibbles, output count, then full-width minor,
/// patch and beta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlatformReply {
    pub platform: u8,
    pub major: u8,
    pub minor: u8,
    pub patch: u8,
    pub outputs: u8,
    /// Present only in a 7-byte reply.
    pub beta: Option<u8>,
}

impl PlatformReply {
    pub fn parse(p: &[u8]) -> Option<Self> {
        if p.len() < 4 {
            return None;
        }
        let (minor, patch) = if p.len() >= 6 { (p[4], p[5]) } else { (p[2] >> 4, p[2] & 0x0F) };
        Some(PlatformReply { platform: p[0], major: p[1], minor, patch, outputs: p[3], beta: p.get(6).copied() })
    }

    pub fn firmware(&self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// A name field as stored: up to the first NUL, as ASCII (non-ASCII bytes
/// dropped). All zeros is the empty string, meaning unnamed.
pub fn decode_name_field(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    field[..end].iter().filter(|b| b.is_ascii()).map(|&b| b as char).collect()
}

/// Receives the board's notification packets (EP 0x83), verbatim.
pub type NotificationSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// One board as the hub drives it. Every method may be called from the
/// router's threads; `control` and `execute` block.
pub trait HubDevice: Send + Sync {
    fn info(&self) -> HubDeviceInfo;

    /// Bumps when the underlying connection is replaced, so a result computed
    /// for one attachment is not attributed to the next.
    fn generation(&self) -> u64;

    fn is_connected(&self) -> bool;

    /// One vendor control transfer to interface 2 (`w_index` low byte is
    /// already 2). A GET answers at most `w_length` bytes; a SET answers no
    /// payload. A refusal answers its status: over USB, after a STALL, the
    /// code from `SYS.LAST_RESULT` when it matches the request, else ERROR
    /// (spec 9.1); a disconnect is NO_DEVICE; a transfer timeout TIMEOUT.
    fn control(&self, request: &CmdRequest) -> CmdResponse;

    /// Runs `f` with exclusive use of the link, so nothing (the adapter's own
    /// traffic included) reaches the device in between. The default runs it.
    fn exclusive(&self, f: &mut dyn FnMut()) {
        f()
    }

    /// Serves one tunnelled request. The default forces the interface byte
    /// and moves a whole-blob `STORE.ALL_PARAMS` in chunks; see the module
    /// documentation.
    fn execute(&self, request: &CmdRequest) -> CmdResponse {
        execute_paged(self, request)
    }

    /// [`HubDevice::execute`] on behalf of `session`. A device that
    /// attributes its own notifications records the session as the writer
    /// of a SET; the default ignores it.
    fn execute_as(&self, request: &CmdRequest, _session: SessionId) -> CmdResponse {
        self.execute(request)
    }

    /// A periodic display GET: over a wireless link sent once, or answered
    /// from pushed telemetry. The default runs it like any command.
    fn execute_poll_as(&self, request: &CmdRequest, session: SessionId) -> CmdResponse {
        self.execute_as(request, session)
    }

    /// True when the device works out who caused each notification itself
    /// and hands the hub every packet with its origin
    /// (`LinkHub::ingest_attributed`), so the router keeps no writer queue.
    fn attributes_writes(&self) -> bool {
        false
    }

    /// Where to send notification packets; `None` stops them. The hub sets
    /// this at attach. A device that reports notifications some other way
    /// leaves the default and its owner calls `LinkHub::ingest`.
    fn set_notification_sink(&self, _sink: Option<NotificationSink>) {}
}

/// Whether a request names the whole blob, `STORE.ALL_PARAMS` (command and
/// page; the interface byte is the client's).
pub fn is_whole_blob(request: &CmdRequest) -> bool {
    request.command_id() == cmd::STORE_ALL_PARAMS
}

/// The default [`HubDevice::execute`].
pub fn execute_paged<D: HubDevice + ?Sized>(device: &D, request: &CmdRequest) -> CmdResponse {
    let tag = request.tag;
    if !device.is_connected() {
        return CmdResponse { tag, status: LinkStatus::NO_DEVICE, payload: vec![] };
    }
    // A client names its own machine's interface in wIndex (the macOS
    // Console sends 0); this hub always reaches the vendor interface.
    let mut req = request.clone();
    req.w_index = (req.w_index & 0xFF00) | VENDOR_INTERFACE;

    if is_whole_blob(&req) {
        let mut out = CmdResponse { tag, status: LinkStatus::ERROR, payload: vec![] };
        match req.direction {
            Direction::Get => {
                let limit = req.w_length as usize;
                device.exclusive(&mut || {
                    out = match read_bulk_chunked(|offset, len| chunk_get(device, offset, len)) {
                        Ok(mut blob) => {
                            // The device answers at most what was asked for.
                            blob.truncate(limit);
                            CmdResponse { tag, status: LinkStatus::OK, payload: blob }
                        }
                        Err(status) => CmdResponse { tag, status, payload: vec![] },
                    };
                });
            }
            Direction::Set => {
                let blob = req.payload.clone();
                device.exclusive(&mut || {
                    let status = write_bulk_chunked(&blob, |offset, chunk| chunk_set(device, offset, chunk));
                    out = CmdResponse { tag, status, payload: vec![] };
                });
            }
        }
        if out.status != LinkStatus::OK && !device.is_connected() {
            out.status = LinkStatus::NO_DEVICE;
        }
        return out;
    }

    let mut response = device.control(&req);
    response.tag = tag;
    if response.status != LinkStatus::OK || req.direction == Direction::Set {
        response.payload.clear();
    }
    response
}

fn chunk_request(direction: Direction, offset: u16, len: u16, payload: Vec<u8>) -> CmdRequest {
    CmdRequest::for_command(0, 0, cmd::STORE_ALL_PARAMS_CHUNK, direction, offset, len, payload)
}

fn chunk_get<D: HubDevice + ?Sized>(device: &D, offset: u16, len: usize) -> Result<Vec<u8>, LinkStatus> {
    let r = device.control(&chunk_request(Direction::Get, offset, len as u16, vec![]));
    if r.status != LinkStatus::OK {
        return Err(r.status);
    }
    Ok(r.payload)
}

fn chunk_set<D: HubDevice + ?Sized>(device: &D, offset: u16, chunk: &[u8]) -> LinkStatus {
    device.control(&chunk_request(Direction::Set, offset, chunk.len() as u16, chunk.to_vec())).status
}

/// The chunked read (Windows `BulkRead.Chunked`): the GET at offset 0 opens
/// the session and carries the header, whose `payload_length` (u16 at 6) is
/// the authoritative size; the rest follows in order. A refused chunk ends
/// the session and its status is the result (Windows answers a generic
/// ERROR); a short or empty one is ERROR.
pub fn read_bulk_chunked(mut read: impl FnMut(u16, usize) -> Result<Vec<u8>, LinkStatus>) -> Result<Vec<u8>, LinkStatus> {
    let first = read(0, BULK_CHUNK)?;
    if first.len() < BULK_HEADER_LEN {
        return Err(LinkStatus::ERROR);
    }
    let total = u16::from_le_bytes([first[6], first[7]]) as usize;
    if total < BULK_HEADER_LEN {
        return Err(LinkStatus::ERROR);
    }
    let mut buffer = Vec::with_capacity(total);
    buffer.extend_from_slice(&first[..first.len().min(total)]);
    while buffer.len() < total {
        let want = BULK_CHUNK.min(total - buffer.len());
        let chunk = read(buffer.len() as u16, want)?;
        if chunk.is_empty() {
            return Err(LinkStatus::ERROR);
        }
        let n = chunk.len().min(total - buffer.len());
        buffer.extend_from_slice(&chunk[..n]);
    }
    Ok(buffer)
}

/// The chunked write (Windows `BulkRead.WriteChunked`): sequential chunk SETs
/// from offset 0; the first refusal ends the session and is the result.
pub fn write_bulk_chunked(blob: &[u8], mut write: impl FnMut(u16, &[u8]) -> LinkStatus) -> LinkStatus {
    if blob.is_empty() || blob.len() > u16::MAX as usize {
        return LinkStatus::ERROR;
    }
    for (i, chunk) in blob.chunks(BULK_CHUNK).enumerate() {
        let status = write((i * BULK_CHUNK) as u16, chunk);
        if status != LinkStatus::OK {
            return status;
        }
    }
    LinkStatus::OK
}

/// A scriptable device for the hub's tests.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    type Handler = Box<dyn Fn(&CmdRequest) -> Option<CmdResponse> + Send + Sync>;

    /// Answers GETs from a table (zeros of the asked length otherwise) and
    /// OKs SETs; emulates the firmware's chunk session over a stored blob;
    /// records every control transfer; can be gated, slowed or unplugged.
    pub struct FakeHubDevice {
        info: Mutex<HubDeviceInfo>,
        generation: AtomicU64,
        connected: AtomicBool,
        pub log: Mutex<Vec<CmdRequest>>,
        gets: Mutex<HashMap<u16, Vec<u8>>>,
        refusals: Mutex<HashMap<(u16, Direction), LinkStatus>>,
        handler: Mutex<Option<Handler>>,
        blob: Mutex<Vec<u8>>,
        /// The open chunk session: next expected offset, or none.
        chunk_session: Mutex<Option<usize>>,
        written: Mutex<Vec<u8>>,
        delay: Mutex<Duration>,
        gate: (Mutex<bool>, Condvar),
        sink: Mutex<Option<NotificationSink>>,
    }

    impl FakeHubDevice {
        pub fn new(serial: &str) -> Arc<Self> {
            let mut info = HubDeviceInfo::new(serial).with_platform(&[1, 1, 0x17, 9, 1, 7, 0]);
            info.board_name = Some(String::new());
            info.protocol = Some(DeviceProtocol { major: 1, minor: 0 });
            Arc::new(FakeHubDevice {
                info: Mutex::new(info),
                generation: AtomicU64::new(1),
                connected: AtomicBool::new(true),
                log: Mutex::new(vec![]),
                gets: Mutex::new(HashMap::new()),
                refusals: Mutex::new(HashMap::new()),
                handler: Mutex::new(None),
                blob: Mutex::new(Self::blob(32, 6136)),
                chunk_session: Mutex::new(None),
                written: Mutex::new(vec![]),
                delay: Mutex::new(Duration::ZERO),
                gate: (Mutex::new(true), Condvar::new()),
                sink: Mutex::new(None),
            })
        }

        /// A blob with a valid header: version, length; the rest a pattern.
        pub fn blob(version: u8, len: usize) -> Vec<u8> {
            let mut b: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            b[0] = version;
            b[6..8].copy_from_slice(&(len as u16).to_le_bytes());
            b
        }

        pub fn set_info(&self, f: impl FnOnce(&mut HubDeviceInfo)) {
            f(&mut self.info.lock().unwrap());
        }
        pub fn set_get(&self, id: u16, payload: Vec<u8>) {
            self.gets.lock().unwrap().insert(id, payload);
        }
        pub fn refuse(&self, id: u16, direction: Direction, status: LinkStatus) {
            self.refusals.lock().unwrap().insert((id, direction), status);
        }
        pub fn clear_refusals(&self) {
            self.refusals.lock().unwrap().clear();
        }
        /// A custom answer; `None` falls through to the defaults.
        pub fn set_handler(&self, h: impl Fn(&CmdRequest) -> Option<CmdResponse> + Send + Sync + 'static) {
            *self.handler.lock().unwrap() = Some(Box::new(h));
        }
        pub fn set_blob(&self, blob: Vec<u8>) {
            *self.blob.lock().unwrap() = blob;
        }
        pub fn written_blob(&self) -> Vec<u8> {
            self.written.lock().unwrap().clone()
        }
        pub fn set_delay(&self, d: Duration) {
            *self.delay.lock().unwrap() = d;
        }
        pub fn set_connected(&self, c: bool) {
            self.connected.store(c, Ordering::SeqCst);
        }
        pub fn bump_generation(&self) {
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
        /// Holds every control transfer until `open_gate`.
        pub fn close_gate(&self) {
            *self.gate.0.lock().unwrap() = false;
        }
        pub fn open_gate(&self) {
            *self.gate.0.lock().unwrap() = true;
            self.gate.1.notify_all();
        }
        pub fn requests(&self) -> Vec<CmdRequest> {
            self.log.lock().unwrap().clone()
        }
        pub fn command_ids(&self) -> Vec<u16> {
            self.requests().iter().map(|r| r.command_id()).collect()
        }
        pub fn clear_log(&self) {
            self.log.lock().unwrap().clear();
        }
        /// Sends a packet to whoever set the sink (the hub).
        pub fn notify(&self, packet: &[u8]) {
            let sink = self.sink.lock().unwrap().clone();
            if let Some(s) = sink {
                s(packet);
            }
        }
        pub fn has_sink(&self) -> bool {
            self.sink.lock().unwrap().is_some()
        }

        fn chunk(&self, r: &CmdRequest) -> CmdResponse {
            let offset = r.w_value as usize;
            let mut session = self.chunk_session.lock().unwrap();
            let ok = |payload| CmdResponse { tag: r.tag, status: LinkStatus::OK, payload };
            let refuse = |status| CmdResponse { tag: r.tag, status, payload: vec![] };
            match r.direction {
                Direction::Get => {
                    let blob = self.blob.lock().unwrap();
                    if offset != 0 && *session != Some(offset) {
                        *session = None;
                        return refuse(LinkStatus::VC_STATE);
                    }
                    let end = (offset + r.w_length as usize).min(blob.len());
                    let out = blob[offset.min(end)..end].to_vec();
                    *session = if end < blob.len() { Some(end) } else { None };
                    ok(out)
                }
                Direction::Set => {
                    let mut written = self.written.lock().unwrap();
                    if offset == 0 {
                        written.clear();
                    } else if *session != Some(offset) {
                        *session = None;
                        return refuse(LinkStatus::VC_STATE);
                    }
                    written.extend_from_slice(&r.payload);
                    *session = Some(offset + r.payload.len());
                    ok(vec![])
                }
            }
        }
    }

    impl HubDevice for FakeHubDevice {
        fn info(&self) -> HubDeviceInfo {
            self.info.lock().unwrap().clone()
        }
        fn generation(&self) -> u64 {
            self.generation.load(Ordering::SeqCst)
        }
        fn is_connected(&self) -> bool {
            self.connected.load(Ordering::SeqCst)
        }
        fn control(&self, r: &CmdRequest) -> CmdResponse {
            {
                let (lock, cv) = &self.gate;
                let mut open = lock.lock().unwrap();
                while !*open {
                    open = cv.wait(open).unwrap();
                }
            }
            let delay = *self.delay.lock().unwrap();
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            self.log.lock().unwrap().push(r.clone());
            let id = r.command_id();
            if id != cmd::STORE_ALL_PARAMS_CHUNK {
                // Any other request ends a chunk session (commands.md 19.2).
                *self.chunk_session.lock().unwrap() = None;
            }
            if let Some(h) = self.handler.lock().unwrap().as_ref() {
                if let Some(resp) = h(r) {
                    return resp;
                }
            }
            if !self.is_connected() {
                return CmdResponse { tag: r.tag, status: LinkStatus::NO_DEVICE, payload: vec![] };
            }
            if let Some(&status) = self.refusals.lock().unwrap().get(&(id, r.direction)) {
                return CmdResponse { tag: r.tag, status, payload: vec![] };
            }
            if id == cmd::STORE_ALL_PARAMS_CHUNK {
                return self.chunk(r);
            }
            match r.direction {
                Direction::Set => CmdResponse { tag: r.tag, status: LinkStatus::OK, payload: vec![] },
                Direction::Get => {
                    let mut payload =
                        self.gets.lock().unwrap().get(&id).cloned().unwrap_or_else(|| vec![0; r.w_length as usize]);
                    payload.truncate(r.w_length as usize);
                    CmdResponse { tag: r.tag, status: LinkStatus::OK, payload }
                }
            }
        }
        fn set_notification_sink(&self, sink: Option<NotificationSink>) {
            *self.sink.lock().unwrap() = sink;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeHubDevice;
    use super::*;

    #[test]
    fn platform_replies_parse_in_every_length() {
        let p = PlatformReply::parse(&[1, 1, 0x16, 9, 1, 6, 5]).unwrap();
        assert_eq!((p.platform, p.firmware(), p.outputs, p.beta), (1, "1.1.6".to_string(), 9, Some(5)));
        let legacy = PlatformReply::parse(&[0, 1, 0x15, 4]).unwrap();
        assert_eq!((legacy.firmware(), legacy.beta), ("1.1.5".to_string(), None));
        let six = PlatformReply::parse(&[0, 1, 0x16, 4, 1, 6]).unwrap();
        assert_eq!((six.firmware(), six.beta), ("1.1.6".to_string(), None));
        assert!(PlatformReply::parse(&[1, 1, 0]).is_none());
    }

    /// A macOS client sends wIndex low byte 0 (its audio interface); the hub
    /// always reaches the vendor interface (C-link 6.3, Windows LocalIndex).
    #[test]
    fn the_interface_byte_is_forced_to_2() {
        let d = FakeHubDevice::new("S");
        let r = d.execute(&CmdRequest::get(5, 0, 0x10, 0, 0x0900, 41));
        assert_eq!(r.tag, 5);
        assert_eq!(d.requests()[0].w_index, 0x0902);
        d.execute(&CmdRequest::set(6, 0, 0x50, 0, 0x05FF, vec![0; 4]));
        assert_eq!(d.requests()[1].w_index, 0x0502);
    }

    #[test]
    fn a_whole_blob_get_is_a_chunked_session() {
        let d = FakeHubDevice::new("S");
        let blob = FakeHubDevice::blob(38, 5920);
        d.set_blob(blob.clone());
        let r = d.execute(&CmdRequest::for_command(1, 0, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 0xFFFF, vec![]));
        assert_eq!(r.status, LinkStatus::OK);
        assert_eq!(r.payload, blob);
        let offsets: Vec<u16> = d.requests().iter().map(|r| r.w_value).collect();
        assert_eq!(offsets, vec![0, 2048, 4096]);
        assert!(d.requests().iter().all(|r| r.command_id() == cmd::STORE_ALL_PARAMS_CHUNK && r.w_index == 0x0202));
        // The device answers at most what was asked for.
        let r = d.execute(&CmdRequest::for_command(1, 0, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 100, vec![]));
        assert_eq!(r.payload, blob[..100]);
    }

    #[test]
    fn a_whole_blob_set_is_sequential_chunks() {
        let d = FakeHubDevice::new("S");
        let blob = FakeHubDevice::blob(38, 5920);
        let r = d.execute(&CmdRequest::for_command(1, 0, cmd::STORE_ALL_PARAMS, Direction::Set, 0, 0, blob.clone()));
        assert_eq!(r.status, LinkStatus::OK);
        assert_eq!(d.written_blob(), blob);
        let sizes: Vec<(u16, usize)> = d.requests().iter().map(|r| (r.w_value, r.payload.len())).collect();
        assert_eq!(sizes, vec![(0, 2048), (2048, 2048), (4096, 1824)]);
    }

    /// A refused chunk ends the session; its status is forwarded.
    #[test]
    fn a_refused_chunk_forwards_its_status_and_stops() {
        let d = FakeHubDevice::new("S");
        d.set_handler(|r| {
            (r.command_id() == cmd::STORE_ALL_PARAMS_CHUNK && r.w_value == 2048)
                .then(|| CmdResponse { tag: r.tag, status: LinkStatus::BULK_LOCKED, payload: vec![] })
        });
        let r = d.execute(&CmdRequest::for_command(1, 0, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 0xFFFF, vec![]));
        assert_eq!(r.status, LinkStatus::BULK_LOCKED);
        assert!(r.payload.is_empty());
        assert_eq!(d.requests().len(), 2);
        d.clear_log();
        let w = d.execute(&CmdRequest::for_command(1, 0, cmd::STORE_ALL_PARAMS, Direction::Set, 0, 0, vec![1; 5000]));
        assert_eq!(w.status, LinkStatus::BULK_LOCKED);
        assert_eq!(d.requests().len(), 2);
    }

    #[test]
    fn a_short_header_or_bad_length_is_an_error() {
        assert_eq!(read_bulk_chunked(|_, _| Ok(vec![32; 8])), Err(LinkStatus::ERROR));
        let mut h = vec![0u8; 16];
        h[6] = 4;
        assert_eq!(read_bulk_chunked(|_, _| Ok(h.clone())), Err(LinkStatus::ERROR));
        // An empty later chunk aborts.
        let mut first = vec![0u8; 16];
        first[6..8].copy_from_slice(&100u16.to_le_bytes());
        let mut calls = 0;
        let r = read_bulk_chunked(|_, _| {
            calls += 1;
            Ok(if calls == 1 { first.clone() } else { vec![] })
        });
        assert_eq!(r, Err(LinkStatus::ERROR));
        assert_eq!(write_bulk_chunked(&[], |_, _| LinkStatus::OK), LinkStatus::ERROR);
    }

    #[test]
    fn an_unplugged_device_answers_no_device() {
        let d = FakeHubDevice::new("S");
        d.set_connected(false);
        let r = d.execute(&CmdRequest::get(3, 0, 0x10, 0, 0x0902, 41));
        assert_eq!(r.status, LinkStatus::NO_DEVICE);
        assert!(d.requests().is_empty());
    }

    #[test]
    fn device_info_writes_locked_by_null() {
        let info = HubDeviceInfo::new("0123456789ABCDEF").with_platform(&[1, 1, 0x17, 9, 1, 7, 0]);
        let d = info.to_device_info(0, "Bench", DeviceState::Online, None);
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["locked_by"], serde_json::Value::Null);
        assert_eq!(v["fw"], "1.1.7");
        assert_eq!(v["fw_beta"], 0);
        assert_eq!(v["outputs"], 9);
        assert!(v.get("inputs").is_none());
    }
}
