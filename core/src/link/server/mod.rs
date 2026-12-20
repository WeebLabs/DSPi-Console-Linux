//! The hub's network front end (spec 3.2, 4, 5): one TCP port serving the
//! DSPi Link WebSocket, `GET /dspi/v1/info` and the browser UI.
//!
//! tokio + tokio-tungstenite, with the HTTP head read here (httparse): Qt
//! 5.15's QWebSocketServer cannot negotiate the `dspi-link-1` sub-protocol
//! or share its port with plain HTTP, and a Rust server keeps the protocol
//! in the core, testable without Qt, as the hub is. The macOS server is
//! SwiftNIO, the Windows one a TcpListener with its own parser; this follows
//! their shape:
//! - [`handler`]: the per-connection protocol brain (no sockets);
//! - [`conn`]: one upgraded connection (queues, deadlines, back-pressure);
//! - [`http`]: request heads, routes, the upgrade checks;
//! - [`net`]: the peer and `Origin` gates;
//! - [`web`]: the embedded browser UI.

pub mod conn;
pub mod handler;
pub mod http;
pub mod net;
pub mod web;

#[cfg(test)]
mod handler_tests;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use self::conn::{Prefixed, ServerCounters, Shared};
use self::handler::{HandlerConfig, SessionHandler};
use self::http::{HeadResult, Response, Route};
use super::hub::LinkHub;
use super::messages::ProtoVersion;
use super::status::close_code;

/// The spec's port: the decimal of the USB VID 0x2E8B.
pub const DEFAULT_PORT: u16 = 11915;

/// Per-connection limits and deadlines; the spec's by default, tests
/// shorten them.
#[derive(Clone, Debug)]
pub struct Tuning {
    /// The hub pings this often (spec 4).
    pub ping_interval: Duration,
    /// No inbound frame, pongs included, for this long closes with 1001.
    pub idle_deadline: Duration,
    /// Still unauthenticated after this long closes with 4001 (spec 5).
    pub auth_deadline: Duration,
    /// A send not completing for this long means the client stopped
    /// reading: the socket is dropped (1011).
    pub stall_deadline: Duration,
    /// How long a close handshake may take before the socket is dropped.
    pub close_timeout: Duration,
    /// How long a client may take to send its HTTP request head.
    pub request_timeout: Duration,
    /// The largest request head (431 above it).
    pub max_request_bytes: usize,
    /// The largest reassembled message (hello's `max_frame`); above it 4000.
    pub max_message: usize,
    /// Queued outbound bytes above which the client is lagging, and below
    /// which it has caught up.
    pub outbound_high: usize,
    pub outbound_low: usize,
    /// A hard cap on queued bytes (text and CMD responses are never shed).
    pub outbound_limit: usize,
    /// Received bytes waiting for the handler; past it, 1013.
    pub inbound_limit: usize,
    /// Open sockets beyond which new connections are refused at accept.
    pub max_connections: usize,
    /// Open sockets one LAN address may hold (loopback is exempt).
    pub max_connections_per_peer: usize,
    pub loopback_uncapped: bool,
    /// SO_SNDBUF for accepted sockets; `None` keeps the OS default. Tests
    /// make it small so back-pressure shows quickly.
    pub socket_send_buffer: Option<usize>,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            ping_interval: Duration::from_secs(10),
            idle_deadline: Duration::from_secs(30),
            auth_deadline: Duration::from_secs(30),
            stall_deadline: Duration::from_secs(10),
            close_timeout: Duration::from_secs(2),
            request_timeout: Duration::from_secs(10),
            max_request_bytes: 8192,
            max_message: handler::MAX_FRAME,
            outbound_high: 256 * 1024,
            outbound_low: 64 * 1024,
            outbound_limit: 8 * 1024 * 1024,
            inbound_limit: 1024 * 1024,
            max_connections: 64,
            max_connections_per_peer: 8,
            loopback_uncapped: true,
            socket_send_buffer: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub tuning: Tuning,
    /// The Console's version, for hello and the info document.
    pub app_version: String,
    /// Serve the embedded browser UI (and say so: `web`).
    pub web: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig { tuning: Tuning::default(), app_version: "0".into(), web: web::is_present() }
    }
}

/// The listener could not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartError {
    pub port: u16,
    pub in_use: bool,
    pub message: String,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StartError {}

type ConnMap = Arc<Mutex<HashMap<u64, Arc<Shared>>>>;

struct Running {
    runtime: tokio::runtime::Runtime,
    port: u16,
    shutdown: watch::Sender<bool>,
    conns: ConnMap,
}

struct Ctx {
    hub: Arc<LinkHub>,
    config: ServerConfig,
    extra_names: Arc<Mutex<Vec<String>>>,
    counters: Arc<ServerCounters>,
    conns: ConnMap,
    next_conn: AtomicU64,
    open_sockets: AtomicUsize,
    per_peer: Mutex<HashMap<IpAddr, usize>>,
    on_connections: Arc<Mutex<Option<Arc<dyn Fn(usize) + Send + Sync>>>>,
    port: u16,
}

pub struct LinkServer {
    hub: Arc<LinkHub>,
    config: ServerConfig,
    extra_names: Arc<Mutex<Vec<String>>>,
    counters: Arc<ServerCounters>,
    on_connections: Arc<Mutex<Option<Arc<dyn Fn(usize) + Send + Sync>>>>,
    running: Mutex<Option<Running>>,
}

impl LinkServer {
    pub fn new(hub: Arc<LinkHub>, config: ServerConfig) -> Self {
        LinkServer {
            hub,
            config,
            extra_names: Arc::new(Mutex::new(Vec::new())),
            counters: Arc::new(ServerCounters::default()),
            on_connections: Arc::new(Mutex::new(None)),
            running: Mutex::new(None),
        }
    }

    /// Runs with the number of open WebSocket connections whenever it
    /// changes (on a server thread).
    pub fn set_on_connections(&self, f: impl Fn(usize) + Send + Sync + 'static) {
        *self.on_connections.lock().unwrap() = Some(Arc::new(f));
    }

    /// Names besides the host name that count as this hub in an `Origin`
    /// (the name the advertiser registered).
    pub fn set_extra_names(&self, names: Vec<String>) {
        *self.extra_names.lock().unwrap() = names;
    }

    pub fn is_running(&self) -> bool {
        self.running.lock().unwrap().is_some()
    }

    /// The port actually bound (useful after `start(0)`).
    pub fn bound_port(&self) -> Option<u16> {
        self.running.lock().unwrap().as_ref().map(|r| r.port)
    }

    /// Open WebSocket connections.
    pub fn connection_count(&self) -> usize {
        self.running.lock().unwrap().as_ref().map_or(0, |r| r.conns.lock().unwrap().len())
    }

    /// POLL, NOTIFY and RESYNC frames shed for lagging clients.
    pub fn frames_shed(&self) -> u64 {
        self.counters.frames_shed.load(Ordering::Relaxed)
    }

    pub fn serves_web(&self) -> bool {
        self.config.web
    }

    /// Listens on every interface, dual-stack (`[::]` with IPv4 arriving
    /// IPv4-mapped), or IPv4 only on a host without IPv6. Does nothing when
    /// already running. Port 0 picks a free port; the bound one is returned.
    pub fn start(&self, port: u16) -> Result<u16, StartError> {
        let mut running = self.running.lock().unwrap();
        if let Some(r) = running.as_ref() {
            return Ok(r.port);
        }
        let std_listener = listen(port)?;
        let bound = std_listener.local_addr().map(|a| a.port()).unwrap_or(port);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("dspi-link-server")
            .enable_all()
            .build()
            .map_err(|e| StartError { port, in_use: false, message: format!("Could not start the server: {e}") })?;
        let listener = {
            let _guard = runtime.enter();
            TcpListener::from_std(std_listener)
                .map_err(|e| StartError { port, in_use: false, message: format!("Could not listen on port {port}: {e}") })?
        };
        let (shutdown, shutdown_rx) = watch::channel(false);
        let conns: ConnMap = Arc::new(Mutex::new(HashMap::new()));
        let ctx = Arc::new(Ctx {
            hub: Arc::clone(&self.hub),
            config: self.config.clone(),
            extra_names: Arc::clone(&self.extra_names),
            counters: Arc::clone(&self.counters),
            conns: Arc::clone(&conns),
            next_conn: AtomicU64::new(1),
            open_sockets: AtomicUsize::new(0),
            per_peer: Mutex::new(HashMap::new()),
            on_connections: Arc::clone(&self.on_connections),
            port: bound,
        });
        runtime.spawn(accept_loop(listener, ctx, shutdown_rx));
        log::info!("link server: listening on port {bound}");
        *running = Some(Running { runtime, port: bound, shutdown, conns });
        Ok(bound)
    }

    /// Stops listening and closes every WebSocket with 4003 (hub shutting
    /// down, spec 5), waiting for each close handshake at most about twice
    /// the close timeout. Must not run on a server thread.
    pub fn stop(&self) {
        let Some(r) = self.running.lock().unwrap().take() else { return };
        let _ = r.shutdown.send(true);
        let all: Vec<Arc<Shared>> = r.conns.lock().unwrap().values().cloned().collect();
        for c in &all {
            c.close_now(close_code::SHUTTING_DOWN);
        }
        let t = &self.config.tuning;
        let wait = |limit: Duration| {
            let deadline = Instant::now() + limit;
            while Instant::now() < deadline && !r.conns.lock().unwrap().is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(t.close_timeout * 2);
        let left: Vec<Arc<Shared>> = r.conns.lock().unwrap().values().cloned().collect();
        for c in &left {
            c.abort("shutdown timed out");
        }
        wait(t.close_timeout);
        r.runtime.shutdown_timeout(Duration::from_secs(1));
        log::info!("link server: stopped");
        if let Some(f) = self.on_connections.lock().unwrap().clone() {
            f(0);
        }
    }
}

impl Drop for LinkServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The `/dspi/v1/info` document (spec 3.2).
pub fn info_json(hub: &LinkHub, app_version: &str, web: bool) -> String {
    let proto = ProtoVersion::default();
    let devices: Vec<_> = hub.shared_devices().iter().map(|d| json!({ "serial": d.info.serial, "name": d.name })).collect();
    json!({
        "proto": { "major": proto.major, "minor": proto.minor },
        "hub": { "id": hub.auth.hub_id(), "name": hub.auth.hub_name(), "kind": "console", "version": app_version },
        "auth": hub.auth.auth_mode().as_str(),
        "tls": false,
        "ws": http::WS_PATH,
        "web": web,
        "devices": devices,
    })
    .to_string()
}

fn listen(port: u16) -> Result<std::net::TcpListener, StartError> {
    use socket2::{Domain, Socket, Type};
    let make = |v6: bool| -> std::io::Result<std::net::TcpListener> {
        let socket = Socket::new(if v6 { Domain::IPV6 } else { Domain::IPV4 }, Type::STREAM, None)?;
        if v6 {
            socket.set_only_v6(false)?;
        }
        socket.set_reuse_address(true)?;
        let addr: SocketAddr = if v6 { (std::net::Ipv6Addr::UNSPECIFIED, port).into() } else { (std::net::Ipv4Addr::UNSPECIFIED, port).into() };
        socket.bind(&addr.into())?;
        socket.listen(256)?;
        socket.set_nonblocking(true)?;
        Ok(socket.into())
    };
    let fail = |e: std::io::Error| {
        let in_use = e.kind() == std::io::ErrorKind::AddrInUse;
        let message = if in_use {
            format!("Port {port} is already in use by another program.")
        } else if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!("Not allowed to listen on port {port}.")
        } else {
            format!("Could not listen on port {port}: {e}")
        };
        StartError { port, in_use, message }
    };
    match make(true) {
        Ok(l) => Ok(l),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse || e.kind() == std::io::ErrorKind::PermissionDenied => Err(fail(e)),
        // A host without IPv6.
        Err(_) => make(false).map_err(fail),
    }
}

/// Releases a socket's slots when the connection ends.
struct SlotGuard {
    ctx: Arc<Ctx>,
    peer: Option<IpAddr>,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.ctx.open_sockets.fetch_sub(1, Ordering::SeqCst);
        if let Some(p) = self.peer {
            let mut m = self.ctx.per_peer.lock().unwrap();
            if let Some(n) = m.get_mut(&p) {
                *n -= 1;
                if *n == 0 {
                    m.remove(&p);
                }
            }
        }
    }
}

fn take_slots(ctx: &Arc<Ctx>, peer: IpAddr) -> Option<SlotGuard> {
    let t = &ctx.config.tuning;
    if ctx.open_sockets.fetch_add(1, Ordering::SeqCst) >= t.max_connections {
        ctx.open_sockets.fetch_sub(1, Ordering::SeqCst);
        return None;
    }
    let peer = net::normalize(peer);
    if peer.is_loopback() && t.loopback_uncapped {
        return Some(SlotGuard { ctx: Arc::clone(ctx), peer: None });
    }
    let mut m = ctx.per_peer.lock().unwrap();
    let n = m.entry(peer).or_insert(0);
    if *n >= t.max_connections_per_peer {
        drop(m);
        ctx.open_sockets.fetch_sub(1, Ordering::SeqCst);
        return None;
    }
    *n += 1;
    Some(SlotGuard { ctx: Arc::clone(ctx), peer: Some(peer) })
}

async fn accept_loop(listener: TcpListener, ctx: Arc<Ctx>, mut shutdown: watch::Receiver<bool>) {
    loop {
        let accepted = tokio::select! {
            a = listener.accept() => a,
            _ = shutdown.changed() => return,
        };
        let (stream, addr) = match accepted {
            Ok(a) => a,
            Err(e) => {
                log::debug!("link server: accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        // The hub is LAN-only (spec 6.4): refuse anything else before a
        // single byte of HTTP is read.
        if !net::is_local_peer(addr.ip()) {
            log::info!("link server: refused non-local peer {addr}");
            continue;
        }
        let Some(guard) = take_slots(&ctx, addr.ip()) else {
            log::info!("link server: refused {addr}: too many connections");
            continue;
        };
        let ctx = Arc::clone(&ctx);
        tokio::spawn(async move {
            let _guard = guard;
            handle_connection(ctx, stream, addr).await;
        });
    }
}

/// The remote address as the auth store keys it: no port, IPv4-mapped as
/// plain IPv4.
fn peer_name(addr: SocketAddr) -> String {
    net::normalize(addr.ip()).to_string()
}

async fn respond(mut stream: TcpStream, response: Response, timeout: Duration) {
    let _ = tokio::time::timeout(timeout, async {
        stream.write_all(&response.encode()).await?;
        stream.flush().await?;
        // Half-close and drain briefly: closing with unread input sends a
        // reset, which can destroy the response before the client reads it.
        stream.shutdown().await?;
        let mut sink = [0u8; 4096];
        let mut total = 0;
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            while total < 65536 {
                match stream.read(&mut sink).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => total += n,
                }
            }
        })
        .await;
        Ok::<_, std::io::Error>(())
    })
    .await;
}

async fn handle_connection(ctx: Arc<Ctx>, mut stream: TcpStream, addr: SocketAddr) {
    let _ = stream.set_nodelay(true);
    let t = ctx.config.tuning.clone();
    if let Some(n) = t.socket_send_buffer {
        let _ = socket2::SockRef::from(&stream).set_send_buffer_size(n);
    }
    // The request head, within the request timeout and size cap.
    let mut buf = Vec::with_capacity(1024);
    let read_head = async {
        let mut chunk = [0u8; 2048];
        loop {
            match http::parse_head(&buf) {
                HeadResult::Complete(head, n) => return Ok((head, buf[n..].to_vec())),
                HeadResult::Invalid => return Err(400),
                HeadResult::Partial => {}
            }
            if buf.len() >= t.max_request_bytes {
                return Err(431);
            }
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return Err(0),
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    };
    let (head, leftover) = match tokio::time::timeout(t.request_timeout, read_head).await {
        Ok(Ok(h)) => h,
        Ok(Err(0)) | Err(_) => return,
        Ok(Err(status)) => {
            let text = http::status_text(status);
            return respond(stream, Response::plain(status, text), t.request_timeout).await;
        }
    };

    let hub = Arc::clone(&ctx.hub);
    let (version, web) = (ctx.config.app_version.clone(), ctx.config.web);
    let names = ctx.extra_names.lock().unwrap().clone();
    let port = ctx.port;
    let route = http::route(
        &head,
        || info_json(&hub, &version, web),
        |origin| net::is_allowed_origin(origin, port, |h| net::is_own_host(h, &names)),
    );
    let accept = match route {
        Route::Respond(mut response) => {
            if !web && response.status == 200 && head.path() != http::INFO_PATH {
                response = Response::plain(404, "Not found.");
            }
            if response.status != 200 {
                log::info!("link server: {} {} from {} answered {}", head.method, head.target, addr.ip(), response.status);
            }
            return respond(stream, response, t.request_timeout).await;
        }
        Route::Upgrade { accept } => accept,
    };
    if stream.write_all(&http::switching_protocols(&accept)).await.is_err() {
        return;
    }
    let peer = peer_name(addr);
    log::info!("link server: {peer} connected");
    let shared = Shared::new(peer.clone(), t.clone(), Arc::clone(&ctx.counters));
    let id = ctx.next_conn.fetch_add(1, Ordering::SeqCst);
    let count = {
        let mut m = ctx.conns.lock().unwrap();
        m.insert(id, Arc::clone(&shared));
        m.len()
    };
    notify_connections(&ctx, count);
    let handler_config = HandlerConfig { app_version: ctx.config.app_version.clone(), web: ctx.config.web };
    let hub = Arc::clone(&ctx.hub);
    conn::run(shared, Prefixed::new(leftover, stream), move |emit, perform| SessionHandler::new(hub, peer, handler_config, emit, perform))
        .await;
    let count = {
        let mut m = ctx.conns.lock().unwrap();
        m.remove(&id);
        m.len()
    };
    notify_connections(&ctx, count);
}

fn notify_connections(ctx: &Ctx, count: usize) {
    let f = ctx.on_connections.lock().unwrap().clone();
    if let Some(f) = f {
        f(count);
    }
}
