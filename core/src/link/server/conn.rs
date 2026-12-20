//! One upgraded connection: a receive loop, a dispatcher thread that hands
//! whole messages to the [`SessionHandler`] one at a time (a hub call may
//! block on the device), a single writer draining a bounded outbound queue,
//! and a watchdog for the spec's deadlines (4, 5).
//!
//! Port of the Windows `LinkWebSocketSession` (the macOS server is SwiftNIO,
//! whose writability signal this queue's high/low water marks stand in for):
//! - while the queue is over the high water mark the client is lagging: a
//!   POLL is dropped, a NOTIFY or RESYNC is dropped and its device owed one
//!   RESYNC (reason 0) once the queue drains below the low water mark; CMD
//!   responses and text still queue;
//! - a send that has not completed for the stall deadline (the client
//!   stopped reading) or a queue past its hard limit drops the socket (1011);
//! - nothing is written after the first close frame;
//! - no inbound frame (pongs included) for the idle deadline closes with
//!   1001; still unauthenticated at the auth deadline closes with 4001;
//! - a message over max_frame, or text that is not UTF-8, closes with 4000;
//!   a client that outruns the dispatcher by the inbound limit with 1013.

use std::collections::{BTreeSet, VecDeque};
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{watch, Notify};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::WebSocketStream;

use super::handler::{Outbound, SessionHandler};
use super::Tuning;
use crate::link::frames::{resync_reason, Frame, FrameType, ResyncFrame};
use crate::link::status::close_code;

/// The socket as the WebSocket sees it: bytes read past the HTTP head first.
pub(crate) struct Prefixed {
    prefix: Vec<u8>,
    pos: usize,
    inner: TcpStream,
}

impl Prefixed {
    pub(crate) fn new(prefix: Vec<u8>, inner: TcpStream) -> Self {
        Prefixed { prefix, pos: 0, inner }
    }
}

impl AsyncRead for Prefixed {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        if self.pos < self.prefix.len() {
            let n = buf.remaining().min(self.prefix.len() - self.pos);
            let start = self.pos;
            buf.put_slice(&self.prefix[start..start + n]);
            self.pos += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Prefixed {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

enum Out {
    Text(String),
    Binary(Vec<u8>),
    Ping,
    Close(u16),
}

impl Out {
    fn len(&self) -> usize {
        match self {
            Out::Text(s) => s.len(),
            Out::Binary(b) => b.len(),
            Out::Ping | Out::Close(_) => 0,
        }
    }
}

#[derive(Default)]
struct OutState {
    queue: VecDeque<Out>,
    bytes: usize,
    lagging: bool,
    owed_resync: BTreeSet<u8>,
    /// A close is queued: nothing more is accepted or delivered.
    close_queued: bool,
    /// The socket is done (peer closed, aborted): nothing is written.
    closing: bool,
    send_started: Option<Instant>,
    close_sent_at: Option<Instant>,
}

enum Next {
    Item(Out),
    Empty,
    Closing,
}

enum Inbound {
    Text(String),
    Binary(Vec<u8>),
    AuthCheck,
    Perform(Box<dyn FnOnce() + Send>),
    End,
}

/// Counters shared with the server.
#[derive(Default)]
pub struct ServerCounters {
    pub frames_shed: std::sync::atomic::AtomicU64,
}

/// The parts of a connection other threads reach.
pub(crate) struct Shared {
    pub(crate) peer: String,
    tuning: Tuning,
    out: Mutex<OutState>,
    wake_writer: Notify,
    abort_tx: watch::Sender<bool>,
    aborted: AtomicBool,
    last_read: Mutex<Instant>,
    in_bytes: AtomicUsize,
    counters: Arc<ServerCounters>,
}

impl Shared {
    pub(crate) fn new(peer: String, tuning: Tuning, counters: Arc<ServerCounters>) -> Arc<Self> {
        let (abort_tx, _) = watch::channel(false);
        Arc::new(Shared {
            peer,
            tuning,
            out: Mutex::new(OutState::default()),
            wake_writer: Notify::new(),
            abort_tx,
            aborted: AtomicBool::new(false),
            last_read: Mutex::new(Instant::now()),
            in_bytes: AtomicUsize::new(0),
            counters,
        })
    }

    /// The handler's emit; any thread.
    pub(crate) fn enqueue(&self, outbound: Outbound) {
        let overflow = {
            let mut st = self.out.lock().unwrap();
            if st.closing || st.close_queued {
                return;
            }
            let item = match outbound {
                Outbound::Text(t) => Out::Text(t),
                Outbound::Binary(b) => {
                    if st.lagging && shed(&mut st, &b) {
                        self.counters.frames_shed.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    Out::Binary(b)
                }
                Outbound::Close(code) => {
                    st.close_queued = true;
                    Out::Close(code)
                }
            };
            st.bytes += item.len();
            st.queue.push_back(item);
            if st.bytes > self.tuning.outbound_limit {
                true
            } else {
                if st.bytes > self.tuning.outbound_high {
                    st.lagging = true;
                }
                false
            }
        };
        if overflow {
            self.abort("outbound queue over its limit (1011)");
        } else {
            self.wake_writer.notify_one();
        }
    }

    /// Closes now, ahead of anything queued (keepalive failure, shutdown).
    pub(crate) fn close_now(&self, code: u16) {
        {
            let mut st = self.out.lock().unwrap();
            if st.closing || st.close_sent_at.is_some() {
                return;
            }
            st.queue.clear();
            st.bytes = 0;
            st.close_queued = true;
            st.queue.push_back(Out::Close(code));
        }
        self.wake_writer.notify_one();
    }

    /// Drops the socket without a close handshake: for a client that is not
    /// reading, a close frame could never be written anyway.
    pub(crate) fn abort(&self, why: &str) {
        if self.aborted.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut st = self.out.lock().unwrap();
            st.closing = true;
            st.queue.clear();
            st.bytes = 0;
        }
        log::info!("link server: dropped {} ({why})", self.peer);
        let _ = self.abort_tx.send(true);
        self.wake_writer.notify_one();
    }

    /// Takes the next frame for the writer. Draining below the low water
    /// mark ends lagging and queues the RESYNCs owed.
    fn next_out(&self) -> Next {
        let mut st = self.out.lock().unwrap();
        if st.closing {
            return Next::Closing;
        }
        let Some(item) = st.queue.pop_front() else { return Next::Empty };
        st.bytes -= item.len();
        if st.lagging && st.bytes <= self.tuning.outbound_low {
            st.lagging = false;
            // A queued close makes a RESYNC pointless.
            let owed = std::mem::take(&mut st.owed_resync);
            if !st.close_queued {
                for handle in owed {
                    if let Ok(f) = Frame::Resync(ResyncFrame { handle, reason: resync_reason::NOTIFICATIONS_DROPPED }).encode() {
                        st.bytes += f.len();
                        st.queue.push_back(Out::Binary(f));
                    }
                }
            }
        }
        st.send_started = Some(Instant::now());
        Next::Item(item)
    }

    fn refusing(&self) -> bool {
        let st = self.out.lock().unwrap();
        st.closing || st.close_queued
    }
}

/// While the client lags: a POLL is dropped (the next supersedes it); a
/// NOTIFY or RESYNC is dropped and its device owed one RESYNC.
fn shed(st: &mut OutState, frame: &[u8]) -> bool {
    let Some(&t) = frame.first() else { return false };
    if t == FrameType::Poll as u8 {
        return true;
    }
    if t == FrameType::Notify as u8 || t == FrameType::Resync as u8 {
        st.owed_resync.insert(frame.get(4).copied().unwrap_or(0));
        return true;
    }
    false
}

fn ws_config(t: &Tuning) -> WebSocketConfig {
    WebSocketConfig::default().max_message_size(Some(t.max_message)).max_frame_size(Some(t.max_message))
}

/// Runs an upgraded connection to its end. `make_handler` builds the
/// protocol handler with the connection's emit and perform.
pub(crate) async fn run(
    shared: Arc<Shared>,
    socket: Prefixed,
    make_handler: impl FnOnce(Arc<dyn Fn(Outbound) + Send + Sync>, Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>) -> SessionHandler,
) {
    let ws = WebSocketStream::from_raw_socket(socket, Role::Server, Some(ws_config(&shared.tuning))).await;
    let (sink, mut stream) = ws.split();

    // The dispatcher: one thread, so the handler sees one message at a time
    // and a slow hub call never stops pongs being read.
    let (in_tx, in_rx) = mpsc::channel::<Inbound>();
    let emit_shared = Arc::clone(&shared);
    let emit: Arc<dyn Fn(Outbound) + Send + Sync> = Arc::new(move |o| emit_shared.enqueue(o));
    let perform_tx = Mutex::new(in_tx.clone());
    let perform: Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync> = Arc::new(move |f| {
        let _ = perform_tx.lock().unwrap().send(Inbound::Perform(f));
    });
    let handler = make_handler(emit, perform);
    let dispatch_shared = Arc::clone(&shared);
    let dispatcher = std::thread::Builder::new().name("dspi-link-conn".into()).spawn(move || dispatch_loop(handler, in_rx, dispatch_shared));
    let dispatcher = match dispatcher {
        Ok(d) => d,
        Err(e) => {
            log::warn!("link server: could not start a connection thread: {e}");
            return;
        }
    };

    let writer = tokio::spawn(write_loop(Arc::clone(&shared), sink));
    let watchdog = tokio::spawn(watchdog(Arc::clone(&shared), in_tx.clone()));
    let mut abort_rx = shared.abort_tx.subscribe();

    loop {
        let next = tokio::select! {
            m = stream.next() => m,
            _ = abort_rx.changed() => break,
        };
        let Some(next) = next else { break };
        match next {
            Ok(message) => {
                *shared.last_read.lock().unwrap() = Instant::now();
                match message {
                    Message::Text(t) => deliver(&shared, &in_tx, Inbound::Text(t.as_str().to_string()), t.len()),
                    Message::Binary(b) => {
                        let len = b.len();
                        deliver(&shared, &in_tx, Inbound::Binary(b.to_vec()), len)
                    }
                    Message::Close(_) => {
                        // The client closed: tungstenite answers it (echoing
                        // its code) on the next read; nothing else goes out.
                        let mut st = shared.out.lock().unwrap();
                        st.closing = true;
                        st.queue.clear();
                        st.bytes = 0;
                    }
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                }
            }
            Err(WsError::Capacity(_)) | Err(WsError::Utf8(_)) => {
                // Over limits.max_frame, or text that is not UTF-8: closed
                // rather than buffered, authenticated or not (spec 4). The
                // stream can't be read further.
                shared.close_now(close_code::PROTOCOL_ERROR);
                let deadline = Instant::now() + shared.tuning.close_timeout;
                while Instant::now() < deadline && shared.out.lock().unwrap().close_sent_at.is_none() && !shared.aborted.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                break;
            }
            Err(WsError::ConnectionClosed) | Err(WsError::AlreadyClosed) => break,
            Err(e) => {
                log::debug!("link server: {} read failed: {e}", shared.peer);
                break;
            }
        }
    }

    // The socket is done (close handshake, failure or abort).
    {
        let mut st = shared.out.lock().unwrap();
        st.closing = true;
        st.queue.clear();
        st.bytes = 0;
    }
    shared.aborted.store(true, Ordering::SeqCst);
    let _ = shared.abort_tx.send(true);
    shared.wake_writer.notify_one();
    let _ = writer.await;
    let _ = watchdog.await;
    drop(stream);
    let _ = in_tx.send(Inbound::End);
    let _ = tokio::task::spawn_blocking(move || dispatcher.join()).await;
    log::info!("link server: {} disconnected", shared.peer);
}

fn deliver(shared: &Shared, in_tx: &mpsc::Sender<Inbound>, item: Inbound, len: usize) {
    if shared.refusing() {
        return;
    }
    if shared.in_bytes.fetch_add(len, Ordering::SeqCst) + len > shared.tuning.inbound_limit {
        shared.enqueue(Outbound::Close(close_code::TRY_AGAIN_LATER));
        return;
    }
    let _ = in_tx.send(item);
}

fn dispatch_loop(handler: SessionHandler, rx: mpsc::Receiver<Inbound>, shared: Arc<Shared>) {
    let guarded = |what: &str, f: &mut dyn FnMut()| {
        // A handler bug costs the message, not the session.
        if std::panic::catch_unwind(AssertUnwindSafe(f)).is_err() {
            log::error!("link server: the handler panicked on {what} from {}", shared.peer);
        }
    };
    while let Ok(item) = rx.recv() {
        match item {
            Inbound::Text(t) => {
                shared.in_bytes.fetch_sub(t.len(), Ordering::SeqCst);
                if !shared.refusing() {
                    guarded("a text message", &mut || handler.receive_text(&t));
                }
            }
            Inbound::Binary(b) => {
                shared.in_bytes.fetch_sub(b.len(), Ordering::SeqCst);
                if !shared.refusing() {
                    guarded("a binary message", &mut || handler.receive_binary(&b));
                }
            }
            Inbound::AuthCheck => {
                if !handler.is_authenticated() {
                    log::info!("link server: {} did not authenticate in time", shared.peer);
                    shared.enqueue(Outbound::Close(close_code::AUTH_TIMEOUT));
                }
            }
            Inbound::Perform(f) => {
                let mut f = Some(f);
                guarded("a state change", &mut || {
                    if let Some(f) = f.take() {
                        f()
                    }
                });
            }
            Inbound::End => break,
        }
    }
    guarded("close", &mut || handler.connection_closed());
}

type Sink = futures_util::stream::SplitSink<WebSocketStream<Prefixed>, Message>;

async fn write_loop(shared: Arc<Shared>, mut sink: Sink) {
    let mut abort_rx = shared.abort_tx.subscribe();
    loop {
        tokio::select! {
            _ = shared.wake_writer.notified() => {}
            _ = abort_rx.changed() => return,
        }
        loop {
            let item = match shared.next_out() {
                Next::Item(item) => item,
                Next::Empty => break,
                Next::Closing => return,
            };
            let (message, closing) = match item {
                Out::Text(t) => (Message::Text(t.into()), false),
                Out::Binary(b) => (Message::Binary(b.into()), false),
                Out::Ping => (Message::Ping(Vec::new().into()), false),
                Out::Close(code) => {
                    (Message::Close(Some(CloseFrame { code: CloseCode::from(code), reason: "".into() })), true)
                }
            };
            let sent = tokio::select! {
                r = sink.send(message) => r,
                _ = abort_rx.changed() => return,
            };
            {
                let mut st = shared.out.lock().unwrap();
                st.send_started = None;
                if closing {
                    st.close_sent_at = Some(Instant::now());
                }
            }
            match sent {
                Ok(()) if closing => return,
                Ok(()) => {}
                // A close the peer already acknowledged ends the connection.
                Err(WsError::ConnectionClosed) if closing => return,
                Err(e) => {
                    shared.abort(&format!("send failed: {e}"));
                    return;
                }
            }
        }
    }
}

async fn watchdog(shared: Arc<Shared>, in_tx: mpsc::Sender<Inbound>) {
    let t = shared.tuning.clone();
    let shortest = [t.idle_deadline, t.auth_deadline, t.stall_deadline, t.close_timeout, t.ping_interval].into_iter().min().unwrap();
    let tick = (shortest / 5).clamp(Duration::from_millis(10), Duration::from_millis(500));
    let started = Instant::now();
    let mut last_ping = Instant::now();
    let mut auth_checked = false;
    let mut abort_rx = shared.abort_tx.subscribe();
    let mut interval = tokio::time::interval(tick);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => {}
            _ = abort_rx.changed() => return,
        }
        let (close_sent, send_started, closing) = {
            let st = shared.out.lock().unwrap();
            (st.close_sent_at, st.send_started, st.closing || st.close_queued)
        };
        if close_sent.is_some_and(|at| at.elapsed() >= t.close_timeout) {
            shared.abort("no answer to our close");
            return;
        }
        if send_started.is_some_and(|at| at.elapsed() >= t.stall_deadline) {
            // Spec 5's 1011: a client that isn't reading can't be told.
            shared.abort("client stopped reading (1011)");
            return;
        }
        if closing {
            continue;
        }
        if !auth_checked && started.elapsed() >= t.auth_deadline {
            // Read on the dispatcher, so it never runs alongside a message.
            auth_checked = true;
            let _ = in_tx.send(Inbound::AuthCheck);
        }
        let idle = shared.last_read.lock().unwrap().elapsed();
        if idle >= t.idle_deadline {
            log::info!("link server: {} silent for {:?} (1001)", shared.peer, t.idle_deadline);
            shared.close_now(close_code::GOING_AWAY);
            continue;
        }
        if last_ping.elapsed() >= t.ping_interval {
            last_ping = Instant::now();
            {
                let mut st = shared.out.lock().unwrap();
                if !st.close_queued && !st.closing {
                    st.queue.push_front(Out::Ping);
                }
            }
            shared.wake_writer.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::frames::{CmdResponse, NotifyFrame, PollFrame};
    use crate::link::status::LinkStatus;

    fn shared(high: usize, low: usize) -> Arc<Shared> {
        let tuning = Tuning { outbound_high: high, outbound_low: low, ..Tuning::default() };
        Shared::new("test".into(), tuning, Arc::new(ServerCounters::default()))
    }

    fn drain(s: &Shared) -> Vec<Out> {
        let mut out = Vec::new();
        while let Next::Item(i) = s.next_out() {
            out.push(i);
        }
        out
    }

    fn frame(o: &Out) -> Option<Frame> {
        if let Out::Binary(b) = o { Frame::decode(b).ok() } else { None }
    }

    fn notify(handle: u8) -> Vec<u8> {
        Frame::Notify(NotifyFrame { tag: 1, handle, origin: 0, packet: vec![2, 2, 0, 0] }).encode().unwrap()
    }

    #[test]
    fn a_lagging_client_sheds_polls_and_notifications_and_is_owed_a_resync() {
        let s = shared(100, 10);
        s.enqueue(Outbound::Text("x".repeat(150)));
        assert!(s.out.lock().unwrap().lagging);
        s.enqueue(Outbound::Binary(Frame::Poll(PollFrame { tag: 1, handle: 3, slot: 0, payload: vec![1] }).encode().unwrap()));
        s.enqueue(Outbound::Binary(notify(3)));
        s.enqueue(Outbound::Binary(notify(3)));
        let reply = Frame::CmdResponse(CmdResponse { tag: 9, status: LinkStatus::OK, payload: vec![] });
        s.enqueue(Outbound::Binary(reply.encode().unwrap()));
        assert_eq!(s.counters.frames_shed.load(Ordering::Relaxed), 3);
        let out = drain(&s);
        assert!(matches!(out[0], Out::Text(_)));
        assert_eq!(frame(&out[1]), Some(reply), "a CMD response still queues");
        assert_eq!(frame(&out[2]), Some(Frame::Resync(ResyncFrame { handle: 3, reason: 0 })), "one RESYNC for the device");
        assert_eq!(out.len(), 3);
        // Caught up: frames flow again.
        s.enqueue(Outbound::Binary(notify(3)));
        assert_eq!(drain(&s).len(), 1);
    }

    #[test]
    fn nothing_follows_a_close() {
        let s = shared(1 << 20, 1 << 10);
        s.enqueue(Outbound::Text("a".into()));
        s.enqueue(Outbound::Close(4002));
        s.enqueue(Outbound::Text("b".into()));
        s.enqueue(Outbound::Close(1000));
        let out = drain(&s);
        assert_eq!(out.len(), 2);
        assert!(matches!(out[1], Out::Close(4002)));
    }

    #[test]
    fn close_now_goes_ahead_of_the_queue() {
        let s = shared(1 << 20, 1 << 10);
        s.enqueue(Outbound::Text("a".into()));
        s.close_now(4003);
        let out = drain(&s);
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], Out::Close(4003)));
    }

    #[test]
    fn a_queue_past_its_limit_drops_the_connection() {
        let tuning = Tuning { outbound_limit: 1000, ..Tuning::default() };
        let s = Shared::new("test".into(), tuning, Arc::new(ServerCounters::default()));
        s.enqueue(Outbound::Text("x".repeat(1001)));
        assert!(s.aborted.load(Ordering::SeqCst));
        assert!(matches!(s.next_out(), Next::Closing));
    }
}
