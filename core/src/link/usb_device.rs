//! The hub's adapter over the core's [`Transport`]: one USB board as a
//! [`HubDevice`], its identity probe, and the binder that attaches it to the
//! hub as connections come and go.
//!
//! Port of the macOS `USBHubDevice` (control, `readInfo`, `readLegacyInfo`)
//! and `LinkHub.usbConnectionChanged` / `usbDidConnect`.
//!
//! - [`HubDevice::control`] is one vendor transfer through the transport's
//!   protocol gate. A STALL already comes back as the code `SYS.LAST_RESULT`
//!   gave (read under the transport's device lock), a disconnect as
//!   NO_DEVICE and a transfer timeout as TIMEOUT.
//! - A whole-blob `STORE.ALL_PARAMS` runs as the transport's own chunk
//!   session ([`Transport::read_bulk`] / [`Transport::write_bulk`]), which
//!   holds the transport's device lock for every chunk, so neither the local
//!   UI nor anything else lands between chunks (what
//!   [`HubDevice::exclusive`] promises).
//! - [`HubDevice::generation`] is the transport generation the device was
//!   bound to; a re-open is a new generation, and the bound device reports
//!   itself disconnected from then on.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use super::frames::{CmdRequest, CmdResponse, Direction};
use super::hub::device::{
    cmd, decode_name_field, execute_paged, is_whole_blob, HubDevice, HubDeviceInfo, NotificationSink, PlatformReply,
    BULK_HEADER_LEN, DEVICE_NAME_LEN, VENDOR_INTERFACE,
};
use super::frames::SessionId;
use super::hub::{LinkHub, LocalAdmission};
use super::messages::DeviceProtocol;
use super::status::LinkStatus;
use crate::transport::{self as tp, LinkTap, ProtocolState, Transport, VcStatus};

/// The old 1.1.6 GET_PLATFORM opcode, the one read a legacy board takes.
const LEGACY_GET_PLATFORM: u8 = 0x7F;

/// Pauses before each identity probe, the first immediate: about 2.5 s in
/// all, for a board still booting after re-enumeration (macOS
/// `identityRetryDelays`).
pub const IDENTITY_RETRY_DELAYS_MS: [u64; 6] = [0, 100, 200, 400, 800, 1000];

fn status_of(s: VcStatus) -> LinkStatus {
    LinkStatus(s as u8)
}

/// The transport's form of a tunnelled request.
fn to_transport(r: &CmdRequest) -> tp::CmdRequest {
    match r.direction {
        Direction::Get => tp::CmdRequest {
            dir: tp::Dir::Get,
            b_request: r.b_request,
            w_value: r.w_value,
            w_index: r.w_index,
            payload: Vec::new(),
            w_length: r.w_length,
        },
        Direction::Set => tp::CmdRequest {
            dir: tp::Dir::Set,
            b_request: r.b_request,
            w_value: r.w_value,
            w_index: r.w_index,
            payload: r.payload.clone(),
            w_length: r.payload.len() as u16,
        },
    }
}

/// A GET of one paged command, as the identity probe sends it.
fn paged_get(id: u16, len: u16) -> tp::CmdRequest {
    tp::CmdRequest {
        dir: tp::Dir::Get,
        b_request: (id & 0xFF) as u8,
        w_value: 0,
        w_index: (id & 0xFF00) | VENDOR_INTERFACE,
        payload: Vec::new(),
        w_length: len,
    }
}

/// One board over the core's transport.
pub struct TransportHubDevice {
    transport: Arc<dyn Transport>,
    info: HubDeviceInfo,
    generation: u64,
    sink: Mutex<Option<NotificationSink>>,
}

impl TransportHubDevice {
    /// Binds to the transport's current connection.
    pub fn new(transport: Arc<dyn Transport>, info: HubDeviceInfo) -> Arc<Self> {
        let generation = transport.generation();
        Arc::new(TransportHubDevice { transport, info, generation, sink: Mutex::new(None) })
    }

    /// One notification packet from the board (the owner of the transport's
    /// notification reader calls this); goes to the hub while attached.
    pub fn deliver_notification(&self, packet: &[u8]) {
        let sink = self.sink.lock().unwrap().clone();
        if let Some(sink) = sink {
            sink(packet);
        }
    }

    fn response(&self, tag: u16, status: LinkStatus) -> CmdResponse {
        // A failure on a connection that has gone is the disconnect.
        let status = if status != LinkStatus::OK && !self.is_connected() { LinkStatus::NO_DEVICE } else { status };
        CmdResponse { tag, status, payload: vec![] }
    }

    fn whole_blob(&self, request: &CmdRequest, session: SessionId) -> CmdResponse {
        let tag = request.tag;
        match request.direction {
            Direction::Get => {
                // The header's payload_length (u16 at 6) is the size; a read
                // at offset 0 restarts the firmware's session, so reading the
                // header first and then the whole image is two clean
                // sessions, each under the transport's device lock.
                let header = match self.transport.read_bulk_as(BULK_HEADER_LEN, session) {
                    Ok(h) if h.len() >= BULK_HEADER_LEN => h,
                    Ok(_) => return self.response(tag, LinkStatus::ERROR),
                    Err(s) => return self.response(tag, status_of(s)),
                };
                let total = u16::from_le_bytes([header[6], header[7]]) as usize;
                if total < BULK_HEADER_LEN {
                    return self.response(tag, LinkStatus::ERROR);
                }
                match self.transport.read_bulk_as(total, session) {
                    Ok(mut blob) if blob.len() >= total => {
                        blob.truncate(total);
                        // The device answers at most what was asked for.
                        blob.truncate(request.w_length as usize);
                        CmdResponse { tag, status: LinkStatus::OK, payload: blob }
                    }
                    Ok(_) => self.response(tag, LinkStatus::ERROR),
                    Err(s) => self.response(tag, status_of(s)),
                }
            }
            Direction::Set => {
                if request.payload.is_empty() || request.payload.len() > u16::MAX as usize {
                    return self.response(tag, LinkStatus::ERROR);
                }
                match self.transport.write_bulk_as(&request.payload, session) {
                    VcStatus::Ok => CmdResponse { tag, status: LinkStatus::OK, payload: vec![] },
                    s => self.response(tag, status_of(s)),
                }
            }
        }
    }
}

impl HubDevice for TransportHubDevice {
    fn info(&self) -> HubDeviceInfo {
        self.info.clone()
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn is_connected(&self) -> bool {
        self.transport.is_connected() && self.transport.generation() == self.generation
    }

    fn control(&self, request: &CmdRequest) -> CmdResponse {
        self.control_as(request, crate::link::hub::router::session_ids::INTERNAL)
    }

    fn execute(&self, request: &CmdRequest) -> CmdResponse {
        self.execute_as(request, crate::link::hub::router::session_ids::INTERNAL)
    }

    /// A hub session's request: the transport records the session as the
    /// writer of a SET, so its notification carries it as the origin.
    fn execute_as(&self, request: &CmdRequest, session: SessionId) -> CmdResponse {
        if is_whole_blob(request) && self.is_connected() {
            return self.whole_blob(request, session);
        }
        let as_session = SessionBound { device: self, session };
        execute_paged(&as_session, request)
    }

    fn attributes_writes(&self) -> bool {
        self.transport.attributes_writes()
    }

    fn set_notification_sink(&self, sink: Option<NotificationSink>) {
        *self.sink.lock().unwrap() = sink;
    }
}

/// The device as one session sees it: `execute_paged` calls `control`.
struct SessionBound<'a> {
    device: &'a TransportHubDevice,
    session: SessionId,
}

impl HubDevice for SessionBound<'_> {
    fn info(&self) -> HubDeviceInfo {
        self.device.info()
    }
    fn generation(&self) -> u64 {
        self.device.generation
    }
    fn is_connected(&self) -> bool {
        self.device.is_connected()
    }
    fn control(&self, request: &CmdRequest) -> CmdResponse {
        self.device.control_as(request, self.session)
    }
}

impl TransportHubDevice {
    fn control_as(&self, request: &CmdRequest, session: SessionId) -> CmdResponse {
        let tag = request.tag;
        if !self.is_connected() {
            return CmdResponse { tag, status: LinkStatus::NO_DEVICE, payload: vec![] };
        }
        match self.transport.exec_as(&to_transport(request), session) {
            Ok(mut data) => {
                match request.direction {
                    Direction::Get => data.truncate(request.w_length as usize),
                    Direction::Set => data.clear(),
                }
                CmdResponse { tag, status: LinkStatus::OK, payload: data }
            }
            Err(s) => self.response(tag, status_of(s)),
        }
    }
}

/// The hub's side of a shared USB board ([`LinkTap`]): the board's
/// notifications with their origin, and the hub's lock and analyser
/// arbitration over the local UI's direct commands.
struct HubTap {
    hub: Weak<LinkHub>,
}

impl LinkTap for HubTap {
    fn notification(&self, packet: &[u8], origin: SessionId) {
        if let Some(h) = self.hub.upgrade() {
            h.ingest_attributed(packet, origin);
        }
    }

    fn admit_local(&self, req: &tp::CmdRequest) -> LocalAdmission {
        let Some(h) = self.hub.upgrade() else { return LocalAdmission::Run };
        h.admit_local(&from_transport(req))
    }

    fn acquire_local_lock(&self, timeout: Duration) -> bool {
        self.hub.upgrade().is_none_or(|h| h.acquire_local_lock(timeout))
    }

    fn release_local_lock(&self) {
        if let Some(h) = self.hub.upgrade() {
            h.release_local_lock();
        }
    }
}

/// The tunnelled form of a transport request (for the router's checks).
fn from_transport(r: &tp::CmdRequest) -> CmdRequest {
    let direction = match r.dir {
        tp::Dir::Get => Direction::Get,
        tp::Dir::Set => Direction::Set,
    };
    let id = r.id();
    CmdRequest::for_command(0, 0, id, direction, r.w_value, r.w_length, r.payload.clone())
}

// ═══════════════════════════════════════════════════════════════════
// Identity (macOS USBHubDevice.readInfo / readLegacyInfo)
// ═══════════════════════════════════════════════════════════════════

/// What one identity probe found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Identity {
    /// A paged board, ready to attach.
    Paged(HubDeviceInfo),
    /// A pre-1.1.7 board: listed for clients, never attached.
    Legacy(HubDeviceInfo),
    /// A paged major this Console does not drive: neither.
    Unattachable,
    /// Not answering yet (still booting): probe again.
    NotReady,
}

/// Reads a board's identity. The protocol probe runs first (the transport
/// re-probes a board it has not classified), then `SYS.SERIAL` (16),
/// `SYS.PLATFORM` (7) and `SYS.DEVICE_NAME` (32, two tries).
pub fn read_identity(transport: &dyn Transport, serial_fallback: &str) -> Identity {
    match transport.reprobe() {
        ProtocolState::Paged { major, minor } => {
            let serial = transport.exec(&paged_get(cmd::SYS_SERIAL, 16)).ok();
            let Ok(platform) = transport.exec(&paged_get(cmd::SYS_PLATFORM, 7)) else {
                return Identity::NotReady;
            };
            let read_name = || transport.exec(&paged_get(cmd::SYS_DEVICE_NAME, DEVICE_NAME_LEN as u16)).ok();
            match identity_from(serial_fallback, serial.as_deref(), &platform, read_name) {
                Some(mut info) => {
                    info.protocol = Some(DeviceProtocol { major: major as u32, minor: minor as u32 });
                    Identity::Paged(info)
                }
                None => Identity::NotReady,
            }
        }
        ProtocolState::Legacy(_) => {
            let request = tp::CmdRequest::legacy_get(LEGACY_GET_PLATFORM, 7);
            match transport.exec(&request) {
                Ok(platform) => match identity_from(serial_fallback, None, &platform, || None) {
                    Some(info) => Identity::Legacy(info),
                    None => Identity::Unattachable,
                },
                Err(_) => Identity::Unattachable,
            }
        }
        ProtocolState::Unsupported { .. } => Identity::Unattachable,
        ProtocolState::Unknown => Identity::NotReady,
    }
}

/// `SYS.PLATFORM` keeps the old GET_PLATFORM layout, so both generations
/// share one decoder. A STALL or a short name reply (older firmware) means
/// no board name; one retry, so a transient miss does not treat a capable
/// board as old. fw_beta only from a 7-byte reply.
fn identity_from(
    serial_fallback: &str,
    serial: Option<&[u8]>,
    platform: &[u8],
    mut read_name: impl FnMut() -> Option<Vec<u8>>,
) -> Option<HubDeviceInfo> {
    let serial = serial
        .map(|s| {
            let end = s.iter().position(|&b| b == 0).unwrap_or(s.len());
            String::from_utf8_lossy(&s[..end]).into_owned()
        })
        .filter(|s| !s.is_empty() && s.is_ascii())
        .unwrap_or_else(|| serial_fallback.to_string());
    PlatformReply::parse(platform)?;
    let mut info = HubDeviceInfo::new(serial).with_platform(platform);
    for _ in 0..2 {
        if let Some(n) = read_name() {
            if n.len() == DEVICE_NAME_LEN {
                info.board_name = Some(decode_name_field(&n));
                break;
            }
        }
    }
    Some(info)
}

// ═══════════════════════════════════════════════════════════════════
// Binding the USB connection to the hub
// ═══════════════════════════════════════════════════════════════════

/// Follows the core's USB connection for a hub: probes each new connection
/// (with backoff) and attaches it, lists a legacy board, detaches on loss.
pub struct UsbBinder {
    hub: Weak<LinkHub>,
    state: Arc<Mutex<BinderState>>,
    epoch: Arc<AtomicU64>,
    delays: Vec<Duration>,
}

#[derive(Default)]
struct BinderState {
    generation: Option<u64>,
    device: Option<Arc<TransportHubDevice>>,
    /// The transport given the hub's tap, to take it back from.
    tapped: Option<Arc<dyn Transport>>,
}

impl BinderState {
    fn untap(&mut self) {
        if let Some(t) = self.tapped.take() {
            t.set_link_tap(None);
        }
    }
}

impl UsbBinder {
    pub fn new(hub: &Arc<LinkHub>) -> Self {
        Self::with_delays(hub, IDENTITY_RETRY_DELAYS_MS.iter().map(|&ms| Duration::from_millis(ms)).collect())
    }

    pub fn with_delays(hub: &Arc<LinkHub>, delays: Vec<Duration>) -> Self {
        UsbBinder {
            hub: Arc::downgrade(hub),
            state: Arc::new(Mutex::new(BinderState::default())),
            epoch: Arc::new(AtomicU64::new(0)),
            delays,
        }
    }

    /// The core's connection changed: `Some` is the open transport (a switch
    /// between boards is a new generation with no `None` between), `None`
    /// that it closed. The same open twice is a no-op.
    pub fn connection_changed(&self, transport: Option<Arc<dyn Transport>>, serial_fallback: &str) {
        let Some(hub) = self.hub.upgrade() else { return };
        match transport {
            Some(t) if t.is_connected() => {
                let generation = t.generation();
                {
                    let mut st = self.state.lock().unwrap();
                    if st.generation == Some(generation) {
                        return;
                    }
                    st.generation = Some(generation);
                    st.device = None;
                    st.untap();
                }
                let epoch = self.epoch.fetch_add(1, Ordering::SeqCst) + 1;
                hub.detach_device();
                hub.unlist_legacy();
                self.probe(t, serial_fallback.to_string(), epoch);
            }
            _ => {
                let had = {
                    let mut st = self.state.lock().unwrap();
                    st.device = None;
                    st.untap();
                    st.generation.take().is_some()
                };
                self.epoch.fetch_add(1, Ordering::SeqCst);
                if had {
                    hub.unlist_legacy();
                    hub.detach_device();
                }
            }
        }
    }

    /// One notification packet from the USB board, for a transport that
    /// does not hand them to the hub itself ([`Transport::attributes_writes`]).
    pub fn ingest(&self, packet: &[u8]) {
        let device = self.state.lock().unwrap().device.clone();
        if let Some(d) = device {
            if !d.attributes_writes() {
                d.deliver_notification(packet);
            }
        }
    }

    /// The attached USB device, if any.
    pub fn device(&self) -> Option<Arc<TransportHubDevice>> {
        self.state.lock().unwrap().device.clone()
    }

    fn probe(&self, transport: Arc<dyn Transport>, fallback: String, epoch: u64) {
        let hub = self.hub.clone();
        let state = Arc::clone(&self.state);
        let current = Arc::clone(&self.epoch);
        let delays = self.delays.clone();
        let spawned = std::thread::Builder::new().name("dspi-link-usb-probe".into()).spawn(move || {
            let live = || current.load(Ordering::SeqCst) == epoch && transport.is_connected();
            for delay in delays {
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                if !live() {
                    return;
                }
                let Some(h) = hub.upgrade() else { return };
                match read_identity(transport.as_ref(), &fallback) {
                    Identity::Paged(info) => {
                        let device = TransportHubDevice::new(Arc::clone(&transport), info);
                        let mut st = state.lock().unwrap();
                        if !live() {
                            return;
                        }
                        st.device = Some(Arc::clone(&device));
                        drop(st);
                        h.attach_device(device);
                        // From here the board's notifications reach the hub
                        // with their origin, and the hub checks the local
                        // UI's commands.
                        if transport.attributes_writes() {
                            let mut st = state.lock().unwrap();
                            if live() {
                                transport.set_link_tap(Some(Arc::new(HubTap { hub: hub.clone() })));
                                st.tapped = Some(Arc::clone(&transport));
                            }
                        }
                        return;
                    }
                    Identity::Legacy(info) => {
                        if live() {
                            h.list_legacy(info);
                        }
                        return;
                    }
                    Identity::Unattachable => return,
                    Identity::NotReady => continue,
                }
            }
            log::info!("link hub: the USB board never answered its identity probe");
        });
        if let Err(e) = spawned {
            log::warn!("link hub: could not start the USB probe: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::hub::{HubConfig, SessionCallbacks};
    use crate::link::hub::auth::AuthStore;
    use crate::link::hub::clock::SystemClock;
    use crate::link::policy::{Policy, Role};
    use crate::registry::VendorCommand;
    use crate::transport::mock::MockTransport;
    use crate::types::PlatformInfo;
    use std::sync::atomic::AtomicBool;

    /// A transport whose connection can drop and be replaced.
    struct Switchable {
        inner: Arc<MockTransport>,
        connected: AtomicBool,
        generation: AtomicU64,
    }

    impl Switchable {
        fn new(inner: Arc<MockTransport>) -> Arc<Self> {
            Arc::new(Switchable { inner, connected: AtomicBool::new(true), generation: AtomicU64::new(7) })
        }
    }

    impl Transport for Switchable {
        fn session(&self) -> tp::SessionId {
            self.inner.session()
        }
        fn generation(&self) -> u64 {
            self.generation.load(Ordering::SeqCst)
        }
        fn is_connected(&self) -> bool {
            self.connected.load(Ordering::SeqCst)
        }
        fn exec(&self, req: &tp::CmdRequest) -> Result<Vec<u8>, VcStatus> {
            if !self.is_connected() {
                return Err(VcStatus::NoDevice);
            }
            self.inner.exec(req)
        }
        fn read_bulk(&self, len: usize) -> Result<Vec<u8>, VcStatus> {
            let mut b = self.inner.read_bulk(len)?;
            b.truncate(len);
            Ok(b)
        }
        fn write_bulk(&self, blob: &[u8]) -> VcStatus {
            self.inner.write_bulk(blob)
        }
        fn protocol(&self) -> ProtocolState {
            self.inner.protocol()
        }
        fn implements(&self, cmd: &VendorCommand, set: bool) -> Option<bool> {
            self.inner.implements(cmd, set)
        }
    }

    fn blob(len: usize) -> Vec<u8> {
        let mut b: Vec<u8> = (0..len).map(|i| i as u8).collect();
        b[0] = 38;
        b[6..8].copy_from_slice(&(len as u16).to_le_bytes());
        b
    }

    fn identity_answers(req: &tp::CmdRequest) -> Result<Vec<u8>, VcStatus> {
        match req.id() {
            cmd::SYS_SERIAL => Ok(b"E46058388B1A2E2C".to_vec()),
            cmd::SYS_PLATFORM => Ok(vec![1, 1, 0x17, 9, 1, 7, 3]),
            cmd::SYS_DEVICE_NAME => {
                let mut n = b"Living Room".to_vec();
                n.resize(32, 0);
                Ok(n)
            }
            _ => Ok(vec![0; req.w_length as usize]),
        }
    }

    fn info() -> HubDeviceInfo {
        HubDeviceInfo::new("E46058388B1A2E2C").with_platform(&[1, 1, 0x17, 9, 1, 7, 3])
    }

    #[test]
    fn a_get_is_one_transfer_to_the_vendor_interface() {
        let t = MockTransport::new(|r| Ok(vec![7; r.w_length as usize + 4]));
        let d = TransportHubDevice::new(t.clone(), info());
        // The client named interface 0: the hub forces 2.
        let req = CmdRequest::for_command(9, 0, cmd::MEAS_LEVELS, Direction::Get, 0, 41, vec![]);
        let mut req = req;
        req.w_index &= 0xFF00;
        let r = d.execute(&req);
        assert_eq!(r.status, LinkStatus::OK);
        assert_eq!(r.tag, 9);
        assert_eq!(r.payload.len(), 41, "never more than asked for");
        let sent = t.requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].w_index, 0x0902);
        assert_eq!(sent[0].b_request, 0x10);
        assert_eq!(sent[0].dir, tp::Dir::Get);
    }

    #[test]
    fn a_set_carries_its_payload_and_answers_none() {
        let t = MockTransport::new(|_| Ok(vec![1, 2, 3]));
        let d = TransportHubDevice::new(t.clone(), info());
        let req = CmdRequest::for_command(3, 0, 0x0301, Direction::Set, 0, 4, vec![1, 2, 3, 4]);
        let r = d.execute(&req);
        assert_eq!(r.status, LinkStatus::OK);
        assert!(r.payload.is_empty());
        let sent = t.requests();
        assert_eq!(sent[0].dir, tp::Dir::Set);
        assert_eq!(sent[0].payload, vec![1, 2, 3, 4]);
        assert_eq!(sent[0].w_length, 4);
    }

    #[test]
    fn a_refusal_answers_the_last_result_code() {
        let t = MockTransport::new(|_| Err(VcStatus::VcValue));
        let d = TransportHubDevice::new(t, info());
        let r = d.execute(&CmdRequest::for_command(1, 0, 0x0301, Direction::Set, 0, 4, vec![0; 4]));
        assert_eq!(r.status, LinkStatus::VC_VALUE);
        assert!(r.payload.is_empty());
    }

    #[test]
    fn timeout_and_unplug_map_to_link_statuses() {
        let t = MockTransport::new(|_| Err(VcStatus::Timeout));
        let s = Switchable::new(t);
        let d = TransportHubDevice::new(s.clone(), info());
        let get = CmdRequest::for_command(1, 0, cmd::MEAS_LEVELS, Direction::Get, 0, 41, vec![]);
        assert_eq!(d.execute(&get).status, LinkStatus::TIMEOUT);
        s.connected.store(false, Ordering::SeqCst);
        assert!(!d.is_connected());
        assert_eq!(d.execute(&get).status, LinkStatus::NO_DEVICE);
    }

    #[test]
    fn a_reopened_connection_is_another_generation() {
        let s = Switchable::new(MockTransport::new(|_| Ok(vec![])));
        let d = TransportHubDevice::new(s.clone(), info());
        assert_eq!(d.generation(), 7);
        assert!(d.is_connected());
        s.generation.store(8, Ordering::SeqCst);
        assert!(!d.is_connected(), "bound to the open it was made for");
        let r = d.execute(&CmdRequest::for_command(1, 0, cmd::MEAS_LEVELS, Direction::Get, 0, 41, vec![]));
        assert_eq!(r.status, LinkStatus::NO_DEVICE);
    }

    #[test]
    fn the_whole_blob_is_one_chunk_session_of_the_header_size() {
        let t = MockTransport::new(|_| Ok(vec![]));
        *t.bulk.lock().unwrap() = blob(5000);
        let d = TransportHubDevice::new(t.clone(), info());
        let r = d.execute(&CmdRequest::for_command(4, 0, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 8192, vec![]));
        assert_eq!(r.status, LinkStatus::OK);
        assert_eq!(r.payload, blob(5000), "the header's size, not wLength");
        assert!(t.requests().is_empty(), "no single transfer: the transport's chunk session");
        let r = d.execute(&CmdRequest::for_command(5, 0, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 100, vec![]));
        assert_eq!(r.payload.len(), 100, "never more than asked for");
    }

    #[test]
    fn a_whole_blob_write_goes_to_the_transport() {
        let t = MockTransport::new(|_| Ok(vec![]));
        let d = TransportHubDevice::new(t.clone(), info());
        let image = blob(3000);
        let r = d.execute(&CmdRequest::for_command(6, 0, cmd::STORE_ALL_PARAMS, Direction::Set, 0, 3000, image.clone()));
        assert_eq!(r.status, LinkStatus::OK);
        assert_eq!(*t.bulk.lock().unwrap(), image);
    }

    #[test]
    fn a_short_header_is_an_error() {
        let t = MockTransport::new(|_| Ok(vec![]));
        *t.bulk.lock().unwrap() = vec![38, 0, 0];
        let d = TransportHubDevice::new(t, info());
        let r = d.execute(&CmdRequest::for_command(4, 0, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 8192, vec![]));
        assert_eq!(r.status, LinkStatus::ERROR);
    }

    #[test]
    fn notifications_reach_the_sink_while_set() {
        let d = TransportHubDevice::new(MockTransport::new(|_| Ok(vec![])), info());
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        d.set_notification_sink(Some(Arc::new(move |p: &[u8]| g.lock().unwrap().push(p.to_vec()))));
        d.deliver_notification(&[2, 2, 0, 1]);
        d.set_notification_sink(None);
        d.deliver_notification(&[2, 2, 0, 2]);
        assert_eq!(*got.lock().unwrap(), vec![vec![2, 2, 0, 1]]);
    }

    #[test]
    fn identity_of_a_paged_board() {
        let t = MockTransport::new(identity_answers);
        *t.state.lock().unwrap() = ProtocolState::Paged { major: 1, minor: 3 };
        let Identity::Paged(info) = read_identity(t.as_ref(), "fallback") else { panic!("not paged") };
        assert_eq!(info.serial, "E46058388B1A2E2C");
        assert_eq!(info.platform, 1);
        assert_eq!(info.firmware.as_deref(), Some("1.1.7"));
        assert_eq!(info.firmware_beta, Some(3));
        assert_eq!(info.outputs, 9);
        assert_eq!(info.board_name.as_deref(), Some("Living Room"));
        assert_eq!(info.protocol, Some(DeviceProtocol { major: 1, minor: 3 }));
        let ids: Vec<u16> = t.requests().iter().map(|r| r.id()).collect();
        assert_eq!(ids, vec![cmd::SYS_SERIAL, cmd::SYS_PLATFORM, cmd::SYS_DEVICE_NAME]);
    }

    #[test]
    fn a_short_name_reply_is_retried_once_then_means_no_name() {
        let t = MockTransport::new(|r| match r.id() {
            cmd::SYS_DEVICE_NAME => Ok(vec![0; 16]),
            cmd::SYS_PLATFORM => Ok(vec![1, 1, 0x17, 9, 1, 7]),
            _ => Err(VcStatus::Error),
        });
        let Identity::Paged(info) = read_identity(t.as_ref(), "USBSERIAL") else { panic!("not paged") };
        assert_eq!(info.board_name, None);
        assert_eq!(info.serial, "USBSERIAL", "the descriptor's serial when SYS.SERIAL fails");
        assert_eq!(info.firmware_beta, None, "only a 7-byte reply carries the beta");
        let names = t.requests().iter().filter(|r| r.id() == cmd::SYS_DEVICE_NAME).count();
        assert_eq!(names, 2);
    }

    #[test]
    fn a_platform_that_does_not_answer_is_not_ready() {
        let t = MockTransport::new(|_| Err(VcStatus::Error));
        assert_eq!(read_identity(t.as_ref(), "x"), Identity::NotReady);
        *t.state.lock().unwrap() = ProtocolState::Unknown;
        assert_eq!(read_identity(t.as_ref(), "x"), Identity::NotReady);
        *t.state.lock().unwrap() = ProtocolState::Unsupported { major: 2 };
        assert_eq!(read_identity(t.as_ref(), "x"), Identity::Unattachable);
    }

    #[test]
    fn a_legacy_board_is_read_with_the_old_get_platform_only() {
        let t = MockTransport::new(|r| if r.b_request == LEGACY_GET_PLATFORM { Ok(vec![0, 1, 0x16, 4, 1, 6, 4]) } else { Err(VcStatus::Error) });
        *t.state.lock().unwrap() = ProtocolState::Legacy(PlatformInfo::default());
        let Identity::Legacy(info) = read_identity(t.as_ref(), "OLDBOARD") else { panic!("not legacy") };
        assert_eq!(info.serial, "OLDBOARD");
        assert_eq!(info.firmware.as_deref(), Some("1.1.6"));
        assert_eq!(info.protocol, None);
        assert_eq!(info.board_name, None);
        let sent = t.requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].w_index, 2, "page 0, interface 2");
    }

    fn hub() -> Arc<LinkHub> {
        let auth = Arc::new(AuthStore::open(None, Arc::new(SystemClock)));
        LinkHub::new(Policy::shared(), auth, HubConfig::default())
    }

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..400 {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        f()
    }

    #[test]
    fn the_binder_attaches_a_paged_board_and_detaches_on_loss() {
        let h = hub();
        let binder = UsbBinder::with_delays(&h, vec![Duration::ZERO; 3]);
        let t = MockTransport::new(identity_answers);
        let s = Switchable::new(t);
        binder.connection_changed(Some(s.clone()), "fallback");
        assert!(wait_until(|| h.is_device_attached()));
        let shared = h.shared_devices();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0].info.serial, "E46058388B1A2E2C");
        // The same open again changes nothing.
        binder.connection_changed(Some(s.clone()), "fallback");
        assert!(h.is_device_attached());
        // Notifications reach the hub through the binder.
        let session = h.open_session(Role::Control, None, None, SessionCallbacks::default());
        binder.ingest(&[2, 0x02, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(wait_until(|| session.pending_notifies() > 0));
        s.connected.store(false, Ordering::SeqCst);
        binder.connection_changed(None, "");
        assert!(!h.is_device_attached());
        assert!(h.shared_devices().is_empty());
        h.shutdown();
    }

    #[test]
    fn the_binder_lists_a_legacy_board_without_attaching_it() {
        let h = hub();
        let binder = UsbBinder::with_delays(&h, vec![Duration::ZERO; 2]);
        let t = MockTransport::new(|_| Ok(vec![0, 1, 0x16, 4, 1, 6, 4]));
        *t.state.lock().unwrap() = ProtocolState::Legacy(PlatformInfo::default());
        binder.connection_changed(Some(Switchable::new(t)), "OLDBOARD");
        assert!(wait_until(|| h.registry.devices().len() == 1));
        let handle = h.registry.devices()[0].handle;
        assert!(h.is_legacy(handle));
        assert!(!h.is_device_attached());
        binder.connection_changed(None, "");
        assert!(!h.is_legacy(handle));
        h.shutdown();
    }

    #[test]
    fn the_binder_gives_up_on_a_board_that_never_answers() {
        let h = hub();
        let binder = UsbBinder::with_delays(&h, vec![Duration::ZERO, Duration::from_millis(5)]);
        let t = MockTransport::new(|_| Err(VcStatus::Error));
        binder.connection_changed(Some(Switchable::new(t.clone())), "x");
        assert!(wait_until(|| t.requests().iter().filter(|r| r.id() == cmd::SYS_PLATFORM).count() == 2));
        std::thread::sleep(Duration::from_millis(30));
        assert!(!h.is_device_attached());
        h.shutdown();
    }
}
