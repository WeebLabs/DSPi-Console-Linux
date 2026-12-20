//! The client against the real hub server over loopback, with the fixture
//! device behind it: the session lifecycle, pairing and tokens, commands
//! and bulk, notifications and their origins, the device lock, reconnects,
//! revocation and access-mode changes, and two consoles sharing the
//! analyser. Ports of the macOS `LinkClientSpecTests`,
//! `NetworkTransportTests`, `LinkLockUsageTests` and `RtaSharingTests` that
//! apply, and the Windows `LinkClientTests`.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use super::addr::Endpoint;
use super::conn::{ClientState, ClientTuning, LinkClient, LinkClientApi};
use super::network::{NetworkConfig, NetworkTransport, PairingReply, PairingRequest, TransportOwner, TransportTuning};
use super::notices::{lock_text, LinkNotices};
use super::queue::SerialQueue;
use super::tokens::TokenStore;
use crate::link::fixture_device::{FixtureDevice, FIXTURE_SERIAL};
use crate::link::hub::auth::AuthStore;
use crate::link::hub::clock::SystemClock;
use crate::link::hub::{HubConfig, LinkHub};
use crate::link::messages::AuthMode;
use crate::link::policy::{Policy, Role};
use crate::link::server::{LinkServer, ServerConfig, Tuning};
use crate::registry::vc;
use crate::transport::{is_own_write, CmdRequest, NotificationSink, SessionId, Transport, VcStatus};

pub(crate) fn wait_until(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    f()
}

const WAIT: Duration = Duration::from_secs(10);

pub(crate) struct HubRig {
    pub hub: Arc<LinkHub>,
    pub server: LinkServer,
    pub port: u16,
    pub device: Arc<FixtureDevice>,
}

impl Drop for HubRig {
    fn drop(&mut self) {
        self.server.stop();
        self.hub.shutdown();
    }
}

pub(crate) fn hub_rig(mode: AuthMode) -> HubRig {
    let auth = Arc::new(AuthStore::open(None, Arc::new(SystemClock)));
    auth.set_auth_mode(mode);
    let hub = LinkHub::new(Policy::shared(), auth, HubConfig::default());
    let server = LinkServer::new(Arc::clone(&hub), ServerConfig { tuning: Tuning::default(), app_version: "1.1.7".into(), web: false });
    let port = server.start(0).unwrap();
    let device = FixtureDevice::new();
    hub.attach_device(device.clone());
    HubRig { hub, server, port, device }
}

impl HubRig {
    pub fn endpoint(&self) -> Endpoint {
        Endpoint::new("127.0.0.1", self.port)
    }
    pub fn id(&self) -> String {
        self.hub.auth.hub_id()
    }
}

/// Answers pairing prompts with what `answer` gives, and counts.
#[derive(Default)]
struct Owner {
    answer: Mutex<Option<Box<dyn Fn() -> Option<String> + Send + Sync>>>,
    prompts: AtomicU32,
    failures: AtomicU32,
    cancelled: AtomicU32,
    last_request: Mutex<Option<PairingRequest>>,
}

impl Owner {
    fn answering(f: impl Fn() -> Option<String> + Send + Sync + 'static) -> Arc<Owner> {
        let o = Owner::default();
        *o.answer.lock().unwrap() = Some(Box::new(f));
        Arc::new(o)
    }
}

impl TransportOwner for Owner {
    fn changed(&self, _hub_id: &str) {}
    fn connection_failed(&self, _hub_id: &str) {
        self.failures.fetch_add(1, Ordering::SeqCst);
    }
    fn pairing_cancelled(&self, _hub_id: &str) {
        self.cancelled.fetch_add(1, Ordering::SeqCst);
    }
    fn may_prompt_for_pairing(&self, _hub_id: &str) -> bool {
        true
    }
    fn prompt_for_pairing(&self, request: PairingRequest, reply: PairingReply) -> bool {
        self.prompts.fetch_add(1, Ordering::SeqCst);
        *self.last_request.lock().unwrap() = Some(request);
        let pin = self.answer.lock().unwrap().as_ref().and_then(|f| f());
        reply(pin);
        true
    }
}

/// Records what reaches the core's notification sink.
#[derive(Default)]
struct Sink {
    delivered: Mutex<Vec<(Vec<u8>, SessionId)>>,
}

impl NotificationSink for Sink {
    fn deliver(&self, packet: &[u8], origin: SessionId) {
        self.delivered.lock().unwrap().push((packet.to_vec(), origin));
    }
    fn record(&self, _packet: &[u8]) {}
}

struct Side {
    queue: SerialQueue,
    notices: Arc<LinkNotices>,
    owner: Arc<Owner>,
    sink: Arc<Sink>,
    t: Arc<NetworkTransport>,
}

impl Drop for Side {
    fn drop(&mut self) {
        self.t.disconnect();
        self.queue.flush();
        self.queue.stop();
    }
}

fn fast_tuning() -> TransportTuning {
    TransportTuning {
        reconnect_base: Duration::from_millis(50),
        reconnect_cap: Duration::from_millis(400),
        ui_wait: Duration::from_secs(1),
        background_wait: Duration::from_secs(10),
    }
}

fn side_with(rig: &HubRig, hub_id: &str, tokens: Arc<TokenStore>, owner: Arc<Owner>) -> Side {
    let queue = SerialQueue::new("test client");
    let notices = Arc::new(LinkNotices::default());
    let client: Arc<dyn LinkClientApi> = LinkClient::new(super::runtime(), ClientTuning::default(), "test");
    let t = NetworkTransport::new(
        client,
        NetworkConfig { hub_id: hub_id.into(), hub_name: "Test Hub".into(), client_name: "Tester".into(), ui_thread: None, tuning: fast_tuning() },
        Arc::clone(&tokens),
        Arc::clone(&notices),
        queue.clone(),
    );
    let w: Weak<dyn TransportOwner> = Arc::downgrade(&owner) as Weak<dyn TransportOwner>;
    t.set_owner(Some(w));
    let sink = Arc::new(Sink::default());
    t.set_sink(Some(sink.clone() as Arc<dyn NotificationSink>));
    let tt = Arc::clone(&t);
    queue.sync(move || tt.bind(FIXTURE_SERIAL)).unwrap();
    t.connect(rig.endpoint());
    Side { queue, notices, owner, sink, t }
}

fn side(rig: &HubRig) -> Side {
    side_with(rig, &rig.id(), Arc::new(TokenStore::in_memory()), Arc::new(Owner::default()))
}

fn connected(s: &Side) -> bool {
    wait_until(WAIT, || s.t.is_connected())
}

// ── The session ──

#[test]
fn an_open_hub_is_ready_at_once_and_lists_its_device() {
    let rig = hub_rig(AuthMode::None);
    let client = LinkClient::new(super::runtime(), ClientTuning::default(), "test");
    client.connect(&rig.endpoint(), "Tester", Box::new(|_| None));
    assert!(wait_until(WAIT, || client.state() == ClientState::Ready));
    assert!(wait_until(WAIT, || client.devices().iter().any(|d| d.serial == FIXTURE_SERIAL)));
    // The courtesy pair taught the client its session id, for echo suppression.
    assert_ne!(client.session_id(), 0);
    assert_eq!(client.role(), Some(Role::Admin));
    assert_eq!(client.hub_info().map(|h| h.id), Some(rig.id()));
    assert!(client.capabilities().iter().any(|c| c == "lock"));
    client.disconnect();
    assert!(wait_until(WAIT, || client.state().is_down()));
}

#[test]
fn a_bound_device_on_an_open_hub_connects_without_a_prompt() {
    let rig = hub_rig(AuthMode::None);
    let s = side(&rig);
    assert!(connected(&s));
    assert_eq!(s.owner.prompts.load(Ordering::SeqCst), 0);
    let sel = s.t.selected().unwrap();
    assert_eq!(sel.serial, FIXTURE_SERIAL);
    assert!(sel.online);
    assert_eq!(sel.name.as_deref(), Some("Fixture DSPi"));
    assert_ne!(s.t.session(), 0);
    assert!(s.t.caps().is_remote);
}

#[test]
fn a_pin_hub_pairs_once_then_comes_back_with_its_token() {
    let rig = hub_rig(AuthMode::Pin);
    let auth = Arc::clone(&rig.hub.auth);
    let tokens = Arc::new(TokenStore::in_memory());
    let owner = Owner::answering(move || Some(auth.begin_pairing()));
    let s = side_with(&rig, &rig.id(), Arc::clone(&tokens), owner);
    assert!(connected(&s));
    assert_eq!(s.owner.prompts.load(Ordering::SeqCst), 1);
    let req = s.owner.last_request.lock().unwrap().clone().unwrap();
    assert_eq!(req.hub_id, rig.id());
    assert!(!req.pin_source_fixed, "a Console hub shows a PIN in a pairing window");
    assert!(tokens.has_token(&rig.id()), "the token is kept under the hub id");
    assert_eq!(rig.hub.auth.clients().len(), 1);
    drop(s);

    // A second run with the same store re-authenticates without a prompt.
    let again = side_with(&rig, &rig.id(), Arc::clone(&tokens), Arc::new(Owner::default()));
    assert!(connected(&again));
    assert_eq!(again.owner.prompts.load(Ordering::SeqCst), 0);
    assert_eq!(rig.hub.auth.clients().len(), 1, "no second pairing");
}

#[test]
fn a_refused_token_asks_for_a_pin_again() {
    let rig = hub_rig(AuthMode::Pin);
    let tokens = Arc::new(TokenStore::in_memory());
    tokens.set_token(&rig.id(), "not-a-token");
    let auth = Arc::clone(&rig.hub.auth);
    let owner = Owner::answering(move || Some(auth.begin_pairing()));
    let s = side_with(&rig, &rig.id(), Arc::clone(&tokens), owner);
    assert!(connected(&s));
    assert_eq!(s.owner.prompts.load(Ordering::SeqCst), 1);
    assert_ne!(tokens.token(&rig.id()).as_deref(), Some("not-a-token"));
}

#[test]
fn a_token_is_offered_only_to_the_hub_that_issued_it() {
    // A host answering at the address claims another hub's id: the token
    // stored for the hub we meant is not offered to it.
    let rig = hub_rig(AuthMode::Pin);
    let tokens = Arc::new(TokenStore::in_memory());
    tokens.set_token("some-other-hub", "secret");
    let owner = Owner::answering(|| None);
    let s = side_with(&rig, "some-other-hub", Arc::clone(&tokens), owner);
    assert!(wait_until(WAIT, || s.owner.prompts.load(Ordering::SeqCst) == 1));
    assert!(wait_until(WAIT, || s.owner.cancelled.load(Ordering::SeqCst) == 1));
    assert!(!s.t.is_connected());
    assert!(!s.t.wants_connection(), "a cancelled prompt gives the connection up");
}

#[test]
fn a_wrong_pin_asks_again() {
    let rig = hub_rig(AuthMode::Pin);
    let auth = Arc::clone(&rig.hub.auth);
    let tries = Arc::new(AtomicU32::new(0));
    let t2 = Arc::clone(&tries);
    let owner = Owner::answering(move || {
        let pin = auth.begin_pairing();
        if t2.fetch_add(1, Ordering::SeqCst) == 0 {
            // One digit off.
            let wrong: String = pin.chars().map(|c| if c == '9' { '0' } else { ((c as u8) + 1) as char }).collect();
            Some(wrong)
        } else {
            Some(pin)
        }
    });
    let s = side_with(&rig, &rig.id(), Arc::new(TokenStore::in_memory()), owner);
    assert!(connected(&s));
    assert_eq!(s.owner.prompts.load(Ordering::SeqCst), 2);
}

// ── Commands ──

#[test]
fn commands_and_bulk_go_through_the_hub() {
    let rig = hub_rig(AuthMode::None);
    let s = side(&rig);
    assert!(connected(&s));
    let serial = s.t.exec(&CmdRequest::get(&vc::SYS::SERIAL, 0, 16)).unwrap();
    assert!(serial.starts_with(FIXTURE_SERIAL.as_bytes()));
    let mut name = b"Studio".to_vec();
    name.resize(32, 0);
    assert_eq!(s.t.exec(&CmdRequest::set(&vc::SYS::DEVICE_NAME, 0, &name)), Ok(vec![]));
    let back = s.t.exec(&CmdRequest::get(&vc::SYS::DEVICE_NAME, 0, 32)).unwrap();
    assert!(back.starts_with(b"Studio"));

    let blob = rig.device.blob();
    assert_eq!(s.t.read_bulk(blob.len()).unwrap(), blob, "the whole image, from the snapshot or one STORE.ALL_PARAMS");
    assert_eq!(s.t.read_bulk(16).unwrap(), blob[..16].to_vec(), "truncated to what was asked");
}

#[test]
fn what_must_never_reach_a_hub_is_refused_locally() {
    let rig = hub_rig(AuthMode::None);
    let s = side(&rig);
    assert!(connected(&s));
    assert_eq!(s.t.exec(&CmdRequest::set(&vc::SYS::ENTER_BOOTLOADER, 0, &[])), Err(VcStatus::Denied));
    assert_eq!(s.t.exec(&CmdRequest::get(&vc::SYS::SERIAL, 0, 0)), Err(VcStatus::VcLength));
    assert_eq!(s.t.enter_legacy_bootloader(), VcStatus::Unsupported);
}

#[test]
fn a_ui_thread_caller_with_no_session_is_answered_at_once() {
    let rig = hub_rig(AuthMode::None);
    let queue = SerialQueue::new("test client");
    let client: Arc<dyn LinkClientApi> = LinkClient::new(super::runtime(), ClientTuning::default(), "test");
    let t = NetworkTransport::new(
        client,
        NetworkConfig {
            hub_id: rig.id(),
            hub_name: "Test Hub".into(),
            client_name: "Tester".into(),
            ui_thread: Some(std::thread::current().id()),
            tuning: fast_tuning(),
        },
        Arc::new(TokenStore::in_memory()),
        Arc::new(LinkNotices::default()),
        queue.clone(),
    );
    let started = Instant::now();
    assert_eq!(t.exec(&CmdRequest::get(&vc::SYS::SERIAL, 0, 16)), Err(VcStatus::NoDevice));
    assert!(started.elapsed() < Duration::from_millis(100));
    queue.stop();
}

// ── Notifications ──

/// A NOTIFY_EVT_RTA_CONFIG for `config`, host-written, firmware seq `seq`.
fn rta_config_packet(config: crate::rta::RtaConfig, seq: u8) -> Vec<u8> {
    let mut p = vec![0x02, 0x0D, 0, seq];
    p.extend_from_slice(&config.encode());
    p.push(1);
    p
}

fn cfg(tap: u8, mask: u16) -> crate::rta::RtaConfig {
    crate::rta::RtaConfig { tap, mask, fft_order: 10, avg_ms: 0, peak_decay_db_s: 20 }
}

#[test]
fn notifications_carry_the_writer_so_a_console_knows_its_own_echo() {
    let rig = hub_rig(AuthMode::None);
    let a = side(&rig);
    let b = side(&rig);
    assert!(connected(&a) && connected(&b));
    assert_ne!(a.t.session(), b.t.session());
    let theirs = cfg(1, 0b11);
    assert_eq!(a.t.exec(&CmdRequest::set(&vc::MEAS::RTA_CONFIG, 0, &theirs.encode())), Ok(vec![]));
    let packet = rta_config_packet(theirs, 1);
    assert_eq!(rig.hub.ingest(&packet), a.t.session(), "the hub attributes the event to A's write");
    for s in [&a, &b] {
        assert!(wait_until(WAIT, || !s.sink.delivered.lock().unwrap().is_empty()));
        let (p, origin) = s.sink.delivered.lock().unwrap()[0].clone();
        assert_eq!(p, packet);
        assert_eq!(origin, a.t.session());
    }
    assert!(is_own_write(a.t.session(), a.t.session()));
    assert!(!is_own_write(a.t.session(), b.t.session()));
}

#[test]
fn a_firmware_sequence_gap_resyncs_the_whole_state() {
    let rig = hub_rig(AuthMode::None);
    let s = side(&rig);
    assert!(connected(&s));
    rig.hub.ingest(&rta_config_packet(cfg(0, 1), 1));
    assert!(wait_until(WAIT, || s.sink.delivered.lock().unwrap().len() == 1));
    // seq 2 and 3 lost.
    rig.hub.ingest(&rta_config_packet(cfg(0, 1), 4));
    assert!(wait_until(WAIT, || s
        .sink
        .delivered
        .lock()
        .unwrap()
        .iter()
        .any(|(p, o)| p.as_slice() == super::network::SYNTHETIC_BULK_INVALIDATED && *o == 0)));
}

/// Two consoles on one hub share the analyser (rta_sharing_spec.md): the
/// last to push drives, the other follows and shows who drives, and Take
/// Control hands it back.
#[test]
fn two_consoles_share_the_analyser() {
    let rig = hub_rig(AuthMode::None);
    let a = side(&rig);
    let b = side(&rig);
    assert!(connected(&a) && connected(&b));
    let (rta_a, rta_b) = (crate::rta::RtaHub::default(), crate::rta::RtaHub::default());
    let changes = Arc::new(AtomicU32::new(0));
    let c2 = Arc::clone(&changes);
    rta_b.set_sharing_listener(Some(Arc::new(move || {
        c2.fetch_add(1, Ordering::SeqCst);
    })));
    // Each console's views ask for something different.
    let (mine_a, mine_b) = (cfg(1, 0b0011), cfg(0, 0b0001));
    rta_a.own_for_test(mine_a);
    rta_b.own_for_test(mine_b);
    // A pushes; the device announces it.
    assert_eq!(a.t.exec(&CmdRequest::set(&vc::MEAS::RTA_CONFIG, 0, &mine_a.encode())), Ok(vec![]));
    rig.hub.ingest(&rta_config_packet(mine_a, 1));
    for (side, rta) in [(&a, &rta_a), (&b, &rta_b)] {
        assert!(wait_until(WAIT, || !side.sink.delivered.lock().unwrap().is_empty()));
        let (p, origin) = side.sink.delivered.lock().unwrap()[0].clone();
        let (config, _) = crate::rta::RtaConfig::from_notification(&p).unwrap();
        rta.announced_from(config, is_own_write(origin, side.t.session()), origin);
    }
    // A drives; B follows A's tap and channels and knows who drives.
    assert!(!rta_a.sharing_state().following);
    let st = rta_b.sharing_state();
    assert!(st.following);
    assert_eq!((st.tap, st.mask), (mine_a.tap, mine_a.mask));
    assert_eq!(st.origin, a.t.session());
    assert_eq!(changes.load(Ordering::SeqCst), 1, "one change for the UI, not one per tick");
    // Showing the same selection again does not take control.
    rta_b.own_for_test(mine_b);
    assert!(rta_b.sharing_state().following);
    // Take Control.
    rta_b.take_control();
    assert!(!rta_b.sharing_state().following);
    assert_eq!(changes.load(Ordering::SeqCst), 2);
}

// ── The device lock ──

#[test]
fn the_lock_shuts_a_second_console_out_until_released() {
    let rig = hub_rig(AuthMode::None);
    let a = side(&rig);
    let b = side(&rig);
    assert!(connected(&a) && connected(&b));
    let volume = CmdRequest::set(&vc::ROUTE::MASTER_VOLUME, 0, &[0, 0, 0, 0]);
    let ta: Arc<dyn Transport> = a.t.clone();
    let tb: Arc<dyn Transport> = b.t.clone();
    let held = super::lock::acquire(&ta, "Saving preset", Duration::from_secs(5)).expect("A gets the lock");
    assert_eq!(a.t.exec(&volume), Ok(vec![]), "the holder writes");
    assert_eq!(b.t.exec(&volume), Err(VcStatus::Locked));
    assert_eq!(b.notices.lock_notice().map(|n| n.text).as_deref(), Some(lock_text::LOCKED));
    assert!(super::lock::acquire(&tb, "x", Duration::from_secs(5)).is_none());
    assert_eq!(b.notices.last_refusal(), lock_text::LOCKED);
    drop(held);
    assert!(wait_until(WAIT, || b.t.exec(&volume).is_ok()), "released on the transport it was taken on");
    assert!(super::lock::with_device_lock(&tb, "x", Duration::from_secs(5), || ()).is_some());
}

#[test]
fn a_viewer_is_denied_the_lock_with_its_own_message() {
    let rig = hub_rig(AuthMode::Pin);
    let auth = Arc::clone(&rig.hub.auth);
    let owner = Owner::answering(move || Some(auth.begin_pairing()));
    let s = side_with(&rig, &rig.id(), Arc::new(TokenStore::in_memory()), owner);
    assert!(connected(&s));
    let cid = rig.hub.auth.clients()[0].cid;
    rig.hub.auth.set_role(cid, Role::Viewer);
    let t: Arc<dyn Transport> = s.t.clone();
    assert!(wait_until(WAIT, || super::lock::acquire(&t, "x", Duration::from_secs(5)).is_none()));
    assert_eq!(s.notices.last_refusal(), lock_text::DENIED);
}

// ── Losing and regaining the hub ──

#[test]
fn the_transport_comes_back_after_the_hub_restarts() {
    let rig = hub_rig(AuthMode::None);
    let s = side(&rig);
    assert!(connected(&s));
    let generation = s.t.generation();
    rig.server.stop();
    assert!(wait_until(WAIT, || !s.t.is_connected()));
    assert!(s.t.wants_connection(), "4003 (shutting down) is retried");
    assert_eq!(rig.server.start(rig.port).unwrap(), rig.port);
    assert!(connected(&s));
    assert!(s.t.generation() > generation, "a new connection is a new generation");
    assert!(s.t.exec(&CmdRequest::get(&vc::SYS::SERIAL, 0, 16)).is_ok());
}

#[test]
fn a_revoked_console_forgets_its_token_and_asks_again() {
    let rig = hub_rig(AuthMode::Pin);
    let auth = Arc::clone(&rig.hub.auth);
    let answers = Arc::new(AtomicU32::new(0));
    let n = Arc::clone(&answers);
    // Pairs the first time; cancels when asked again after the revoke.
    let owner = Owner::answering(move || (n.fetch_add(1, Ordering::SeqCst) == 0).then(|| auth.begin_pairing()));
    let tokens = Arc::new(TokenStore::in_memory());
    let s = side_with(&rig, &rig.id(), Arc::clone(&tokens), owner);
    assert!(connected(&s));
    assert!(tokens.has_token(&rig.id()));
    let cid = rig.hub.auth.clients()[0].cid;
    assert!(rig.hub.auth.revoke(cid));
    assert!(wait_until(WAIT, || s.t.client().last_close_code() == Some(4002)));
    assert!(wait_until(WAIT, || !tokens.has_token(&rig.id())), "a revoked token is forgotten");
    assert!(wait_until(WAIT, || s.owner.prompts.load(Ordering::SeqCst) == 2), "the next connection asks for a PIN");
    assert!(wait_until(WAIT, || s.owner.cancelled.load(Ordering::SeqCst) == 1));
    assert!(!s.t.is_connected());
}

#[test]
fn requiring_pairing_closes_an_open_session_and_asks_for_a_pin() {
    let rig = hub_rig(AuthMode::None);
    let owner = Owner::answering(|| None);
    let s = side_with(&rig, &rig.id(), Arc::new(TokenStore::in_memory()), owner);
    assert!(connected(&s));
    rig.hub.auth.set_auth_mode(AuthMode::Pin);
    assert!(wait_until(WAIT, || !s.t.is_connected()));
    assert!(wait_until(WAIT, || s.owner.prompts.load(Ordering::SeqCst) == 1));
}

#[test]
fn pending_requests_fail_when_the_session_ends() {
    let rig = hub_rig(AuthMode::None);
    let s = side(&rig);
    assert!(connected(&s));
    s.t.disconnect();
    assert!(wait_until(WAIT, || s.t.is_session_down()));
    assert_eq!(s.t.exec(&CmdRequest::get(&vc::SYS::SERIAL, 0, 16)), Err(VcStatus::NoDevice));
    // The flag follows on the client queue.
    assert!(wait_until(WAIT, || !s.t.is_connected()));
}

#[test]
fn an_unknown_device_is_listed_but_not_connected() {
    let rig = hub_rig(AuthMode::None);
    let queue = SerialQueue::new("test client");
    let client: Arc<dyn LinkClientApi> = LinkClient::new(super::runtime(), ClientTuning::default(), "test");
    let t = NetworkTransport::new(
        client,
        NetworkConfig { hub_id: rig.id(), hub_name: "Test Hub".into(), client_name: "Tester".into(), ui_thread: None, tuning: fast_tuning() },
        Arc::new(TokenStore::in_memory()),
        Arc::new(LinkNotices::default()),
        queue.clone(),
    );
    let tt = Arc::clone(&t);
    queue.sync(move || tt.bind("NOT-ON-THIS-HUB")).unwrap();
    t.connect(rig.endpoint());
    assert!(wait_until(WAIT, || t.client().state() == ClientState::Ready));
    assert!(wait_until(WAIT, || t.remote_devices().iter().any(|d| d.serial == FIXTURE_SERIAL)));
    let sel = t.selected().unwrap();
    assert_eq!(sel.handle, super::network::PLACEHOLDER_HANDLE, "the selection stays on the device asked for");
    assert!(!t.is_connected());
    t.disconnect();
    queue.flush();
    queue.stop();
}
