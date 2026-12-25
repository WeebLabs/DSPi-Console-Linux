//! A fake Wi-Fi DSPi for tests: the firmware's own `ctrl_wire.c` (framing,
//! token check, SET dedupe, DISCOVER, HELLO and the one controller,
//! telemetry) behind a UDP socket on 127.0.0.1, with a scriptable register
//! map standing in for the vendor command dispatcher.
//!
//! Faults are injected with a seeded generator: inbound and outbound loss,
//! delay (which reorders), duplicates, and a silent mode. The device clock is
//! the injectable [`Clock`] plus a skew tests can advance (a holder lapse
//! without waiting 10 s).
//!
//! `ctrl_wire.c` keeps its state in one `CtrlWire` that only the device's own
//! thread touches; tests reach it through [`FakeDevice::on_loop`]. Its
//! dispatcher callbacks carry no context, so the thread's current device is
//! in a thread-local while a datagram is being handled.

#![allow(clippy::missing_safety_doc)]
#![allow(dead_code)] // a test harness: each test uses part of it

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use super::clock::{Clock, SystemClock, XorShift};
use super::wire;
use crate::registry::vc;

// ── The C side ──

#[repr(C)]
pub struct CtrlAddr {
    ip: u32,
    port: u16,
    mac: [u8; 6],
}

#[repr(C)]
struct FakeCw {
    _opaque: [u8; 0],
}

#[link(name = "dspi_fake_ctrl_wire", kind = "static")]
extern "C" {
    fn fake_cw_new() -> *mut FakeCw;
    fn fake_cw_free(f: *mut FakeCw);
    fn fake_cw_config(f: *mut FakeCw, enabled: bool, open: bool, port: u16, token: *const u8);
    fn fake_cw_rx(f: *mut FakeCw, ctx: *mut c_void, ip: u32, port: u16, bcast: bool, d: *const u8, n: u16);
    fn fake_cw_poll(f: *mut FakeCw, ctx: *mut c_void);
    fn fake_cw_drop_peer(f: *mut FakeCw, why: u8);
    fn fake_cw_telem_set(f: *mut FakeCw, now: u32, p: *const u8, n: u16) -> u8;
    fn fake_cw_telem_get(f: *const FakeCw, out: *mut u8);
    fn fake_cw_holder(f: *const FakeCw, ip: *mut u32, port: *mut u16, id: *mut u8, name: *mut u8) -> bool;
    fn fake_cw_stats(f: *const FakeCw, out: *mut u16);
}

/// Firmware result codes the dispatcher answers with.
pub mod st {
    pub const OK: u8 = 0x00;
    pub const BUSY: u8 = 0x01;
    pub const VC_UNKNOWN: u8 = 0x10;
    pub const VC_LENGTH: u8 = 0x12;
    pub const VC_ADDRESS: u8 = 0x13;
    pub const VC_VALUE: u8 = 0x14;
    pub const VC_BLOCKED: u8 = 0x16;
    pub const VC_BUSY: u8 = 0x17;
    pub const VC_STATE: u8 = 0x18;
}

/// Match any wValue in [`Model::regs`].
pub(crate) const ANY: u16 = 0xFFFF;

/// The device behind the wire: what its vendor commands answer.
pub struct Model {
    pub serial: String,
    pub name: String,
    pub platform: u8,
    pub firmware: (u8, u8, u8, u8),
    pub mac: [u8; 6],
    /// GET answers by (command id, wValue or [`ANY`]). A SET stores its
    /// payload here too, so a later GET reads it back.
    pub regs: HashMap<(u16, u16), Vec<u8>>,
    /// Statuses the next requests for a command answer, in turn (a nonzero
    /// one means the command did not run).
    pub script: HashMap<u16, VecDeque<u8>>,
    /// Commands this build lacks (PAGE_COMMANDS bit clear, and VC_UNKNOWN).
    pub unsupported: HashSet<u16>,
    /// Pages this build lacks (PAGE_COMMANDS answers VC_ADDRESS).
    pub absent_pages: HashSet<u8>,
    pub gets: Vec<(u16, u16)>,
    pub sets: Vec<(u16, u16, Vec<u8>)>,
    /// STORE.ALL_PARAMS image (bytes 6..8: its length, as the firmware's header).
    pub image: Vec<u8>,
    pub image_writes: Vec<Vec<u8>>,
    pending_image: Vec<u8>,
    pub notify: VecDeque<Vec<u8>>,
    pub rta_live: bool,
    pub peer_active: bool,
    pub session_resets: u32,
    /// Called on every SET before the default handling; Some(status) answers it.
    #[allow(clippy::type_complexity)]
    pub on_set: Option<Box<dyn FnMut(&mut Model, u16, u16, &[u8]) -> Option<u8> + Send>>,
    /// A GET of a registry command with no entry in `regs` answers zeros of
    /// its reply length instead of VC_UNKNOWN (the standalone listener,
    /// where the Console reads everything a board has).
    pub fill_unknown: bool,
}

impl Model {
    pub fn new(serial: &str) -> Model {
        let mut m = Model {
            serial: serial.to_string(),
            name: "Fake DSPi".into(),
            platform: 1,
            firmware: (1, 1, 7, 3),
            mac: [0x28, 0xcd, 0xc1, 0x0a, 0x0b, 0x0c],
            regs: HashMap::new(),
            script: HashMap::new(),
            unsupported: HashSet::new(),
            absent_pages: HashSet::new(),
            gets: Vec::new(),
            sets: Vec::new(),
            image: image(64),
            image_writes: Vec::new(),
            pending_image: Vec::new(),
            notify: VecDeque::new(),
            rta_live: false,
            peer_active: false,
            session_resets: 0,
            on_set: None,
            fill_unknown: false,
        };
        let mut info = b"DSPi".to_vec();
        info.extend_from_slice(&[vc::PROTOCOL_MAJOR, vc::PROTOCOL_MINOR]);
        info.resize(16, 0);
        m.regs.insert((vc::SYS::PROTOCOL_INFO.id, ANY), info);
        let (a, b, c, d) = m.firmware;
        m.regs.insert((vc::SYS::PLATFORM.id, ANY), vec![m.platform, a, (b << 4) | c, 9, b, c, d]);
        m.regs.insert((vc::MEAS::LEVELS.id, ANY), vec![0x11; 41]);
        m.regs.insert((vc::SYS::SYSTEM_STATUS.id, ANY), vec![0x22; 16]);
        m.regs.insert((vc::MEAS::RTA_STATUS.id, ANY), vec![1, 0, 0, 0, 0, 0, 0, 0]);
        for ch in 0..4u16 {
            let mut bands = vec![ch as u8; 82];
            bands[1] = ch as u8;
            m.regs.insert((vc::MEAS::RTA_BANDS.id, ch), bands);
        }
        m
    }

    fn take_script(&mut self, id: u16) -> Option<u8> {
        let q = self.script.get_mut(&id)?;
        let s = q.pop_front();
        if q.is_empty() {
            self.script.remove(&id);
        }
        s
    }

    fn read(&self, id: u16, w_value: u16) -> Result<Vec<u8>, u8> {
        if self.unsupported.contains(&id) {
            return Err(st::VC_UNKNOWN);
        }
        if id == vc::SYS::SERIAL.id {
            return Ok(self.serial.as_bytes().to_vec());
        }
        if id == vc::SYS::DEVICE_NAME.id {
            let mut n = self.name.as_bytes().to_vec();
            n.resize(32, 0);
            return Ok(n);
        }
        if id == vc::SYS::PAGE_COMMANDS.id {
            let page = w_value as u8;
            if self.absent_pages.contains(&page) {
                return Err(st::VC_ADDRESS);
            }
            let mut map = vec![0u8; 64];
            for c in vc::ALL.iter().filter(|c| c.page() == page && !self.unsupported.contains(&c.id)) {
                let n = c.number() as usize;
                if c.get {
                    map[n >> 3] |= 1 << (n & 7);
                }
                if c.set {
                    map[32 + (n >> 3)] |= 1 << (n & 7);
                }
            }
            return Ok(map);
        }
        if let Some(d) = self.regs.get(&(id, w_value)).or_else(|| self.regs.get(&(id, ANY))) {
            return Ok(d.clone());
        }
        match crate::registry::lookup(id) {
            Some(c) if self.fill_unknown && c.get => Ok(vec![0; c.reply_len() as usize]),
            _ => Err(st::VC_UNKNOWN),
        }
    }
}

/// A parameter image of `len` bytes whose header gives its length.
pub fn image(len: usize) -> Vec<u8> {
    let mut v: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
    if len >= 8 {
        v[6..8].copy_from_slice(&(len as u16).to_le_bytes());
    }
    v
}

/// What the network does to datagrams on their way.
#[derive(Debug, Clone, Default)]
pub struct Faults {
    pub seed: u64,
    /// Chance a request is lost before the device sees it.
    pub drop_in: f64,
    /// Chance a reply, notification or push is lost.
    pub drop_out: f64,
    pub delay_min: Duration,
    pub delay_max: Duration,
    pub duplicate: f64,
    /// Drop the next n requests.
    pub drop_next_in: u32,
    /// Drop the next n device datagrams.
    pub drop_next_out: u32,
    /// Drop every request for this command, resends included.
    pub drop_command: Option<u16>,
    /// Hear nothing at all (power off, out of range).
    pub silent: bool,
    /// Nothing passes to or from this address (one of a computer's two paths is gone).
    pub deaf_to: Option<Ipv4Addr>,
    /// BLE: the least time between two packets to the central.
    pub ble_interval: Duration,
}

/// The control-port configuration (RADIO.CTRL_CONFIG and the token).
#[derive(Debug, Clone, Copy)]
pub struct WireConfig {
    pub enabled: bool,
    pub open: bool,
    pub token: Option<[u8; 8]>,
}

type LoopJob = Box<dyn FnOnce(&mut LoopState) + Send>;

struct Shared {
    port: u16,
    model: Arc<Mutex<Model>>,
    faults: Mutex<Faults>,
    skew_us: AtomicU64,
    stop: AtomicBool,
    /// Requests received (after inbound loss), for tests.
    received: Mutex<Vec<Vec<u8>>>,
}

pub struct FakeDevice {
    addr: SocketAddrV4,
    shared: Arc<Shared>,
    jobs: mpsc::Sender<LoopJob>,
    thread: Option<JoinHandle<()>>,
}

/// The device thread's own state; ctrl_wire's callbacks reach it through `CUR`.
pub struct LoopState {
    wire: *mut FakeCw,
    shared: Arc<Shared>,
    clock: Arc<dyn Clock>,
    tx: Vec<u8>,
    resp: Vec<u8>,
    peek: Vec<u8>,
    out: Vec<(SocketAddrV4, Vec<u8>)>,
    ble: ble::BleState,
}

thread_local! {
    static CUR: Cell<*mut LoopState> = const { Cell::new(std::ptr::null_mut()) };
}

fn with_cur<R>(f: impl FnOnce(&mut LoopState) -> R) -> R {
    let p = CUR.with(|c| c.get());
    assert!(!p.is_null(), "ctrl_wire callback outside the fake device thread");
    // SAFETY: set only by the device thread around its calls into ctrl_wire.
    f(unsafe { &mut *p })
}

impl LoopState {
    fn now_us(&self) -> u32 {
        (self.clock.now().as_micros() as u64).wrapping_add(self.shared.skew_us.load(Ordering::SeqCst)) as u32
    }

    fn enter<R>(&mut self, f: impl FnOnce(*mut FakeCw, *mut c_void) -> R) -> R {
        let me: *mut LoopState = self;
        CUR.with(|c| c.set(me));
        let r = f(self.wire, me as *mut c_void);
        CUR.with(|c| c.set(std::ptr::null_mut()));
        r
    }

    /// Configure the control port.
    pub fn config(&mut self, c: WireConfig) {
        let tok = c.token;
        // The port it listens on, as a real device advertises.
        let port = self.shared.port;
        self.enter(|w, _| unsafe {
            fake_cw_config(w, c.enabled, c.open, port, tok.as_ref().map_or(std::ptr::null(), |t| t.as_ptr()))
        });
    }

    pub fn drop_peer(&mut self, why: u8) {
        self.enter(|w, _| unsafe { fake_cw_drop_peer(w, why) });
    }

    pub fn telemetry(&self) -> [u8; 24] {
        let mut out = [0u8; 24];
        unsafe { fake_cw_telem_get(self.wire, out.as_mut_ptr()) };
        out
    }

    /// The holder's port, client ID and name.
    pub fn holder(&self) -> Option<(u16, [u8; 8], String)> {
        let (mut ip, mut port, mut id, mut name) = (0u32, 0u16, [0u8; 8], [0u8; 24]);
        let held = unsafe { fake_cw_holder(self.wire, &mut ip, &mut port, id.as_mut_ptr(), name.as_mut_ptr()) };
        held.then(|| (port, id, wire::holder_name(&name)))
    }

    /// CtrlWireStats then CtrlHolderStats.
    pub fn stats(&self) -> [u16; 20] {
        let mut out = [0u16; 20];
        unsafe { fake_cw_stats(self.wire, out.as_mut_ptr()) };
        out
    }

    fn get(&mut self, id: u16, w_value: u16, want: u16) -> (u8, Vec<u8>) {
        let mut m = self.shared.model.lock().unwrap();
        m.gets.push((id, w_value));
        if let Some(s) = m.take_script(id) {
            if s != st::OK {
                return (s, Vec::new());
            }
        }
        if id == vc::RADIO::TELEMETRY.id {
            drop(m);
            return (st::OK, self.telemetry().to_vec());
        }
        if id == vc::STORE::ALL_PARAMS_CHUNK.id {
            let off = w_value as usize;
            if off >= m.image.len() {
                return (st::VC_ADDRESS, Vec::new());
            }
            let end = (off + (want as usize).min(wire::CHUNK_MAX)).min(m.image.len());
            return (st::OK, m.image[off..end].to_vec());
        }
        match m.read(id, w_value) {
            Ok(mut d) => {
                d.truncate(want as usize);
                (st::OK, d)
            }
            Err(s) => (s, Vec::new()),
        }
    }

    fn set(&mut self, id: u16, w_value: u16, p: &[u8]) -> u8 {
        let mut m = self.shared.model.lock().unwrap();
        m.sets.push((id, w_value, p.to_vec()));
        if let Some(s) = m.take_script(id) {
            if s != st::OK {
                return s;
            }
        }
        if let Some(mut hook) = m.on_set.take() {
            let r = hook(&mut m, id, w_value, p);
            m.on_set = Some(hook);
            if let Some(s) = r {
                return s;
            }
        }
        if m.unsupported.contains(&id) {
            return st::VC_UNKNOWN;
        }
        if id == vc::RADIO::TELEMETRY.id {
            drop(m);
            let now = self.now_us();
            return unsafe { fake_cw_telem_set(self.wire, now, p.as_ptr(), p.len() as u16) };
        }
        if id == vc::STORE::ALL_PARAMS_CHUNK.id {
            let off = w_value as usize;
            if off == 0 {
                m.pending_image.clear();
            }
            if off != m.pending_image.len() {
                return st::VC_STATE;
            }
            m.pending_image.extend_from_slice(p);
            let want = m.image.len();
            if m.pending_image.len() >= want {
                let img = std::mem::take(&mut m.pending_image);
                m.image_writes.push(img.clone());
                m.image = img;
            }
            return st::OK;
        }
        if id == vc::SYS::DEVICE_NAME.id {
            m.name = wire::holder_name(p);
            return st::OK;
        }
        m.regs.insert((id, w_value), p.to_vec());
        st::OK
    }

    fn peek(&mut self, id: u16, w_value: u16) -> (u8, Vec<u8>) {
        let m = self.shared.model.lock().unwrap();
        match m.read(id, w_value) {
            Ok(d) => (st::OK, d),
            Err(s) => (s, Vec::new()),
        }
    }

    fn discover(&self, out: &mut [u8]) {
        // The transmit buffer is reused: the last reply's bytes would follow
        // a short name (the firmware fills every byte)
        out.fill(0);
        let m = self.shared.model.lock().unwrap();
        out[1] = m.platform;
        out[2] = m.firmware.0;
        out[3] = m.firmware.1;
        out[4] = m.firmware.2;
        out[5] = m.firmware.3;
        out[6] = vc::PROTOCOL_MAJOR;
        out[8..14].copy_from_slice(&m.mac);
        let n = m.name.as_bytes();
        let k = n.len().min(32);
        out[16..16 + k].copy_from_slice(&n[..k]);
        let s = m.serial.as_bytes();
        let k = s.len().min(16);
        out[48..48 + k].copy_from_slice(&s[..k]);
    }
}

// ── ctrl_wire's callbacks ──

#[no_mangle]
unsafe extern "C" fn rs_cw_get(b_req: u8, w_value: u16, w_index: u16, w_length: u16, resp: *mut *const u8, len: *mut u16) -> u8 {
    with_cur(|s| {
        let (status, data) = s.get((w_index & 0xFF00) | b_req as u16, w_value, w_length);
        s.resp = data;
        *resp = s.resp.as_ptr();
        *len = s.resp.len() as u16;
        status
    })
}

#[no_mangle]
unsafe extern "C" fn rs_cw_set(b_req: u8, w_value: u16, w_index: u16, p: *const u8, n: u16) -> u8 {
    let data = if n == 0 { Vec::new() } else { std::slice::from_raw_parts(p, n as usize).to_vec() };
    with_cur(|s| s.set((w_index & 0xFF00) | b_req as u16, w_value, &data))
}

#[no_mangle]
extern "C" fn rs_cw_get_done() {}

#[no_mangle]
unsafe extern "C" fn rs_cw_discover(out: *mut u8) {
    let out = std::slice::from_raw_parts_mut(out, wire::DISCOVER_LEN);
    with_cur(|s| s.discover(out));
}

#[no_mangle]
extern "C" fn rs_cw_peer_active(on: bool) {
    with_cur(|s| s.shared.model.lock().unwrap().peer_active = on);
}

#[no_mangle]
unsafe extern "C" fn rs_cw_notify_peek(out: *mut u8, max: u16) -> u16 {
    with_cur(|s| {
        let m = s.shared.model.lock().unwrap();
        match m.notify.front() {
            Some(p) if p.len() <= max as usize => {
                std::ptr::copy_nonoverlapping(p.as_ptr(), out, p.len());
                p.len() as u16
            }
            _ => 0,
        }
    })
}

#[no_mangle]
extern "C" fn rs_cw_notify_commit() {
    with_cur(|s| {
        s.shared.model.lock().unwrap().notify.pop_front();
    });
}

#[no_mangle]
extern "C" fn rs_cw_session_reset() {
    with_cur(|s| s.shared.model.lock().unwrap().session_resets += 1);
}

#[no_mangle]
unsafe extern "C" fn rs_cw_tx_buf(ctx: *mut c_void, cap: *mut u16) -> *mut u8 {
    let s = &mut *(ctx as *mut LoopState);
    *cap = s.tx.len() as u16;
    s.tx.as_mut_ptr()
}

#[no_mangle]
unsafe extern "C" fn rs_cw_tx_send(ctx: *mut c_void, to: *const CtrlAddr, len: u16) -> bool {
    let s = &mut *(ctx as *mut LoopState);
    let to = &*to;
    let _ = to.mac;
    s.out.push((SocketAddrV4::new(Ipv4Addr::from(to.ip), to.port), s.tx[..len as usize].to_vec()));
    true
}

#[no_mangle]
unsafe extern "C" fn rs_cw_now_us(ctx: *mut c_void) -> u32 {
    (*(ctx as *mut LoopState)).now_us()
}

#[no_mangle]
unsafe extern "C" fn rs_cw_peek(id: u16, w_value: u16, resp: *mut *const u8, len: *mut u16) -> u8 {
    with_cur(|s| {
        let (status, data) = s.peek(id, w_value);
        s.peek = data;
        *resp = s.peek.as_ptr();
        *len = s.peek.len() as u16;
        status
    })
}

#[no_mangle]
extern "C" fn rs_cw_telem_live(section: u8) -> bool {
    with_cur(|s| section != 2 || s.shared.model.lock().unwrap().rta_live)
}

// ── The device ──

impl FakeDevice {
    /// A device with control enabled and this token.
    pub fn start(model: Model, token: Option<[u8; 8]>) -> FakeDevice {
        FakeDevice::start_with(model, WireConfig { enabled: true, open: token.is_none(), token }, Faults::default(), Arc::new(SystemClock::new()))
    }

    pub fn start_with(model: Model, config: WireConfig, faults: Faults, clock: Arc<dyn Clock>) -> FakeDevice {
        FakeDevice::start_at(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), model, config, faults, clock)
    }

    /// A device listening at `bind` (the standalone listener's fixed port).
    pub fn start_at(bind: SocketAddrV4, model: Model, config: WireConfig, faults: Faults, clock: Arc<dyn Clock>) -> FakeDevice {
        let sock = UdpSocket::bind(bind).expect("bind fake device");
        sock.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
        let addr = match sock.local_addr().unwrap() {
            SocketAddr::V4(a) => a,
            _ => unreachable!(),
        };
        let shared = Arc::new(Shared {
            port: addr.port(),
            model: Arc::new(Mutex::new(model)),
            faults: Mutex::new(faults),
            skew_us: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            received: Mutex::new(Vec::new()),
        });
        let (jobs, rx) = mpsc::channel::<LoopJob>();
        let sh = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name(format!("fake-dspi-{}", addr.port()))
            .spawn(move || run(sock, sh, rx, config, clock))
            .unwrap();
        FakeDevice { addr, shared, jobs, thread: Some(thread) }
    }

    pub fn addr(&self) -> SocketAddrV4 {
        self.addr
    }

    pub fn host(&self) -> String {
        self.addr.ip().to_string()
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn model(&self) -> std::sync::MutexGuard<'_, Model> {
        self.shared.model.lock().unwrap()
    }

    pub fn faults(&self) -> std::sync::MutexGuard<'_, Faults> {
        self.shared.faults.lock().unwrap()
    }

    /// Moves the device clock on (the holder lapses after 10 s of it).
    pub fn advance(&self, by: Duration) {
        self.shared.skew_us.fetch_add(by.as_micros() as u64, Ordering::SeqCst);
    }

    /// Requests the device has heard, decoded.
    pub fn received(&self) -> Vec<wire::Request> {
        self.shared.received.lock().unwrap().iter().filter_map(|d| wire::Request::decode(d)).collect()
    }

    pub fn clear_received(&self) {
        self.shared.received.lock().unwrap().clear();
    }

    /// Run `f` on the device thread, where ctrl_wire lives.
    pub fn on_loop<R: Send + 'static>(&self, f: impl FnOnce(&mut LoopState) -> R + Send + 'static) -> R {
        let (tx, rx) = mpsc::channel();
        self.jobs
            .send(Box::new(move |s: &mut LoopState| {
                let _ = tx.send(f(s));
            }))
            .expect("fake device stopped");
        rx.recv().expect("fake device stopped")
    }

    pub fn config(&self, c: WireConfig) {
        self.on_loop(move |s| s.config(c));
    }

    pub fn holder(&self) -> Option<(u16, [u8; 8], String)> {
        self.on_loop(|s| s.holder())
    }

    pub fn telemetry_state(&self) -> [u8; 24] {
        self.on_loop(|s| s.telemetry())
    }

    pub fn push_notification(&self, packet: Vec<u8>) {
        self.model().notify.push_back(packet);
    }

    /// Wait until `f` holds (2 s at most).
    pub fn wait_for(&self, what: &str, mut f: impl FnMut(&FakeDevice) -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while !f(self) {
            assert!(std::time::Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for FakeDevice {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Delayed {
    due: Duration,
    to: SocketAddrV4,
    data: Vec<u8>,
}

fn run(sock: UdpSocket, shared: Arc<Shared>, jobs: mpsc::Receiver<LoopJob>, config: WireConfig, clock: Arc<dyn Clock>) {
    let wire = unsafe { fake_cw_new() };
    assert!(!wire.is_null());
    let mut state = LoopState {
        wire,
        shared: Arc::clone(&shared),
        clock: Arc::clone(&clock),
        tx: vec![0u8; 1472],
        resp: Vec::new(),
        peek: Vec::new(),
        out: Vec::new(),
        ble: ble::BleState::default(),
    };
    state.config(config);
    let mut rng = XorShift::new(shared.faults.lock().unwrap().seed ^ 0x9E37_79B9_7F4A_7C15);
    let mut delayed: Vec<Delayed> = Vec::new();
    let mut buf = vec![0u8; 2048];
    while !shared.stop.load(Ordering::SeqCst) {
        while let Ok(job) = jobs.try_recv() {
            job(&mut state);
        }
        if let Ok((n, SocketAddr::V4(from))) = sock.recv_from(&mut buf) {
            let lost = {
                let mut f = shared.faults.lock().unwrap();
                if f.silent || f.deaf_to == Some(*from.ip()) {
                    true
                } else if f.drop_command.is_some_and(|c| wire::Request::decode(&buf[..n]).is_some_and(|r| r.command_id() == c)) {
                    true
                } else if f.drop_next_in > 0 {
                    f.drop_next_in -= 1;
                    true
                } else {
                    f.drop_in > 0.0 && rng.unit() < f.drop_in
                }
            };
            if !lost {
                shared.received.lock().unwrap().push(buf[..n].to_vec());
                let ip = u32::from(*from.ip());
                let d = buf[..n].to_vec();
                state.enter(|w, ctx| unsafe { fake_cw_rx(w, ctx, ip, from.port(), false, d.as_ptr(), d.len() as u16) });
            }
        }
        state.ble_step();
        for _ in 0..8 {
            let before = state.out.len();
            state.enter(|w, ctx| unsafe { fake_cw_poll(w, ctx) });
            if state.out.len() == before {
                break;
            }
        }
        state.ble_tx();
        let now = clock.now();
        for (to, data) in state.out.drain(..) {
            let mut f = shared.faults.lock().unwrap();
            if f.silent || f.deaf_to == Some(*to.ip()) {
                continue;
            }
            if f.drop_next_out > 0 {
                f.drop_next_out -= 1;
                continue;
            }
            if f.drop_out > 0.0 && rng.unit() < f.drop_out {
                continue;
            }
            let copies = if f.duplicate > 0.0 && rng.unit() < f.duplicate { 2 } else { 1 };
            for _ in 0..copies {
                let span = f.delay_max.saturating_sub(f.delay_min).as_micros() as u64;
                let extra = if span > 0 { Duration::from_micros(rng.below(span)) } else { Duration::ZERO };
                delayed.push(Delayed { due: now + f.delay_min + extra, to, data: data.clone() });
            }
        }
        let now = clock.now();
        delayed.sort_by_key(|d| d.due);
        while delayed.first().is_some_and(|d| d.due <= now) {
            let d = delayed.remove(0);
            let _ = sock.send_to(&d.data, d.to);
        }
    }
    unsafe { fake_cw_free(wire) };
}

// ═══════════════════════════════════════════════════════════════════
// The codec against the firmware (byte-exact), and the fake itself
// ═══════════════════════════════════════════════════════════════════

/// cbindgen:ignore
pub mod ble;
mod listener;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wifi::wire::{access_status, Datagram, PacketType, Reply, Request, TelemetryPacket};

    const TOKEN: [u8; 8] = *b"\x10\x20\x30\x40\x50\x60\x70\x80";
    const SERIAL: &str = "E66138935F2A1B2C";

    struct Client {
        sock: UdpSocket,
        to: SocketAddrV4,
        seq: u16,
    }

    impl Client {
        fn new(dev: &FakeDevice) -> Client {
            let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            sock.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
            Client { sock, to: dev.addr(), seq: 1000 }
        }
        fn send(&mut self, r: &Request) {
            self.sock.send_to(&r.encode(), self.to).unwrap();
        }
        fn recv(&self) -> Option<Vec<u8>> {
            let mut b = vec![0u8; 2048];
            self.sock.recv(&mut b).ok().map(|n| b[..n].to_vec())
        }
        fn reply(&self) -> Reply {
            loop {
                match wire::decode(&self.recv().expect("reply")) {
                    Some(Datagram::Reply(r)) => return r,
                    _ => continue,
                }
            }
        }
        fn req(&mut self, kind: PacketType, token: &[u8]) -> Request {
            self.seq = self.seq.wrapping_add(1);
            Request::new(kind, self.seq, token)
        }
        fn get(&mut self, token: &[u8], id: u16, w_value: u16, len: u16) -> Reply {
            let mut r = self.req(PacketType::Get, token);
            r.b_request = id as u8;
            r.w_index = id & 0xFF00;
            r.w_value = w_value;
            r.w_length = len;
            self.send(&r);
            self.reply()
        }
        fn set(&mut self, token: &[u8], id: u16, w_value: u16, p: &[u8]) -> (Request, Reply) {
            let mut r = self.req(PacketType::Set, token);
            r.b_request = id as u8;
            r.w_index = id & 0xFF00;
            r.w_value = w_value;
            r.w_length = p.len() as u16;
            r.payload = p.to_vec();
            self.send(&r);
            (r.clone(), self.reply())
        }
        fn hello(&mut self, token: &[u8], id: [u8; 8], name: &str, take: bool) -> Reply {
            let mut r = self.req(PacketType::Hello, token);
            r.payload = wire::hello_payload(&id, name, take);
            r.w_length = r.payload.len() as u16;
            self.send(&r);
            self.reply()
        }
    }

    fn device() -> FakeDevice {
        FakeDevice::start(Model::new(SERIAL), Some(TOKEN))
    }

    #[test]
    fn request_encoding_is_what_the_firmware_parses() {
        let dev = device();
        let mut c = Client::new(&dev);
        let r = c.get(&TOKEN, vc::SYS::SERIAL.id, 0, 16);
        assert_eq!((r.kind, r.status), (PacketType::Get, 0));
        assert_eq!(r.seq, c.seq);
        assert_eq!(r.payload, SERIAL.as_bytes());
        assert_eq!(dev.model().gets.last(), Some(&(vc::SYS::SERIAL.id, 0)));
        // wIndex with the USB interface in its low byte goes as the page only.
        let (_, s) = c.set(&TOKEN, 0x0521, 3, &[1, 2, 3, 4]);
        assert_eq!(s.status, 0);
        assert_eq!(dev.model().sets.last(), Some(&(0x0521, 3, vec![1, 2, 3, 4])));
    }

    #[test]
    fn reply_bytes_decode_exactly() {
        let dev = device();
        let mut c = Client::new(&dev);
        let mut r = c.req(PacketType::Get, &TOKEN);
        r.b_request = 0x10;
        r.w_index = 0x0100;
        r.w_length = 16;
        c.send(&r);
        let raw = c.recv().unwrap();
        assert_eq!(raw[0], wire::SYNC);
        assert_eq!(raw[1], 0x82);
        assert_eq!(u16::from_le_bytes([raw[2], raw[3]]), r.seq);
        assert_eq!(raw[4], 0);
        assert_eq!(u16::from_le_bytes([raw[6], raw[7]]) as usize, raw.len() - wire::REPLY_HEADER);
        let ours = Reply { kind: PacketType::Get, seq: r.seq, status: 0, payload: raw[8..].to_vec() }.encode();
        assert_eq!(ours, raw, "our reply encoder matches the firmware byte for byte");
    }

    #[test]
    fn wrong_token_is_auth_and_open_mode_takes_any() {
        let dev = device();
        let mut c = Client::new(&dev);
        assert_eq!(c.get(&[9; 8], vc::SYS::SERIAL.id, 0, 16).status, access_status::AUTH);
        dev.config(WireConfig { enabled: true, open: true, token: Some(TOKEN) });
        assert_eq!(c.get(&[0; 8], vc::SYS::SERIAL.id, 0, 16).status, 0);
    }

    #[test]
    fn disabled_answers_disabled_to_the_right_token_and_discover_is_silent() {
        let dev = device();
        dev.config(WireConfig { enabled: false, open: false, token: Some(TOKEN) });
        let mut c = Client::new(&dev);
        assert_eq!(c.get(&TOKEN, vc::SYS::SERIAL.id, 0, 16).status, access_status::DISABLED);
        c.sock.send_to(&wire::discover_request(5), dev.addr()).unwrap();
        c.sock.set_read_timeout(Some(Duration::from_millis(150))).unwrap();
        assert!(c.recv().is_none());
    }

    #[test]
    fn discover_reply_parses_with_the_firmware_layout() {
        let dev = device();
        let c = Client::new(&dev);
        c.sock.send_to(&wire::discover_request(7), dev.addr()).unwrap();
        let raw = c.recv().unwrap();
        assert_eq!(raw.len(), wire::REPLY_HEADER + wire::DISCOVER_LEN);
        let a = wire::parse_discover_reply(&raw, "127.0.0.1").expect("advert");
        assert_eq!(a.serial.as_deref(), Some(SERIAL));
        assert_eq!(a.name.as_deref(), Some("Fake DSPi"));
        assert_eq!(a.mac.as_deref(), Some("28:cd:c1:0a:0b:0c"));
        assert_eq!(a.port, dev.port(), "the port it listens on");
        assert_eq!(a.firmware.unwrap().to_string(), "1.1.7-beta3");
        assert_eq!(a.token_provisioned, Some(true));
        let ctl = a.control.unwrap();
        assert!(!ctl.open_mode);
        assert!(ctl.holder.is_none());
    }

    #[test]
    fn discover_names_the_holder() {
        let dev = device();
        let mut c = Client::new(&dev);
        assert_eq!(c.hello(&TOKEN, [7; 8], "Desk PC", false).status, 0);
        c.sock.send_to(&wire::discover_request(8), dev.addr()).unwrap();
        let a = wire::parse_discover_reply(&c.recv().unwrap(), "127.0.0.1").unwrap();
        let h = a.control.unwrap().holder.unwrap();
        assert_eq!(h.client_id, [7; 8]);
        assert_eq!(h.name, "Desk PC");
        assert!(!h.is_anonymous());
    }

    #[test]
    fn hello_in_use_names_the_holder_and_take_displaces_with_a_notice() {
        let dev = device();
        let mut a = Client::new(&dev);
        let mut b = Client::new(&dev);
        assert_eq!(a.hello(&TOKEN, [1; 8], "Ann's Mac", false).status, 0);
        let r = b.hello(&TOKEN, [2; 8], "Desk", false);
        assert_eq!(r.status, access_status::IN_USE);
        assert_eq!(wire::holder_name(&r.payload), "Ann's Mac");
        assert_eq!(b.hello(&TOKEN, [2; 8], "Desk", true).status, 0);
        // The displaced holder is told who took it.
        let mut got = None;
        for _ in 0..10 {
            if let Some(Datagram::ControlTaken(n)) = a.recv().and_then(|d| wire::decode(&d)) {
                got = Some(n);
                break;
            }
        }
        assert_eq!(got.as_deref(), Some("Desk"));
        assert_eq!(dev.holder().unwrap().2, "Desk");
        // The old holder's requests now meet IN_USE.
        assert_eq!(a.get(&TOKEN, vc::SYS::SERIAL.id, 0, 16).status, access_status::IN_USE);
    }

    #[test]
    fn same_id_from_a_new_socket_reclaims() {
        let dev = device();
        let mut a = Client::new(&dev);
        assert_eq!(a.hello(&TOKEN, [1; 8], "Desk", false).status, 0);
        let mut a2 = Client::new(&dev);
        assert_eq!(a2.hello(&TOKEN, [1; 8], "Desk", false).status, 0);
        assert_eq!(dev.holder().unwrap().0, a2.sock.local_addr().unwrap().port());
    }

    #[test]
    fn holder_lapses_after_ten_seconds_of_device_time() {
        let dev = device();
        let mut a = Client::new(&dev);
        let mut b = Client::new(&dev);
        a.hello(&TOKEN, [1; 8], "A", false);
        assert_eq!(b.hello(&TOKEN, [2; 8], "B", false).status, access_status::IN_USE);
        dev.advance(Duration::from_secs(11));
        dev.wait_for("lapse", |d| d.holder().is_none());
        assert_eq!(b.hello(&TOKEN, [2; 8], "B", false).status, 0);
    }

    #[test]
    fn set_dedupe_answers_a_resend_without_running_it_again() {
        let dev = device();
        let mut c = Client::new(&dev);
        let (req, r) = c.set(&TOKEN, 0x0521, 0, &[1, 2, 3, 4]);
        assert_eq!(r.status, 0);
        c.send(&req);
        assert_eq!(c.reply().status, 0);
        assert_eq!(dev.model().sets.iter().filter(|s| s.0 == 0x0521).count(), 1);
    }

    #[test]
    fn a_busy_set_is_not_deduped() {
        let dev = device();
        dev.model().script.insert(0x0521, VecDeque::from([st::BUSY]));
        let mut c = Client::new(&dev);
        let (req, r) = c.set(&TOKEN, 0x0521, 0, &[1, 2, 3, 4]);
        assert_eq!(r.status, st::BUSY);
        c.send(&req);
        assert_eq!(c.reply().status, 0);
        assert_eq!(dev.model().sets.iter().filter(|s| s.0 == 0x0521).count(), 2);
    }

    #[test]
    fn notifications_go_to_the_holder() {
        let dev = device();
        let mut c = Client::new(&dev);
        c.hello(&TOKEN, [1; 8], "A", false);
        dev.push_notification(vec![0x02, 0x03, 0, 0, 2, 0, 0, 0]);
        let mut got = None;
        for _ in 0..10 {
            if let Some(Datagram::Notification(p)) = c.recv().and_then(|d| wire::decode(&d)) {
                got = Some(p);
                break;
            }
        }
        assert_eq!(got, Some(vec![0x02, 0x03, 0, 0, 2, 0, 0, 0]));
    }

    fn subscribe(interval: u16, mask: u16, rta: u16, slow: u16, div: u8) -> Vec<u8> {
        let mut p = Vec::new();
        for v in [interval, mask, rta, slow] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        p.extend_from_slice(&[div, 0]);
        p
    }

    #[test]
    fn telemetry_needs_a_holder_and_pushes_sections_byte_for_byte() {
        let dev = device();
        let mut c = Client::new(&dev);
        let id = vc::RADIO::TELEMETRY.id;
        // A first plain SET claims control while it is free, then subscribes.
        let mut t = subscribe(60, 1 << 1 | 1 << 7, 0, 0, 1);
        assert_eq!(c.set(&TOKEN, id, 0, &t).1.status, 0);
        let state = dev.telemetry_state();
        assert_eq!(state[0] & 1, 1);
        assert_eq!(u16::from_le_bytes([state[2], state[3]]), 60);
        let epoch = state[11];
        let mut seen = None;
        for _ in 0..20 {
            if let Some(Datagram::Telemetry(p)) = c.recv().and_then(|d| wire::decode(&d)) {
                seen = Some(p);
                break;
            }
        }
        let p: TelemetryPacket = seen.expect("a push");
        assert_eq!(p.epoch, epoch);
        assert_eq!(p.part, 0);
        let levels = p.sections.iter().find(|s| s.id == 1).unwrap();
        assert_eq!(levels.payload, vec![0x11; 41]);
        let sys = p.sections.iter().find(|s| s.id == 7).unwrap();
        assert_eq!(sys.payload, vec![0x22; 16]);
        assert_eq!(TelemetryPacket::decode(&p.encode()).unwrap(), p, "our encoder matches");
        // A bad mask is VALUE; interval 0 unsubscribes.
        t = subscribe(60, 1, 0, 0, 1);
        assert_eq!(c.set(&TOKEN, id, 0, &t).1.status, st::VC_VALUE);
        assert_eq!(c.set(&TOKEN, id, 0, &subscribe(0, 0, 0, 0, 0)).1.status, 0);
        assert_eq!(dev.telemetry_state()[0] & 1, 0);
    }

    #[test]
    fn idle_analyser_sends_no_band_sections() {
        let dev = device();
        let mut c = Client::new(&dev);
        c.hello(&TOKEN, [1; 8], "A", false);
        c.set(&TOKEN, vc::RADIO::TELEMETRY.id, 0, &subscribe(60, 1 << 2 | 1 << 3, 0b11, 0, 1));
        for _ in 0..5 {
            if let Some(Datagram::Telemetry(p)) = c.recv().and_then(|d| wire::decode(&d)) {
                assert!(p.sections.iter().all(|s| s.id != 2));
            }
        }
        dev.model().rta_live = true;
        let mut bands = false;
        for _ in 0..20 {
            if let Some(Datagram::Telemetry(p)) = c.recv().and_then(|d| wire::decode(&d)) {
                if p.sections.iter().any(|s| s.id == 2 && s.payload[1] == 1) {
                    bands = true;
                    break;
                }
            }
        }
        assert!(bands);
    }

    #[test]
    fn fault_injection_is_seeded_and_drops() {
        let dev = FakeDevice::start_with(
            Model::new(SERIAL),
            WireConfig { enabled: true, open: false, token: Some(TOKEN) },
            Faults { seed: 42, drop_out: 1.0, ..Faults::default() },
            Arc::new(SystemClock::new()),
        );
        let mut c = Client::new(&dev);
        c.sock.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let mut r = c.req(PacketType::Get, &TOKEN);
        r.b_request = 0x21;
        r.w_index = 0x0100;
        r.w_length = 16;
        c.send(&r);
        assert!(c.recv().is_none());
        assert_eq!(dev.received().len(), 1, "the device heard it");
    }
}
