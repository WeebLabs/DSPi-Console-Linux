//! The server over loopback sockets with a real WebSocket client. Ports of
//! the macOS `LinkServerTests` and the Windows `LinkServerTests` /
//! `LinkHardeningTests` that apply.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use super::*;
use crate::link::fixture_device::{FixtureDevice, FIXTURE_SERIAL};
use crate::link::frames::{CmdRequest, Direction, Frame};
use crate::link::hub::auth::AuthStore;
use crate::link::hub::clock::SystemClock;
use crate::link::hub::device::cmd;
use crate::link::hub::{HubConfig, LinkHub};
use crate::link::messages::AuthMode;
use crate::link::policy::Policy;
use crate::link::status::LinkStatus;

type Ws = WebSocketStream<TcpStream>;

struct Rig {
    hub: Arc<LinkHub>,
    server: LinkServer,
    port: u16,
    rt: tokio::runtime::Runtime,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.server.stop();
        self.hub.shutdown();
    }
}

fn rig_with(mode: AuthMode, tuning: Tuning) -> Rig {
    let auth = Arc::new(AuthStore::open(None, Arc::new(SystemClock)));
    auth.set_auth_mode(mode);
    let hub = LinkHub::new(Policy::shared(), auth, HubConfig::default());
    let server = LinkServer::new(Arc::clone(&hub), ServerConfig { tuning, app_version: "1.1.7".into(), web: true });
    let port = server.start(0).unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    Rig { hub, server, port, rt }
}

fn rig(mode: AuthMode) -> Rig {
    rig_with(mode, Tuning::default())
}

async fn connect_to(host: &str, port: u16, origin: Option<&str>) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
    let stream = TcpStream::connect((host, port)).await.unwrap();
    let url = if host.contains(':') { format!("ws://[{host}]:{port}/dspi/v1") } else { format!("ws://{host}:{port}/dspi/v1") };
    let mut req = url.into_client_request().unwrap();
    req.headers_mut().insert("Sec-WebSocket-Protocol", "dspi-link-1".parse().unwrap());
    if let Some(o) = origin {
        req.headers_mut().insert("Origin", o.parse().unwrap());
    }
    let (ws, resp) = tokio_tungstenite::client_async(req, stream).await?;
    assert_eq!(resp.headers()["sec-websocket-protocol"], "dspi-link-1", "the sub-protocol is echoed");
    Ok(ws)
}

async fn connect(port: u16) -> Ws {
    connect_to("127.0.0.1", port, None).await.unwrap()
}

async fn send(ws: &mut Ws, v: Value) {
    ws.send(Message::Text(v.to_string().into())).await.unwrap();
}

/// The next text message, skipping binary and control frames.
async fn next_text(ws: &mut Ws) -> Value {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), ws.next()).await.expect("timed out").expect("closed").unwrap() {
            Message::Text(t) => return serde_json::from_str(t.as_str()).unwrap(),
            Message::Close(c) => panic!("closed: {c:?}"),
            _ => {}
        }
    }
}

/// The close code the hub sends, reading past anything before it.
async fn close_code(ws: &mut Ws, within: Duration) -> Option<u16> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        match tokio::time::timeout(deadline - Instant::now(), ws.next()).await {
            Ok(Some(Ok(Message::Close(c)))) => return c.map(|c| u16::from(c.code)),
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(_))) | Ok(None) => return None,
            Err(_) => break,
        }
    }
    panic!("no close within {within:?}");
}

async fn hello(ws: &mut Ws) -> Value {
    send(ws, json!({"t": "hello", "proto": {"major": 1, "minor": 3}, "client": {"name": "Test"}})).await;
    next_text(ws).await
}

/// A plain HTTP GET: status, headers (lowercased names), body.
async fn http_get(port: u16, path: &str, extra: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n{extra}\r\n").as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await.unwrap().unwrap();
    let split = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(buf[..split].to_vec()).unwrap();
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers = lines.map(|l| l.split_once(':').unwrap()).map(|(n, v)| (n.to_ascii_lowercase(), v.trim().to_string())).collect();
    (status, headers, buf[split + 4..].to_vec())
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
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

#[test]
fn info_endpoint_returns_console_hub() {
    let r = rig(AuthMode::Pin);
    let (status, headers, body) = r.rt.block_on(http_get(r.port, "/dspi/v1/info", ""));
    assert_eq!(status, 200);
    assert_eq!(header(&headers, "content-type"), Some("application/json"));
    assert_eq!(header(&headers, "access-control-allow-origin"), Some("*"));
    assert_eq!(header(&headers, "connection"), Some("close"));
    let info: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(info["proto"], json!({"major": 1, "minor": 3}));
    assert_eq!(info["hub"]["kind"], "console");
    assert_eq!(info["hub"]["id"], r.hub.auth.hub_id());
    assert_eq!(info["hub"]["version"], "1.1.7");
    assert_eq!(info["auth"], "pin");
    assert_eq!(info["tls"], false);
    assert_eq!(info["ws"], "/dspi/v1");
    assert_eq!(info["web"], true);
    assert_eq!(info["devices"], json!([]));
}

#[test]
fn info_lists_only_shared_devices() {
    let r = rig(AuthMode::None);
    r.hub.attach_device(FixtureDevice::new());
    let (_, _, body) = r.rt.block_on(http_get(r.port, "/dspi/v1/info", ""));
    let info: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(info["devices"], json!([{"serial": FIXTURE_SERIAL, "name": "Fixture DSPi"}]));
    r.hub.detach_device();
    let (_, _, body) = r.rt.block_on(http_get(r.port, "/dspi/v1/info", ""));
    let info: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(info["devices"], json!([]), "an offline device is not shared");
}

#[test]
fn web_bundle_is_served_and_advertised() {
    let r = rig(AuthMode::None);
    r.rt.block_on(async {
        let (status, headers, body) = http_get(r.port, "/", "").await;
        assert_eq!(status, 200);
        assert_eq!(header(&headers, "content-type"), Some("text/html; charset=utf-8"));
        assert_eq!(header(&headers, "cache-control"), Some("no-cache"));
        assert!(header(&headers, "access-control-allow-origin").is_none());
        let html = String::from_utf8(body).unwrap();
        // Every asset the page names loads with its type.
        for asset in ["assets/index-PaFQXaKP.js", "assets/index-CUIl9Kty.css", "assets/wifi-DeENXRbx.js"] {
            assert!(html.contains(asset));
            let (status, headers, body) = http_get(r.port, &format!("/{asset}"), "").await;
            assert_eq!(status, 200, "{asset}");
            let ty = if asset.ends_with(".js") { "text/javascript; charset=utf-8" } else { "text/css; charset=utf-8" };
            assert_eq!(header(&headers, "content-type"), Some(ty));
            assert!(!body.is_empty());
        }
        assert_eq!(http_get(r.port, "/settings/devices", "").await.0, 200, "client-side route");
        assert_eq!(http_get(r.port, "/../etc/passwd", "").await.0, 404);
        assert_eq!(http_get(r.port, "/nothing.js", "").await.0, 404);
        assert_eq!(http_get(r.port, "/dspi/v1", "").await.0, 400, "the WebSocket path without an upgrade");
        let mut ws = connect(r.port).await;
        let h = hello(&mut ws).await;
        assert!(h["caps"].as_array().unwrap().contains(&json!("web")));
    });
}

#[test]
fn websocket_hello_returns_hub_hello_with_pin_auth() {
    let r = rig(AuthMode::Pin);
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        let h = hello(&mut ws).await;
        assert_eq!(h["t"], "hello");
        assert_eq!(h["auth"], "pin");
        assert_eq!(h["pin_source"], "window");
        assert_eq!(h["hub"]["name"], r.hub.auth.hub_name());
        send(&mut ws, json!({"t": "device.list", "id": 1})).await;
        let e = next_text(&mut ws).await;
        assert_eq!((e["t"].as_str(), e["code"].as_str()), (Some("err"), Some("unauthenticated")));
    });
}

#[test]
fn pairing_token_reauth_and_commands_over_the_socket() {
    let r = rig(AuthMode::Pin);
    r.hub.attach_device(FixtureDevice::new());
    let handle = r.hub.attached_handle().unwrap();
    let pin = r.hub.auth.begin_pairing();
    let token = r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        hello(&mut ws).await;
        send(&mut ws, json!({"t": "auth.pair", "id": 1, "pin": pin, "name": "Phone", "role": "control"})).await;
        let ok = next_text(&mut ws).await;
        assert_eq!(ok["t"], "ok");
        ok["token"].as_str().unwrap().to_string()
    });
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        hello(&mut ws).await;
        send(&mut ws, json!({"t": "auth.token", "id": 2, "token": token})).await;
        let ok = next_text(&mut ws).await;
        assert_eq!((ok["t"].as_str(), ok["role"].as_str()), (Some("ok"), Some("control")));
        // A GET and the whole blob.
        let get = CmdRequest::for_command(7, handle, cmd::SYS_PLATFORM, Direction::Get, 0, 7, vec![]);
        ws.send(Message::Binary(Frame::CmdRequest(get).encode().unwrap().into())).await.unwrap();
        let blob = CmdRequest::for_command(8, handle, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 8192, vec![]);
        ws.send(Message::Binary(Frame::CmdRequest(blob).encode().unwrap().into())).await.unwrap();
        let mut got = Vec::new();
        while got.len() < 2 {
            if let Some(Ok(Message::Binary(b))) = ws.next().await {
                if let Ok(Frame::CmdResponse(resp)) = Frame::decode(&b) {
                    got.push(resp);
                }
            }
        }
        assert_eq!((got[0].tag, got[0].status), (7, LinkStatus::OK));
        assert_eq!(got[0].payload, crate::link::fixture_device::FIXTURE_PLATFORM);
        assert_eq!((got[1].tag, got[1].status), (8, LinkStatus::OK));
        assert_eq!(got[1].payload, crate::link::fixture_device::FIXTURE_BULK);
    });
}

#[test]
fn replies_leave_the_socket_in_the_order_the_commands_arrived() {
    let r = rig(AuthMode::None);
    r.hub.attach_device(FixtureDevice::new());
    let handle = r.hub.attached_handle().unwrap();
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        hello(&mut ws).await;
        for tag in 0..40u16 {
            let req = match tag % 4 {
                0 => CmdRequest::for_command(tag, handle, cmd::MEAS_LEVELS, Direction::Get, 0, 41, vec![]),
                1 => CmdRequest::for_command(tag, handle, cmd::MEAS_LEVELS, Direction::Get, 0, 9000, vec![]),
                2 => CmdRequest::for_command(tag, 9, cmd::MEAS_LEVELS, Direction::Get, 0, 41, vec![]),
                _ => CmdRequest::for_command(tag, handle, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 8192, vec![]),
            };
            ws.send(Message::Binary(Frame::CmdRequest(req).encode().unwrap().into())).await.unwrap();
        }
        let mut tags = Vec::new();
        while tags.len() < 40 {
            if let Some(Ok(Message::Binary(b))) = tokio::time::timeout(Duration::from_secs(10), ws.next()).await.unwrap() {
                if let Ok(Frame::CmdResponse(resp)) = Frame::decode(&b) {
                    tags.push(resp.tag);
                }
            }
        }
        assert_eq!(tags, (0..40).collect::<Vec<_>>());
    });
}

#[test]
fn polls_and_locks_over_the_socket() {
    let r = rig(AuthMode::None);
    r.hub.attach_device(FixtureDevice::new());
    let handle = r.hub.attached_handle().unwrap();
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        hello(&mut ws).await;
        send(&mut ws, json!({"t": "poll.subscribe", "id": 1, "handle": handle,
                             "polls": [{"slot": 2, "req": 0x10, "val": 0, "idx": 0x0902, "len": 41, "hz": 20}]})).await;
        let ok = next_text(&mut ws).await;
        assert_eq!(ok["granted"], json!([{"slot": 2, "hz": 20}]));
        let mut polls = 0;
        while polls < 3 {
            if let Some(Ok(Message::Binary(b))) = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.unwrap() {
                if let Ok(Frame::Poll(p)) = Frame::decode(&b) {
                    assert_eq!((p.handle, p.slot), (handle, 2));
                    assert_eq!(p.payload, crate::link::fixture_device::FIXTURE_STATUS);
                    polls += 1;
                }
            }
        }
        send(&mut ws, json!({"t": "lock.acquire", "id": 2, "handle": handle, "timeout_ms": 5000})).await;
        let mut ok = next_text(&mut ws).await;
        while ok["t"] != "ok" {
            ok = next_text(&mut ws).await; // device.changed (locked_by) may come first
        }
        assert_eq!((ok["id"].as_i64(), ok["timeout_ms"].as_i64()), (Some(2), Some(5000)));
    });
}

#[test]
fn stop_clears_running_and_closes_every_connection_with_4003() {
    let r = rig(AuthMode::None);
    let mut ws = r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        hello(&mut ws).await;
        ws
    });
    assert!(wait_until(|| r.server.connection_count() == 1));
    let reader = r.rt.spawn(async move { close_code(&mut ws, Duration::from_secs(5)).await });
    r.server.stop();
    assert!(!r.server.is_running());
    assert_eq!(r.server.bound_port(), None);
    assert_eq!(r.rt.block_on(reader).unwrap(), Some(4003));
    assert_eq!(r.hub.remote_session_count(), 0);
}

#[test]
fn server_is_reachable_over_ipv4_and_ipv6() {
    let r = rig(AuthMode::None);
    r.rt.block_on(async {
        let mut v4 = connect_to("127.0.0.1", r.port, None).await.unwrap();
        assert_eq!(hello(&mut v4).await["t"], "hello");
        if std::net::TcpStream::connect(("::1", r.port)).is_ok() {
            let mut v6 = connect_to("::1", r.port, None).await.unwrap();
            assert_eq!(hello(&mut v6).await["t"], "hello");
        }
    });
}

#[test]
fn foreign_origin_upgrade_is_refused() {
    let r = rig(AuthMode::None);
    r.rt.block_on(async {
        let refused = connect_to("127.0.0.1", r.port, Some("http://evil.example")).await;
        match refused {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => assert_eq!(resp.status(), 403),
            other => panic!("not refused: {:?}", other.map(|_| ())),
        }
        let own = format!("http://localhost:{}", r.port);
        let mut ws = connect_to("127.0.0.1", r.port, Some(&own)).await.unwrap();
        assert_eq!(hello(&mut ws).await["t"], "hello");
        let other_port = format!("http://localhost:{}", r.port.wrapping_add(1));
        assert!(connect_to("127.0.0.1", r.port, Some(&other_port)).await.is_err(), "another port is another site");
    });
}

#[test]
fn an_upgrade_without_the_subprotocol_is_refused() {
    let r = rig(AuthMode::None);
    r.rt.block_on(async {
        let stream = TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
        let req = format!("ws://127.0.0.1:{}/dspi/v1", r.port).into_client_request().unwrap();
        match tokio_tungstenite::client_async(req, stream).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => assert_eq!(resp.status(), 400),
            other => panic!("not refused: {:?}", other.map(|_| ())),
        }
    });
}

#[test]
fn a_client_that_never_answers_pings_is_closed_with_1001() {
    let tuning = Tuning { ping_interval: Duration::from_millis(100), idle_deadline: Duration::from_millis(400), ..Tuning::default() };
    let r = rig_with(AuthMode::None, tuning);
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        // Not reading means not answering pings.
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(close_code(&mut ws, Duration::from_secs(3)).await, Some(1001));
    });
}

#[test]
fn a_client_that_answers_pings_stays_connected() {
    let tuning = Tuning { ping_interval: Duration::from_millis(100), idle_deadline: Duration::from_millis(400), ..Tuning::default() };
    let r = rig_with(AuthMode::None, tuning);
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        let deadline = Instant::now() + Duration::from_millis(1000);
        let mut pings = 0;
        while Instant::now() < deadline {
            // Reading answers each ping (tungstenite queues the pong).
            if let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_millis(50), ws.next()).await {
                match m {
                    Message::Ping(_) => pings += 1,
                    Message::Close(c) => panic!("closed: {c:?}"),
                    _ => {}
                }
            }
        }
        assert!(pings >= 5, "the hub pings every 100 ms ({pings})");
        assert_eq!(hello(&mut ws).await["t"], "hello");
    });
}

#[test]
fn an_unauthenticated_connection_is_closed_with_4001() {
    let tuning = Tuning { auth_deadline: Duration::from_millis(300), ..Tuning::default() };
    let r = rig_with(AuthMode::Pin, tuning);
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        hello(&mut ws).await;
        assert_eq!(close_code(&mut ws, Duration::from_secs(3)).await, Some(4001));
    });
}

#[test]
fn an_authenticated_connection_outlives_the_auth_deadline() {
    let tuning = Tuning { auth_deadline: Duration::from_millis(200), ..Tuning::default() };
    let r = rig_with(AuthMode::None, tuning);
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        hello(&mut ws).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        send(&mut ws, json!({"t": "device.list", "id": 1})).await;
        assert_eq!(next_text(&mut ws).await["t"], "ok");
    });
}

#[test]
fn a_message_over_max_frame_closes_with_4000() {
    let r = rig(AuthMode::None);
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        hello(&mut ws).await;
        let _ = ws.send(Message::Binary(vec![0u8; 70_000].into())).await;
        assert_eq!(close_code(&mut ws, Duration::from_secs(3)).await, Some(4000));
    });
}

#[test]
fn malformed_json_closes_with_4000_and_a_client_close_is_answered() {
    let r = rig(AuthMode::None);
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        ws.send(Message::Text("{nope".into())).await.unwrap();
        assert_eq!(close_code(&mut ws, Duration::from_secs(3)).await, Some(4000));
        let mut ws = connect(r.port).await;
        hello(&mut ws).await;
        ws.close(None).await.unwrap();
        // The hub answers the close and drops the socket.
        assert!(tokio::time::timeout(Duration::from_secs(3), async { while ws.next().await.is_some() {} }).await.is_ok());
    });
    assert!(wait_until(|| r.server.connection_count() == 0 && r.hub.remote_session_count() == 0));
}

#[test]
fn a_revoked_client_hears_4002_and_nothing_after() {
    let r = rig(AuthMode::Pin);
    let pin = r.hub.auth.begin_pairing();
    r.rt.block_on(async {
        let mut ws = connect(r.port).await;
        send(&mut ws, json!({"t": "auth.pair", "id": 1, "pin": pin, "name": "Phone", "role": "control"})).await;
        assert_eq!(next_text(&mut ws).await["t"], "ok");
        let cid = r.hub.auth.clients()[0].cid;
        r.hub.auth.revoke(cid);
        let mut after_close = 0;
        let mut code = None;
        while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_secs(3), ws.next()).await {
            match m {
                Message::Close(c) => code = c.map(|c| u16::from(c.code)),
                Message::Text(_) | Message::Binary(_) if code.is_some() => after_close += 1,
                _ => {}
            }
        }
        assert_eq!(code, Some(4002));
        assert_eq!(after_close, 0);
    });
}

#[test]
fn a_client_that_stops_reading_is_dropped_at_the_stall_deadline() {
    let tuning = Tuning {
        stall_deadline: Duration::from_millis(400),
        socket_send_buffer: Some(4096),
        outbound_limit: 64 * 1024 * 1024,
        ..Tuning::default()
    };
    let r = rig_with(AuthMode::None, tuning);
    r.hub.attach_device(FixtureDevice::new());
    let handle = r.hub.attached_handle().unwrap();
    let _ws = r.rt.block_on(async {
        // A small receive window so the hub's sends back up quickly.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(4096).unwrap();
        let stream = socket.connect(([127, 0, 0, 1], r.port).into()).await.unwrap();
        let mut req = format!("ws://127.0.0.1:{}/dspi/v1", r.port).into_client_request().unwrap();
        req.headers_mut().insert("Sec-WebSocket-Protocol", "dspi-link-1".parse().unwrap());
        let (mut ws, _) = tokio_tungstenite::client_async(req, stream).await.unwrap();
        hello(&mut ws).await;
        // Ask for far more than the socket holds, and never read.
        for tag in 0..400u16 {
            let req = CmdRequest::for_command(tag, handle, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 8192, vec![]);
            ws.send(Message::Binary(Frame::CmdRequest(req).encode().unwrap().into())).await.unwrap();
        }
        // Kept open and unread: only the stall deadline ends it.
        ws
    });
    let started = Instant::now();
    assert!(wait_until(|| r.server.connection_count() == 0), "dropped");
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(300), "not before the deadline ({took:?})");
    assert!(wait_until(|| r.hub.remote_session_count() == 0));
}

#[test]
fn the_per_address_cap_refuses_extra_sockets() {
    let tuning = Tuning { max_connections_per_peer: 2, loopback_uncapped: false, ..Tuning::default() };
    let r = rig_with(AuthMode::None, tuning);
    r.rt.block_on(async {
        let mut a = connect(r.port).await;
        let mut b = connect(r.port).await;
        hello(&mut a).await;
        hello(&mut b).await;
        assert!(connect_to("127.0.0.1", r.port, None).await.is_err(), "a third is refused at accept");
        drop(a);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut c = connect(r.port).await;
        assert_eq!(hello(&mut c).await["t"], "hello", "a slot freed is reusable");
    });
}

#[test]
fn a_taken_port_is_reported_in_use() {
    let r = rig(AuthMode::None);
    let other = LinkServer::new(Arc::clone(&r.hub), ServerConfig::default());
    let e = other.start(r.port).unwrap_err();
    assert!(e.in_use, "{e}");
    assert_eq!(e.port, r.port);
}

#[test]
fn a_restart_rebinds_the_same_port() {
    let r = rig(AuthMode::None);
    // The rig's port is ephemeral: between the stop and the restart, another
    // test's outgoing connection may take that number as its own local port
    // and the restart would fail for a reason that is not the server's. A
    // reserved port is one no other test (in any test process) takes.
    let reserved = crate::link::test_port::reserve();
    let port = reserved.port;
    r.server.stop();
    assert_eq!(r.server.start(port).unwrap(), port);
    r.server.stop();
    assert_eq!(r.server.start(port).unwrap(), port, "the port is free again at once");
    r.rt.block_on(async {
        let mut ws = connect(port).await;
        assert_eq!(hello(&mut ws).await["t"], "hello");
        drop(ws);
    });
}

#[test]
fn a_client_that_vanishes_mid_transfer_is_cleaned_up() {
    let tuning = Tuning { socket_send_buffer: Some(4096), outbound_limit: 64 * 1024 * 1024, ..Tuning::default() };
    let r = rig_with(AuthMode::None, tuning);
    r.hub.attach_device(FixtureDevice::new());
    let handle = r.hub.attached_handle().unwrap();
    r.rt.block_on(async {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(4096).unwrap();
        let stream = socket.connect(([127, 0, 0, 1], r.port).into()).await.unwrap();
        let mut req = format!("ws://127.0.0.1:{}/dspi/v1", r.port).into_client_request().unwrap();
        req.headers_mut().insert("Sec-WebSocket-Protocol", "dspi-link-1".parse().unwrap());
        let (mut ws, _) = tokio_tungstenite::client_async(req, stream).await.unwrap();
        hello(&mut ws).await;
        for tag in 0..400u16 {
            let req = CmdRequest::for_command(tag, handle, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 8192, vec![]);
            ws.send(Message::Binary(Frame::CmdRequest(req).encode().unwrap().into())).await.unwrap();
        }
        // Gone without a close handshake, unread data in its buffer.
    });
    let started = Instant::now();
    assert!(wait_until(|| r.server.connection_count() == 0), "cleaned up");
    assert!(wait_until(|| r.hub.remote_session_count() == 0));
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}
