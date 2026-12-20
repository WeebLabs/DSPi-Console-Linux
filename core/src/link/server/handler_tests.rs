//! The session handler driven with decoded input and asserted on what it
//! emits; no socket. Ports of the macOS `LinkSessionHandlerTests` and the
//! Windows `LinkSessionHandlerTests` where they apply.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::handler::*;
use crate::link::frames::{CmdRequest, CmdResponse, Direction, Frame, FwDataAck, FwDataFrame};
use crate::link::hub::auth::AuthStore;
use crate::link::hub::clock::SystemClock;
use crate::link::hub::device::cmd;
use crate::link::hub::device::fake::FakeHubDevice;
use crate::link::hub::poll::PollConfig;
use crate::link::hub::{HubConfig, LinkHub, SessionCallbacks};
use crate::link::messages::{AuthMode, Message};
use crate::link::policy::{Policy, Role};
use crate::link::status::LinkStatus;

struct Sink {
    out: Arc<Mutex<Vec<Outbound>>>,
}

impl Sink {
    fn new() -> (Sink, Emit) {
        let out = Arc::new(Mutex::new(Vec::new()));
        let o = Arc::clone(&out);
        (Sink { out }, Arc::new(move |m| o.lock().unwrap().push(m)))
    }
    fn all(&self) -> Vec<Outbound> {
        self.out.lock().unwrap().clone()
    }
    fn messages(&self) -> Vec<Value> {
        self.all().into_iter().filter_map(|o| if let Outbound::Text(t) = o { serde_json::from_str(&t).ok() } else { None }).collect()
    }
    fn last_of(&self, t: &str) -> Option<Value> {
        self.messages().into_iter().rev().find(|m| m["t"] == t)
    }
    fn last_ok(&self) -> Option<Value> {
        self.last_of("ok")
    }
    fn last_err(&self) -> Option<Value> {
        self.last_of("err")
    }
    fn closes(&self) -> Vec<u16> {
        self.all().into_iter().filter_map(|o| if let Outbound::Close(c) = o { Some(c) } else { None }).collect()
    }
    fn frames(&self) -> Vec<Frame> {
        self.all().into_iter().filter_map(|o| if let Outbound::Binary(b) = o { Frame::decode(&b).ok() } else { None }).collect()
    }
    fn responses(&self) -> Vec<CmdResponse> {
        self.frames().into_iter().filter_map(|f| if let Frame::CmdResponse(r) = f { Some(r) } else { None }).collect()
    }
    fn binary_count(&self) -> usize {
        self.all().iter().filter(|o| matches!(o, Outbound::Binary(_))).count()
    }
}

fn hub_with(mode: AuthMode) -> Arc<LinkHub> {
    let auth = Arc::new(AuthStore::open(None, Arc::new(SystemClock)));
    auth.set_auth_mode(mode);
    let config = HubConfig { poll: PollConfig { drive_with_thread: false, ..PollConfig::default() }, ..HubConfig::default() };
    LinkHub::new(Policy::shared(), auth, config)
}

fn handler(hub: &Arc<LinkHub>) -> (SessionHandler, Sink) {
    let (sink, emit) = Sink::new();
    let config = HandlerConfig { app_version: "1.1.7".into(), web: true };
    (SessionHandler::inline(Arc::clone(hub), "192.168.1.5", config, emit), sink)
}

fn send(h: &SessionHandler, v: Value) {
    h.receive_text(&v.to_string());
}

fn hello(h: &SessionHandler) {
    send(h, json!({"t": "hello", "proto": {"major": 1, "minor": 3}, "client": {"name": "Phone"}}));
}

/// An admin session under open access.
fn authed_admin() -> (Arc<LinkHub>, SessionHandler, Sink) {
    let hub = hub_with(AuthMode::None);
    let (h, sink) = handler(&hub);
    hello(&h);
    assert!(h.is_authenticated());
    (hub, h, sink)
}

fn wait_until(mut f: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    f()
}

fn levels(tag: u16, handle: u8, w_length: u16) -> Vec<u8> {
    Frame::CmdRequest(CmdRequest::for_command(tag, handle, cmd::MEAS_LEVELS, Direction::Get, 0, w_length, vec![])).encode().unwrap()
}

/// A gate a device read waits on, so a command can be held at the device.
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<u32>, Condvar)>);

impl Gate {
    fn wait(&self) {
        let (m, c) = &*self.0;
        let mut n = m.lock().unwrap();
        while *n == 0 {
            n = c.wait(n).unwrap();
        }
        *n -= 1;
    }
    fn signal(&self, k: u32) {
        let (m, c) = &*self.0;
        *m.lock().unwrap() += k;
        c.notify_all();
    }
}

fn gated_device(gate: &Gate) -> Arc<FakeHubDevice> {
    let d = FakeHubDevice::new("E46058388B1A2E2C");
    let g = gate.clone();
    d.set_handler(move |req| {
        if req.command_id() == cmd::MEAS_LEVELS {
            g.wait();
            return Some(CmdResponse { tag: req.tag, status: LinkStatus::OK, payload: vec![1] });
        }
        None
    });
    d
}

// ── Hello ──

#[test]
fn hello_returns_hub_hello_with_caps() {
    let hub = hub_with(AuthMode::Pin);
    let (h, sink) = handler(&hub);
    hello(&h);
    let m = sink.last_of("hello").unwrap();
    assert_eq!(m["hub"]["kind"], "console");
    assert_eq!(m["hub"]["version"], "1.1.7");
    assert_eq!(m["hub"]["id"], hub.auth.hub_id());
    assert_eq!(m["auth"], "pin");
    assert_eq!(m["pin_source"], "window");
    assert_eq!(m["proto"], json!({"major": 1, "minor": 3}));
    let caps: Vec<&str> = m["caps"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
    assert_eq!(caps, ["cmd", "notify", "poll", "snapshot", "lock", "rename", "web"]);
    assert_eq!(m["limits"], json!({"max_frame": 65536, "max_payload": 8192, "max_inflight": 8, "poll_max_hz": 20, "poll_budget_bps": 200000}));
    assert!(m.get("id").is_none(), "hello carries no id");
    assert!(!h.is_authenticated());
}

#[test]
fn open_access_opens_an_admin_session_on_hello() {
    let hub = hub_with(AuthMode::None);
    let (h, sink) = handler(&hub);
    hello(&h);
    assert!(sink.last_of("hello").unwrap().get("pin_source").is_none(), "pin_source only in pin mode");
    assert_eq!(h.session().unwrap().role(), Role::Admin);
    assert_eq!(hub.remote_session_count(), 1);
    // A courtesy auth.pair answers with that session, still admin.
    let sid = h.session().unwrap().id();
    send(&h, json!({"t": "auth.pair", "id": 7, "pin": "000000", "name": "x"}));
    let ok = sink.last_ok().unwrap();
    assert_eq!(ok["id"], 7);
    assert_eq!(ok["session"], sid as i64);
    assert_eq!(ok["role"], "admin");
    assert_eq!(hub.remote_session_count(), 1);
}

#[test]
fn malformed_json_closes() {
    let hub = hub_with(AuthMode::Pin);
    let (h, sink) = handler(&hub);
    h.receive_text("{not json");
    assert_eq!(sink.closes(), vec![4000]);
}

#[test]
fn a_malformed_request_with_an_id_answers_bad_request() {
    let (_hub, h, sink) = authed_admin();
    send(&h, json!({"t": "lock.acquire", "id": 9, "handle": "zero"}));
    let e = sink.last_err().unwrap();
    assert_eq!(e["code"], "bad_request");
    assert_eq!(e["id"], 9);
    assert!(sink.closes().is_empty());
    send(&h, json!({"t": "hello", "proto": "x"}));
    assert_eq!(sink.closes(), vec![4000], "a bad hello is a protocol error");
}

// ── Auth gating ──

#[test]
fn command_before_auth_is_rejected() {
    let hub = hub_with(AuthMode::Pin);
    let (h, sink) = handler(&hub);
    send(&h, json!({"t": "device.list", "id": 1}));
    let e = sink.last_err().unwrap();
    assert_eq!(e["code"], "unauthenticated");
    assert_eq!(e["id"], 1);
    // An event wants no answer.
    let before = sink.all().len();
    send(&h, json!({"t": "device.removed", "handle": 1}));
    assert_eq!(sink.all().len(), before);
}

#[test]
fn binary_before_auth_is_dropped() {
    let hub = hub_with(AuthMode::Pin);
    let (h, sink) = handler(&hub);
    h.receive_binary(&levels(1, 0, 4));
    assert_eq!(sink.binary_count(), 0, "no data-plane traffic before auth");
}

// ── Pairing ──

#[test]
fn pair_with_correct_pin_opens_session() {
    let hub = hub_with(AuthMode::Pin);
    let (h, sink) = handler(&hub);
    hello(&h);
    let pin = hub.auth.begin_pairing();
    send(&h, json!({"t": "auth.pair", "id": 1, "pin": pin, "name": "Phone", "role": "control"}));
    let ok = sink.last_ok().unwrap();
    assert_eq!(ok["id"], 1);
    assert_eq!(ok["role"], "control");
    assert!(ok["token"].as_str().is_some_and(|t| !t.is_empty()), "pairing returns a token");
    assert_eq!(ok["policy"]["denied"], json!([]));
    assert!(h.is_authenticated());
    assert_eq!(hub.auth.active_pin(), None, "the PIN is spent");
}

#[test]
fn pair_with_wrong_pin_fails() {
    let hub = hub_with(AuthMode::Pin);
    let _ = hub.auth.begin_pairing();
    let (h, sink) = handler(&hub);
    send(&h, json!({"t": "auth.pair", "id": 1, "pin": "000000", "name": "Phone", "role": "control"}));
    assert_eq!(sink.last_err().unwrap()["code"], "unauthenticated");
    assert!(!h.is_authenticated());
}

#[test]
fn repeated_failures_close_with_4001() {
    let hub = hub_with(AuthMode::Pin);
    let (h, sink) = handler(&hub);
    for id in 0..12 {
        send(&h, json!({"t": "auth.token", "id": id, "token": "bm9wZQ"}));
        if !sink.closes().is_empty() {
            break;
        }
    }
    assert_eq!(sink.closes(), vec![4001], "closed once the address reached the failure limit");
    assert_eq!(sink.last_err().unwrap()["code"], "unauthenticated");
}

fn token_for(hub: &Arc<LinkHub>, role: &str) -> String {
    let (h, sink) = handler(hub);
    let pin = hub.auth.begin_pairing();
    send(&h, json!({"t": "auth.pair", "id": 1, "pin": pin, "name": "Phone", "role": role}));
    let token = sink.last_ok().unwrap()["token"].as_str().unwrap().to_string();
    h.connection_closed();
    token
}

#[test]
fn token_reauthenticates() {
    let hub = hub_with(AuthMode::Pin);
    let token = token_for(&hub, "control");
    let (h, sink) = handler(&hub);
    hello(&h);
    send(&h, json!({"t": "auth.token", "id": 2, "token": token}));
    let ok = sink.last_ok().unwrap();
    assert_eq!(ok["id"], 2);
    assert_eq!(ok["role"], "control");
    assert!(ok.get("token").is_none(), "no new token on re-auth");
    assert!(h.is_authenticated());
}

#[test]
fn viewer_auth_ok_lists_denied_control_commands() {
    let hub = hub_with(AuthMode::Pin);
    let (h, sink) = handler(&hub);
    let pin = hub.auth.begin_pairing();
    send(&h, json!({"t": "auth.pair", "id": 1, "pin": pin, "name": "Viewer", "role": "viewer"}));
    let ok = sink.last_ok().unwrap();
    assert_eq!(ok["role"], "viewer");
    let denied = ok["policy"]["denied_ids"].as_array().unwrap();
    assert!(!denied.is_empty());
    let expected: Vec<Value> = hub.policy.denied_ids(Role::Viewer).iter().map(|p| json!([p[0], p[1]])).collect();
    assert_eq!(denied, &expected);
}

#[test]
fn same_client_token_keeps_its_session() {
    let hub = hub_with(AuthMode::Pin);
    let token = token_for(&hub, "control");
    let (h, sink) = handler(&hub);
    send(&h, json!({"t": "auth.token", "id": 1, "token": token}));
    let first = h.session().unwrap();
    send(&h, json!({"t": "auth.token", "id": 2, "token": token}));
    assert!(Arc::ptr_eq(&first, &h.session().unwrap()));
    assert_eq!(sink.last_ok().unwrap()["session"], first.id() as i64);
    assert_eq!(hub.remote_session_count(), 1);
}

#[test]
fn second_authentication_as_another_client_closes_the_first_session() {
    let hub = hub_with(AuthMode::Pin);
    let a = token_for(&hub, "control");
    let b = token_for(&hub, "viewer");
    let (h, _sink) = handler(&hub);
    send(&h, json!({"t": "auth.token", "id": 1, "token": a}));
    let first = h.session().unwrap().id();
    send(&h, json!({"t": "auth.token", "id": 2, "token": b}));
    let second = h.session().unwrap();
    assert_ne!(first, second.id());
    assert!(hub.session(first).is_none(), "the first session is closed");
    assert_eq!(second.role(), Role::Viewer);
    assert_eq!(hub.remote_session_count(), 1);
}

#[test]
fn revoked_client_is_closed_with_4002() {
    let hub = hub_with(AuthMode::Pin);
    let token = token_for(&hub, "control");
    let (h, sink) = handler(&hub);
    send(&h, json!({"t": "auth.token", "id": 1, "token": token}));
    let cid = hub.auth.clients()[0].cid;
    hub.auth.revoke(cid);
    assert_eq!(sink.closes(), vec![4002]);
    assert!(!h.is_authenticated());
    assert_eq!(hub.remote_session_count(), 0);
}

#[test]
fn revocation_from_another_thread_runs_on_the_dispatcher() {
    let hub = hub_with(AuthMode::Pin);
    let token = token_for(&hub, "control");
    let (sink, emit) = Sink::new();
    let queued: Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>> = Arc::new(Mutex::new(Vec::new()));
    let q = Arc::clone(&queued);
    let perform: Perform = Arc::new(move |f| q.lock().unwrap().push(f));
    let h = SessionHandler::new(Arc::clone(&hub), "192.168.1.5", HandlerConfig::default(), emit, perform);
    send(&h, json!({"t": "auth.token", "id": 1, "token": token}));
    let cid = hub.auth.clients()[0].cid;
    let hub2 = Arc::clone(&hub);
    std::thread::spawn(move || hub2.auth.revoke(cid)).join().unwrap();
    assert!(sink.closes().is_empty(), "nothing until the dispatcher runs it");
    for f in queued.lock().unwrap().drain(..) {
        f();
    }
    assert_eq!(sink.closes(), vec![4002]);
    assert!(!h.is_authenticated());
}

#[test]
fn requiring_pairing_closes_an_open_access_connection_with_4002() {
    let (hub, h, sink) = authed_admin();
    hub.auth.set_auth_mode(AuthMode::Pin);
    assert_eq!(sink.closes(), vec![4002]);
    assert!(!h.is_authenticated());
}

#[test]
fn open_access_reauth_keeps_the_session_admin_and_its_lock() {
    let (hub, h, sink) = authed_admin();
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    let handle = hub.attached_handle().unwrap();
    send(&h, json!({"t": "lock.acquire", "id": 1, "handle": handle}));
    assert_eq!(sink.last_ok().unwrap()["id"], 1);
    let sid = h.session().unwrap().id();
    send(&h, json!({"t": "auth.token", "id": 2, "token": "whatever"}));
    let ok = sink.last_ok().unwrap();
    assert_eq!(ok["id"], 2);
    assert_eq!(ok["role"], "admin");
    assert_eq!(ok["session"], sid as i64);
    assert_eq!(hub.registry.device(handle).unwrap().locked_by, Some(sid), "the lock survives");
    hub.shutdown();
}

// ── Devices ──

#[test]
fn device_list_reflects_registry() {
    let (hub, h, sink) = authed_admin();
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    send(&h, json!({"t": "device.list", "id": 3}));
    let ok = sink.last_ok().unwrap();
    assert_eq!(ok["id"], 3);
    let devices = ok["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0]["serial"], "E46058388B1A2E2C");
    assert_eq!(devices[0]["state"], "online");
    hub.shutdown();
}

#[test]
fn device_events_are_pushed_to_the_session() {
    let (hub, _h, sink) = authed_admin();
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    let added = sink.last_of("device.added").unwrap();
    assert_eq!(added["device"]["serial"], "E46058388B1A2E2C");
    hub.detach_device();
    assert!(sink.last_of("device.changed").is_some_and(|m| m["device"]["state"] == "offline"));
    hub.shutdown();
}

#[test]
fn snapshot_misses_without_a_device() {
    let (_hub, h, sink) = authed_admin();
    send(&h, json!({"t": "device.snapshot", "id": 4, "handle": 0}));
    let e = sink.last_err().unwrap();
    assert_eq!(e["code"], "no_device");
    assert_eq!(e["id"], 4);
    send(&h, json!({"t": "device.snapshot", "id": 5, "handle": 300}));
    assert_eq!(sink.last_err().unwrap()["id"], 5);
}

#[test]
fn snapshot_reads_a_cold_cache() {
    let (hub, h, sink) = authed_admin();
    let d = FakeHubDevice::new("E46058388B1A2E2C");
    let blob = FakeHubDevice::blob(38, 5000);
    d.set_blob(blob.clone());
    hub.attach_device(d);
    let handle = hub.attached_handle().unwrap();
    send(&h, json!({"t": "device.snapshot", "id": 6, "handle": handle}));
    assert!(wait_until(|| sink.last_ok().is_some_and(|m| m["id"] == 6)));
    let body = &sink.last_ok().unwrap();
    assert_eq!(body["handle"], handle);
    assert_eq!(body["wire_version"], 38);
    use base64::Engine;
    let bulk = base64::engine::general_purpose::STANDARD.decode(body["bulk_b64"].as_str().unwrap()).unwrap();
    assert_eq!(bulk, blob);
    assert!(body["age_ms"].as_i64().unwrap() >= 0);
    hub.shutdown();
}

#[test]
fn rename_is_denied_to_a_viewer() {
    let hub = hub_with(AuthMode::Pin);
    let (h, sink) = handler(&hub);
    let pin = hub.auth.begin_pairing();
    send(&h, json!({"t": "auth.pair", "id": 1, "pin": pin, "name": "V", "role": "viewer"}));
    send(&h, json!({"t": "device.rename", "id": 2, "handle": 0, "name": "x"}));
    assert_eq!(sink.last_err().unwrap()["code"], "denied");
}

#[test]
fn unknown_type_after_auth_answers_unknown_type() {
    let (_hub, h, sink) = authed_admin();
    send(&h, json!({"t": "frobnicate", "id": 8}));
    let e = sink.last_err().unwrap();
    assert_eq!(e["code"], "unknown_type");
    assert_eq!(e["id"], 8);
    send(&h, json!({"t": "fw.install", "id": 9, "handle": 0, "size": 100, "sha256": "00"}));
    assert_eq!(sink.last_err().unwrap()["code"], "unknown_type", "no firmware install on this hub");
    send(&h, json!({"t": "hub.config.get", "id": 10}));
    assert_eq!(sink.last_err().unwrap()["code"], "unknown_type");
}

// ── Locks ──

fn lock_acquire(h: &SessionHandler, id: i64, handle: i64, timeout: Option<i64>) {
    let mut m = json!({"t": "lock.acquire", "id": id, "handle": handle});
    if let Some(t) = timeout {
        m["timeout_ms"] = json!(t);
    }
    send(h, m);
}

#[test]
fn lock_without_that_device_is_no_device() {
    let (hub, h, sink) = authed_admin();
    lock_acquire(&h, 1, 0, None);
    assert_eq!(sink.last_err().unwrap()["code"], "no_device");
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    lock_acquire(&h, 2, 9, None);
    assert_eq!(sink.last_err().unwrap()["code"], "no_device");
    lock_acquire(&h, 3, 300, None);
    assert_eq!(sink.last_err().unwrap()["code"], "no_device");
    hub.shutdown();
}

#[test]
fn lock_timeout_is_defaulted_capped_and_reported() {
    let (hub, h, sink) = authed_admin();
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    let handle = hub.attached_handle().unwrap() as i64;
    lock_acquire(&h, 1, handle, None);
    assert_eq!(sink.last_ok().unwrap()["timeout_ms"], 10000);
    lock_acquire(&h, 2, handle, Some(3_600_000));
    assert_eq!(sink.last_ok().unwrap()["timeout_ms"], 60000);
    send(&h, json!({"t": "lock.release", "id": 3, "handle": handle}));
    assert_eq!(sink.last_ok().unwrap()["id"], 3);
    hub.shutdown();
}

#[test]
fn negative_lock_timeout_is_rejected() {
    let (hub, h, sink) = authed_admin();
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    lock_acquire(&h, 4, hub.attached_handle().unwrap() as i64, Some(-1));
    let e = sink.last_err().unwrap();
    assert_eq!(e["code"], "bad_request");
    assert_eq!(e["msg"], "timeout_ms must not be negative");
    assert_eq!(e["field"], "timeout_ms");
    hub.shutdown();
}

#[test]
fn viewer_cannot_take_the_lock() {
    let hub = hub_with(AuthMode::Pin);
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    let (h, sink) = handler(&hub);
    let pin = hub.auth.begin_pairing();
    send(&h, json!({"t": "auth.pair", "id": 1, "pin": pin, "name": "V", "role": "viewer"}));
    lock_acquire(&h, 5, hub.attached_handle().unwrap() as i64, Some(5000));
    let e = sink.last_err().unwrap();
    assert_eq!(e["code"], "denied");
    assert_eq!(e["id"], 5);
    hub.shutdown();
}

#[test]
fn a_lock_held_elsewhere_is_locked() {
    let (hub, h, sink) = authed_admin();
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    let handle = hub.attached_handle().unwrap();
    let other = hub.open_session(Role::Control, None, None, SessionCallbacks::default());
    assert_eq!(hub.acquire_lock(other.id(), handle, Duration::from_secs(5)), LinkStatus::OK);
    lock_acquire(&h, 6, handle as i64, None);
    assert_eq!(sink.last_err().unwrap()["code"], "locked");
    hub.shutdown();
}

// ── Binary frames ──

#[test]
fn unknown_request_frame_type_answers_unsupported_with_its_tag() {
    let (_hub, h, sink) = authed_admin();
    h.receive_binary(&[0x06, 0x00, 0x34, 0x12, 0xAA, 0xBB]);
    assert_eq!(sink.responses(), vec![CmdResponse { tag: 0x1234, status: LinkStatus::UNSUPPORTED, payload: vec![] }]);
}

#[test]
fn unknown_response_type_and_garbage_are_dropped() {
    let (_hub, h, sink) = authed_admin();
    h.receive_binary(&[0x90, 0x00, 0x01, 0x00]);
    h.receive_binary(&[0x01]);
    h.receive_binary(&[0x06, 0x00]);
    assert_eq!(sink.binary_count(), 0);
}

#[test]
fn fwdata_chunk_is_refused() {
    let (_hub, h, sink) = authed_admin();
    h.receive_binary(&Frame::FwData(FwDataFrame { tag: 3, offset: 4096, data: vec![1, 2, 3] }).encode().unwrap());
    assert_eq!(sink.frames(), vec![Frame::FwDataAck(FwDataAck { tag: 3, offset: 4096, status: LinkStatus::UNSUPPORTED })]);
}

#[test]
fn malformed_command_answers_bad_frame_with_its_tag() {
    let (_hub, h, sink) = authed_admin();
    h.receive_binary(&[0x01, 0x00, 0x34, 0x12, 0x00]);
    h.receive_binary(&[0x01, 0x00, 0x35, 0x12, 0x00, 0x07, 0x10, 0x00, 0x00, 0x00, 0x02, 0x09, 0x04, 0x00]);
    let r = sink.responses();
    assert_eq!(r.iter().map(|r| (r.tag, r.status)).collect::<Vec<_>>(), vec![(0x1234, LinkStatus::BAD_FRAME), (0x1235, LinkStatus::BAD_FRAME)]);
}

#[test]
fn a_command_reaches_the_device_and_answers() {
    let (hub, h, sink) = authed_admin();
    let d = FakeHubDevice::new("E46058388B1A2E2C");
    d.set_get(cmd::MEAS_LEVELS, vec![7; 41]);
    hub.attach_device(d);
    let handle = hub.attached_handle().unwrap();
    h.receive_binary(&levels(42, handle, 41));
    assert!(wait_until(|| !sink.responses().is_empty()));
    let r = &sink.responses()[0];
    assert_eq!((r.tag, r.status), (42, LinkStatus::OK));
    assert_eq!(r.payload, vec![7; 41]);
    // Over max_payload.
    h.receive_binary(&levels(43, handle, 9000));
    assert!(wait_until(|| sink.responses().len() == 2));
    assert_eq!(sink.responses()[1].status, LinkStatus::TOO_LARGE);
    hub.shutdown();
}

#[test]
fn rejections_do_not_overtake_an_earlier_queued_command() {
    let hub = hub_with(AuthMode::None);
    let gate = Gate::default();
    hub.attach_device(gated_device(&gate));
    let (h, sink) = handler(&hub);
    hello(&h);
    let handle = hub.attached_handle().unwrap();
    h.receive_binary(&levels(1, handle, 41)); // held at the device
    h.receive_binary(&levels(2, handle, 9000)); // TOO_LARGE
    h.receive_binary(&levels(3, 9, 41)); // NO_DEVICE
    h.receive_binary(&[0x01, 0x00, 0x04, 0x00, 0x00]); // BAD_FRAME
    let other = hub.open_session(Role::Control, None, None, SessionCallbacks::default());
    assert_eq!(hub.acquire_lock(other.id(), handle, Duration::from_secs(5)), LinkStatus::OK);
    h.receive_binary(&levels(5, handle, 41)); // the router's LOCKED
    std::thread::sleep(Duration::from_millis(100));
    assert!(sink.responses().is_empty(), "nothing overtakes the read still at the device");
    gate.signal(1);
    assert!(wait_until(|| sink.responses().len() == 5));
    let r = sink.responses();
    assert_eq!(r.iter().map(|r| r.tag).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
    assert_eq!(
        r.iter().map(|r| r.status).collect::<Vec<_>>(),
        vec![LinkStatus::OK, LinkStatus::TOO_LARGE, LinkStatus::NO_DEVICE, LinkStatus::BAD_FRAME, LinkStatus::LOCKED]
    );
    hub.close_session(other.id());
    hub.shutdown();
}

#[test]
fn a_client_that_outruns_the_hub_is_closed_with_1013() {
    let hub = hub_with(AuthMode::None);
    let gate = Gate::default();
    hub.attach_device(gated_device(&gate));
    let (h, sink) = handler(&hub);
    hello(&h);
    let handle = hub.attached_handle().unwrap();
    for tag in 0..(MAX_HELD_REPLIES as u16 + 20) {
        h.receive_binary(&levels(tag, handle, 41));
    }
    assert_eq!(sink.closes(), vec![1013], "closed once, with 1013");
    assert!(sink.responses().is_empty(), "the held replies wait for the first");
    gate.signal(10_000);
    hub.shutdown();
}

// ── Polls ──

fn poll_subscribe(h: &SessionHandler, id: i64, handle: i64, len: i64) {
    send(h, json!({"t": "poll.subscribe", "id": id, "handle": handle,
                   "polls": [{"slot": 0, "req": 0x10, "val": 0, "idx": 0x0902, "len": len, "hz": 10}]}));
}

#[test]
fn poll_subscribe_checks_length_and_handle() {
    let (hub, h, sink) = authed_admin();
    poll_subscribe(&h, 2, 0, 41);
    assert_eq!(sink.last_err().unwrap()["code"], "no_device", "no device attached");
    assert_eq!(sink.last_err().unwrap()["id"], 2);
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    let handle = hub.attached_handle().unwrap() as i64;
    poll_subscribe(&h, 3, handle, 0);
    assert_eq!(sink.last_err().unwrap()["code"], "bad_request", "a zero-length GET is refused");
    assert_eq!(sink.last_err().unwrap()["id"], 3);
    poll_subscribe(&h, 4, 9, 41);
    assert_eq!(sink.last_err().unwrap()["code"], "no_device", "another handle");
    poll_subscribe(&h, 5, handle, 41);
    let ok = sink.last_ok().unwrap();
    assert_eq!(ok["id"], 5);
    assert_eq!(ok["granted"], json!([{"slot": 0, "hz": 10}]));
    send(&h, json!({"t": "poll.subscribe", "id": 6, "handle": handle,
                    "polls": [{"slot": 16, "req": 0x10, "val": 0, "idx": 0x0902, "len": 41, "hz": 10}]}));
    assert_eq!(sink.last_err().unwrap()["code"], "bad_request", "slot out of range");
    send(&h, json!({"t": "poll.subscribe", "id": 7, "handle": handle,
                    "polls": [{"slot": 1, "req": 0x10, "val": 70000, "idx": 0x0902, "len": 41, "hz": 10}]}));
    assert_eq!(sink.last_err().unwrap()["code"], "bad_request", "wValue out of range");
    send(&h, json!({"t": "poll.unsubscribe", "id": 8, "handle": handle, "slots": [0]}));
    assert_eq!(sink.last_ok().unwrap()["id"], 8);
    h.connection_closed();
    hub.shutdown();
}

#[test]
fn polls_and_notifications_reach_the_connection() {
    let (hub, h, sink) = authed_admin();
    let d = FakeHubDevice::new("E46058388B1A2E2C");
    d.set_get(cmd::MEAS_LEVELS, vec![3; 41]);
    hub.attach_device(d.clone());
    let handle = hub.attached_handle().unwrap();
    poll_subscribe(&h, 1, handle as i64, 41);
    assert_eq!(sink.last_ok().unwrap()["id"], 1);
    d.notify(&[2, 0x02, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert!(wait_until(|| sink.frames().iter().any(|f| matches!(f, Frame::Notify(n) if n.handle == handle))));
    h.connection_closed();
    hub.shutdown();
}

// ── Admin ──

#[test]
fn hub_stats_reports_sessions_uptime_and_devices() {
    let (hub, h, sink) = authed_admin();
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    send(&h, json!({"t": "hub.stats", "id": 1}));
    let body = &sink.last_ok().unwrap();
    assert_eq!(body["sessions"], 1);
    assert!(body["uptime_s"].as_u64().is_some());
    assert_eq!(body["devices"].as_array().unwrap().len(), 1);
    hub.shutdown();
}

#[test]
fn auth_list_reports_which_clients_are_online() {
    let hub = hub_with(AuthMode::Pin);
    let a = token_for(&hub, "admin");
    let _b = token_for(&hub, "viewer");
    let (h, sink) = handler(&hub);
    send(&h, json!({"t": "auth.token", "id": 1, "token": a}));
    send(&h, json!({"t": "auth.list", "id": 2}));
    let clients = sink.last_ok().unwrap()["clients"].as_array().unwrap().clone();
    assert_eq!(clients.len(), 2);
    let online: Vec<bool> = clients.iter().map(|c| c["online"].as_bool().unwrap()).collect();
    assert_eq!(online, vec![true, false]);
}

#[test]
fn admin_messages_need_the_admin_role() {
    let hub = hub_with(AuthMode::Pin);
    let token = token_for(&hub, "control");
    let (h, sink) = handler(&hub);
    send(&h, json!({"t": "auth.token", "id": 1, "token": token}));
    for (id, t) in [(2, "auth.list"), (3, "hub.stats")] {
        send(&h, json!({"t": t, "id": id}));
        let e = sink.last_err().unwrap();
        assert_eq!((e["id"].as_i64(), e["code"].as_str()), (Some(id), Some("denied")));
    }
    send(&h, json!({"t": "hub.rename", "id": 4, "name": "x"}));
    assert_eq!(sink.last_err().unwrap()["code"], "denied");
}

#[test]
fn revoking_ones_own_client_answers_then_closes() {
    let hub = hub_with(AuthMode::Pin);
    let token = token_for(&hub, "admin");
    let (h, sink) = handler(&hub);
    send(&h, json!({"t": "auth.token", "id": 1, "token": token}));
    let cid = hub.auth.clients()[0].cid;
    send(&h, json!({"t": "auth.revoke", "id": 2, "cid": cid}));
    let all = sink.all();
    let ok_at = all.iter().position(|o| matches!(o, Outbound::Text(t) if t.contains("\"ok\"") && t.contains("\"id\":2"))).unwrap();
    let close_at = all.iter().position(|o| *o == Outbound::Close(4002)).unwrap();
    assert!(ok_at < close_at);
    assert!(hub.auth.clients().is_empty());
}

#[test]
fn set_role_applies_to_the_live_session() {
    let hub = hub_with(AuthMode::Pin);
    let admin = token_for(&hub, "admin");
    let other = token_for(&hub, "control");
    let (h, sink) = handler(&hub);
    send(&h, json!({"t": "auth.token", "id": 1, "token": admin}));
    let (h2, _s2) = handler(&hub);
    send(&h2, json!({"t": "auth.token", "id": 1, "token": other}));
    let cid = h2.session().unwrap().client_id().unwrap();
    send(&h, json!({"t": "auth.set_role", "id": 2, "cid": cid, "role": "viewer"}));
    assert_eq!(sink.last_ok().unwrap()["id"], 2);
    assert_eq!(h2.session().unwrap().role(), Role::Viewer);
}

#[test]
fn hub_rename_trims_and_refuses_empty() {
    let (hub, h, sink) = authed_admin();
    send(&h, json!({"t": "hub.rename", "id": 1, "name": "  Studio  "}));
    assert_eq!(sink.last_ok().unwrap()["id"], 1);
    assert_eq!(hub.auth.hub_name(), "Studio");
    send(&h, json!({"t": "hub.rename", "id": 2, "name": "   "}));
    let e = sink.last_err().unwrap();
    assert_eq!((e["code"].as_str(), e["field"].as_str()), (Some("bad_request"), Some("name")));
    assert_eq!(hub.auth.hub_name(), "Studio");
}

#[test]
fn connection_closed_releases_the_session_and_lock() {
    let (hub, h, _sink) = authed_admin();
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    let handle = hub.attached_handle().unwrap();
    lock_acquire(&h, 1, handle as i64, None);
    assert!(hub.registry.device(handle).unwrap().locked_by.is_some());
    h.connection_closed();
    assert_eq!(hub.remote_session_count(), 0);
    assert_eq!(hub.registry.device(handle).unwrap().locked_by, None);
    hub.shutdown();
}

#[test]
fn messages_round_trip_through_the_message_codec() {
    // Every reply the handler writes decodes as a Link message.
    let (hub, h, sink) = authed_admin();
    hub.attach_device(FakeHubDevice::new("E46058388B1A2E2C"));
    send(&h, json!({"t": "device.list", "id": 1}));
    send(&h, json!({"t": "hub.stats", "id": 2}));
    for o in sink.all() {
        if let Outbound::Text(t) = o {
            Message::decode(&t).unwrap();
        }
    }
    hub.shutdown();
}
