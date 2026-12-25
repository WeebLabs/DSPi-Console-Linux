//! The UDP control link's state machine, with no sockets, threads or
//! clock of its own (sans-IO): requests, datagrams and time go in, datagrams
//! to send, completions and link events come out. [`super::link::UdpLink`]
//! drives it with a socket and two threads; the tests drive it in virtual
//! time.
//!
//! A port of the macOS Console's `UDPControlLink.swift` with the corrections
//! the Windows Console's `UdpControlLink.cs` made:
//!
//! - Two lanes. Reliable: one request in flight, resent on the same seq
//!   (identical bytes) at +150/+300/+600/+1200 ms, then TIMEOUT (~2.25 s).
//!   Disposable (display reads): sent once, dropped after 200 ms, never
//!   blocking the reliable lane.
//! - A guard HELLO goes before a request when this link needs one: a new
//!   socket, or 7 s since the last reply (telemetry does not count). A poll
//!   that needs one is dropped and the HELLO queued.
//! - DISABLED answers to a guard HELLO fail the guarded request and every
//!   queued one, and further requests fail without a datagram for the hello
//!   interval (Windows bug 1: it looped forever and later sent timed-out SETs).
//! - IN_USE after Take Control was pressed retries with the take flag
//!   (Windows bug 4); otherwise it is terminal: ControlTaken if this link
//!   ever held control, else InUse. AUTH is terminal too.
//! - The take flag is set only by [`Engine::take_control`], which only a
//!   person's Take Control reaches. Nothing here sets it by itself.

use std::collections::VecDeque;
use std::time::Duration;

use super::wire::{self, access_status, AccessKind, AccessProblem, Datagram, Liveness, PacketType, Request, TelemetryPacket};
use crate::transport::VcStatus;

/// Every wait the link makes. Tests pass short ones.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// Waits after each send of a reliable request; after the last, TIMEOUT.
    pub resend: Vec<Duration>,
    pub poll_deadline: Duration,
    /// Keepalive HELLO period, and how long a DISABLED HELLO holds off the next.
    pub hello_interval: Duration,
    pub degraded_after: Duration,
    pub offline_after: Duration,
    /// A HELLO goes first again after this long with no reply.
    pub reclaim_after: Duration,
    pub liveness_check: Duration,
    /// Busy ALL_PARAMS_CHUNK retries.
    pub busy_retry_delay: Duration,
    pub busy_retry_window: Duration,
    pub telemetry_enabled: bool,
    pub telemetry_interval: Duration,
    pub telemetry_slow_divider: u8,
    pub telemetry_stall_after: Duration,
    pub telemetry_keepalive: Duration,
    pub telemetry_backoff: Vec<Duration>,
    pub telemetry_evaluate: Duration,
    /// One request on the air at a time across both lanes (BLE: the device
    /// has one message buffer, and a second request is dropped or cuts the
    /// reply off).
    pub single_flight: bool,
    /// Single flight only: after a reliable answer, polls wait this long so
    /// the caller's next write goes first. A poll that has already waited
    /// `poll_deadline` is not held, so meters still move during a drag.
    pub poll_hold: Duration,
    /// A display poll repeated sooner than this is answered from the last reply.
    pub poll_floor: Duration,
    /// STORE.ALL_PARAMS chunk size; it must fit the carrier's largest message.
    pub chunk_size: usize,
}

impl Default for Tuning {
    fn default() -> Self {
        let ms = Duration::from_millis;
        Tuning {
            resend: vec![ms(150), ms(300), ms(600), ms(1200)],
            poll_deadline: ms(200),
            hello_interval: ms(3000),
            degraded_after: ms(4000),
            offline_after: ms(10_000),
            reclaim_after: ms(7000),
            liveness_check: ms(500),
            busy_retry_delay: ms(50),
            busy_retry_window: ms(3000),
            telemetry_enabled: true,
            telemetry_interval: ms(60),
            telemetry_slow_divider: 4,
            telemetry_stall_after: ms(1000),
            telemetry_keepalive: ms(3000),
            telemetry_backoff: [500, 1000, 2000, 4000, 8000, 15_000, 30_000].into_iter().map(ms).collect(),
            telemetry_evaluate: ms(250),
            single_flight: false,
            poll_hold: Duration::ZERO,
            poll_floor: Duration::ZERO,
            chunk_size: wire::CHUNK_MAX,
        }
    }
}

impl Tuning {
    /// How long a reliable request can take at worst.
    pub fn reliable_budget(&self) -> Duration {
        self.resend.iter().sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Reliable,
    /// GETs only: sent once, dropped at the poll deadline.
    Disposable,
}

/// What the device answered: its raw status byte and payload, and how many
/// times the request went out before it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u8,
    pub payload: Vec<u8>,
    pub sends: u32,
}

/// An answer, or why there was none (Timeout, NoDevice).
pub type Outcome = Result<Answer, VcStatus>;

pub type RequestId = u64;

/// One request for the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submit {
    pub kind: PacketType,
    pub b_request: u8,
    pub w_value: u16,
    /// Page in the high byte (the low byte goes as 0).
    pub w_index: u16,
    pub w_length: u16,
    pub payload: Vec<u8>,
    pub delivery: Delivery,
}

impl Submit {
    pub fn get(id: u16, w_value: u16, w_length: u16, delivery: Delivery) -> Submit {
        Submit { kind: PacketType::Get, b_request: id as u8, w_value, w_index: id & 0xFF00, w_length, payload: Vec::new(), delivery }
    }

    pub fn set(id: u16, w_value: u16, payload: &[u8]) -> Submit {
        Submit {
            kind: PacketType::Set,
            b_request: id as u8,
            w_value,
            w_index: id & 0xFF00,
            w_length: payload.len() as u16,
            payload: payload.to_vec(),
            delivery: Delivery::Reliable,
        }
    }

    pub fn hello() -> Submit {
        Submit { kind: PacketType::Hello, b_request: 0, w_value: 0, w_index: 0, w_length: 0, payload: Vec::new(), delivery: Delivery::Reliable }
    }
}

/// This computer as a controller: the same ID and name go to every device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub client_id: [u8; wire::CLIENT_ID_LEN],
    pub name: String,
}

impl Identity {
    pub fn hello_payload(&self, take: bool) -> Vec<u8> {
        wire::hello_payload(&self.client_id, &self.name, take)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    Liveness(Liveness),
    Access(Option<AccessProblem>),
    /// A v2 notification packet.
    Notification(Vec<u8>),
    Telemetry(TelemetryPacket),
    /// A HELLO claimed control afresh: the device ended any telemetry.
    Claim,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Send(Vec<u8>),
    Complete(RequestId, Outcome),
    Event(LinkEvent),
}

/// Counters, for tests and the status JSON.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub sent: u32,
    pub dropped_polls: u32,
    pub stale: u32,
    /// Times the take flag was set (only Take Control sets it).
    pub takes: u32,
}

#[derive(Debug, Clone)]
struct Pending {
    id: RequestId,
    submit: Submit,
    /// Inserted before a request that needed a HELLO.
    guard_hello: bool,
    /// A HELLO sent while control was not known to be ours.
    claims: bool,
    take: bool,
    queued_at: Duration,
}

impl Pending {
    fn hello(guard: bool) -> Pending {
        Pending { id: 0, submit: Submit::hello(), guard_hello: guard, claims: false, take: false, queued_at: Duration::ZERO }
    }
}

#[derive(Debug)]
struct InFlight {
    pending: Pending,
    seq: u16,
    datagram: Vec<u8>,
    sends: u32,
    deadline: Duration,
}

pub struct Engine {
    tuning: Tuning,
    /// Memory only: never logged or persisted here.
    token: [u8; wire::TOKEN_LEN],
    identity: Option<Identity>,
    running: bool,
    seq: u16,
    hello_due: bool,
    take_next: bool,
    ever_held: bool,
    holding: bool,
    disabled_hello_at: Option<Duration>,
    queue: VecDeque<Pending>,
    in_flight: Option<InFlight>,
    polls: VecDeque<Pending>,
    poll_in_flight: Option<InFlight>,
    poll_hold_until: Option<Duration>,
    /// The path was lost and is not back (BLE): nothing can be sent.
    carrier_down: bool,
    last_reply: Option<Duration>,
    last_push: Option<Duration>,
    started_at: Duration,
    liveness: Liveness,
    access: Option<AccessProblem>,
    next_liveness: Option<Duration>,
    counters: Counters,
    out: Vec<Action>,
}

impl Engine {
    /// `seq` is the starting sequence number (random in use: a seq from an
    /// earlier run must not read as a resend to the device's dedupe).
    pub fn new(token: &[u8], identity: Option<Identity>, tuning: Tuning, seq: u16) -> Engine {
        let mut t = [0u8; wire::TOKEN_LEN];
        let n = token.len().min(wire::TOKEN_LEN);
        t[..n].copy_from_slice(&token[..n]);
        Engine {
            tuning,
            token: t,
            identity,
            running: false,
            seq,
            hello_due: true,
            take_next: false,
            ever_held: false,
            holding: false,
            disabled_hello_at: None,
            queue: VecDeque::new(),
            in_flight: None,
            polls: VecDeque::new(),
            poll_in_flight: None,
            poll_hold_until: None,
            carrier_down: false,
            last_reply: None,
            last_push: None,
            started_at: Duration::ZERO,
            liveness: Liveness::Idle,
            access: None,
            next_liveness: None,
            counters: Counters::default(),
            out: Vec::new(),
        }
    }

    // ── Observers ──

    pub fn tuning(&self) -> &Tuning {
        &self.tuning
    }
    pub fn liveness(&self) -> Liveness {
        self.liveness
    }
    pub fn access(&self) -> Option<&AccessProblem> {
        self.access.as_ref()
    }
    pub fn holding(&self) -> bool {
        self.holding
    }
    pub fn running(&self) -> bool {
        self.running
    }
    pub fn is_open_mode(&self) -> bool {
        self.token.iter().all(|&b| b == 0)
    }
    pub fn counters(&self) -> Counters {
        self.counters
    }
    pub fn last_reply(&self) -> Option<Duration> {
        self.last_reply
    }
    pub fn take_pending(&self) -> bool {
        self.take_next
    }

    /// Everything the last calls produced, in order.
    pub fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.out)
    }

    /// When `on_tick` next has something to do.
    pub fn next_deadline(&self) -> Option<Duration> {
        [self.in_flight.as_ref().map(|f| f.deadline), self.poll_in_flight.as_ref().map(|f| f.deadline), self.next_liveness, self.poll_hold_until]
            .into_iter()
            .flatten()
            .min()
    }

    // ── Lifecycle ──

    /// False when already running.
    pub fn start(&mut self, now: Duration) -> bool {
        if self.running {
            return false;
        }
        self.running = true;
        self.carrier_down = false;
        self.last_reply = None;
        self.last_push = None;
        self.started_at = now;
        self.disabled_hello_at = None;
        self.hello_due = true;
        self.next_liveness = Some(now + self.tuning.liveness_check);
        self.evaluate_liveness(now);
        true
    }

    /// Says BYE once when holding (no ack awaited), fails everything waiting.
    pub fn stop(&mut self, _now: Duration) {
        if !self.running {
            return;
        }
        self.running = false;
        let was_holding = self.holding;
        self.holding = false;
        if was_holding && self.identity.is_some() {
            self.seq = self.seq.wrapping_add(1);
            self.counters.sent += 1;
            self.out.push(Action::Send(Request::new(PacketType::Bye, self.seq, &self.token).encode()));
        }
        self.next_liveness = None;
        self.fail_all(VcStatus::NoDevice);
        self.set_liveness(Liveness::Idle);
    }

    /// A new socket replaced the old one: the device sees a new address, so
    /// HELLO first, and the request in flight goes again now.
    pub fn socket_replaced(&mut self) {
        self.hello_due = true;
        if let Some(f) = &self.in_flight {
            if f.sends > 0 {
                self.out.push(Action::Send(f.datagram.clone()));
            }
        }
    }

    /// A path that takes a while to come up (a BLE connection) is up: the
    /// device does not know this computer on it, so HELLO first; a request
    /// made while it was coming up goes out now.
    pub fn carrier_opened(&mut self, now: Duration) {
        if !self.running {
            return;
        }
        self.carrier_down = false;
        self.hello_due = true;
        if self.in_flight.is_some() {
            self.transmit(now);
        }
        self.pump(now);
        self.pump_poll(now);
    }

    /// The path is gone (a BLE disconnect): everything is answered and the
    /// link reads offline at once, rather than after `offline_after` of silence.
    pub fn carrier_lost(&mut self, now: Duration) {
        if !self.running {
            return;
        }
        self.carrier_down = true;
        self.holding = false;
        self.hello_due = true;
        self.fail_all(VcStatus::NoDevice);
        self.evaluate_liveness(now);
    }

    /// A person pressed Take Control: the next HELLO displaces the holder.
    /// The only way the take flag is ever set.
    pub fn take_control(&mut self) {
        if self.access.as_ref().is_some_and(|a| a.is_held_elsewhere()) {
            self.set_access(None);
        }
        self.take_next = true;
        self.counters.takes += 1;
        self.hello_due = true;
        self.ever_held = false;
    }

    /// Connecting without taking: one more plain HELLO is allowed after a
    /// held-elsewhere problem (a person picked the device again).
    pub fn prepare_to_connect(&mut self) {
        if self.access.as_ref().is_some_and(|a| a.is_held_elsewhere()) {
            self.set_access(None);
        }
        self.take_next = false;
        self.hello_due = true;
        self.ever_held = false;
    }

    /// Start over with another token (all zero for open mode).
    pub fn reset(&mut self, now: Duration, token: &[u8]) {
        self.stop(now);
        self.token = [0; wire::TOKEN_LEN];
        let n = token.len().min(wire::TOKEN_LEN);
        self.token[..n].copy_from_slice(&token[..n]);
        self.set_access(None);
        self.start(now);
    }

    // ── Requests ──

    pub fn submit(&mut self, now: Duration, id: RequestId, mut submit: Submit) {
        // After AUTH the device mutes bad-token replies, and after IN_USE this
        // computer is not the controller: nothing more is sent until a person acts.
        if !self.running || self.carrier_down || self.access.as_ref().is_some_and(|a| a.is_terminal()) {
            self.out.push(Action::Complete(id, Err(VcStatus::NoDevice)));
            return;
        }
        if submit.kind != PacketType::Get {
            submit.delivery = Delivery::Reliable;
        }
        let p = Pending { id, submit, guard_hello: false, claims: false, take: false, queued_at: now };
        if p.submit.delivery == Delivery::Disposable {
            self.polls.push_back(p);
            self.pump_poll(now);
        } else {
            self.queue.push_back(p);
            self.pump(now);
        }
    }

    /// The caller stopped waiting: a queued request is never sent late, one
    /// in flight is no longer resent.
    pub fn abandon(&mut self, now: Duration, id: RequestId) {
        if let Some(i) = self.queue.iter().position(|p| p.id == id) {
            self.queue.remove(i);
            self.out.push(Action::Complete(id, Err(VcStatus::Timeout)));
        } else if let Some(i) = self.polls.iter().position(|p| p.id == id) {
            self.polls.remove(i);
            self.out.push(Action::Complete(id, Err(VcStatus::Timeout)));
        } else if self.in_flight.as_ref().is_some_and(|f| f.pending.id == id && id != 0) {
            self.finish(now, Err(VcStatus::Timeout));
        } else if self.poll_in_flight.as_ref().is_some_and(|f| f.pending.id == id && id != 0) {
            self.finish_poll(now, Err(VcStatus::Timeout));
        }
    }

    fn disabled_backoff(&self, now: Duration) -> bool {
        self.disabled_hello_at.is_some_and(|at| now.saturating_sub(at) < self.tuning.hello_interval)
    }

    fn needs_hello(&self, now: Duration) -> bool {
        self.hello_due || self.last_reply.is_none_or(|last| now.saturating_sub(last) >= self.tuning.reclaim_after)
    }

    fn encode(&self, p: &Pending, seq: u16) -> Vec<u8> {
        let s = &p.submit;
        let mut r = Request::new(s.kind, seq, &self.token);
        r.b_request = s.b_request;
        r.w_value = s.w_value;
        r.w_index = wire::wire_index(s.w_index);
        r.w_length = s.w_length;
        r.payload = s.payload.clone();
        r.encode()
    }

    fn pump_poll(&mut self, now: Duration) {
        if self.poll_in_flight.is_some() || !self.running || self.polls.is_empty() {
            return;
        }
        if self.tuning.single_flight {
            // One on the air: a waiting reliable request goes first.
            if self.in_flight.is_some() || !self.queue.is_empty() || self.poll_hold_until.is_some_and(|t| now < t) {
                return;
            }
        }
        if self.identity.is_some() && self.needs_hello(now) {
            let hello_queued = self.in_flight.as_ref().is_some_and(|f| f.pending.submit.kind == PacketType::Hello)
                || self.queue.iter().any(|q| q.submit.kind == PacketType::Hello);
            if !hello_queued && !self.disabled_backoff(now) {
                self.queue.push_back(Pending::hello(false));
                self.pump(now);
            }
            let dropped: Vec<Pending> = self.polls.drain(..).collect();
            self.counters.dropped_polls += dropped.len() as u32;
            for d in dropped {
                self.out.push(Action::Complete(d.id, Err(VcStatus::Timeout)));
            }
            return;
        }
        let p = self.polls.pop_front().unwrap();
        self.seq = self.seq.wrapping_add(1);
        let datagram = self.encode(&p, self.seq);
        self.counters.sent += 1;
        self.out.push(Action::Send(datagram.clone()));
        self.poll_in_flight = Some(InFlight { pending: p, seq: self.seq, datagram, sends: 1, deadline: now + self.tuning.poll_deadline });
    }

    fn finish_poll(&mut self, now: Duration, result: Outcome) {
        let Some(f) = self.poll_in_flight.take() else { return };
        self.out.push(Action::Complete(f.pending.id, result));
        self.pump(now);
        self.pump_poll(now);
    }

    fn pump(&mut self, now: Duration) {
        if self.in_flight.is_some() || !self.running || self.queue.is_empty() {
            return;
        }
        if self.tuning.single_flight && self.poll_in_flight.is_some() {
            return;
        }
        if self.identity.is_some()
            && self.needs_hello(now)
            && !matches!(self.queue[0].submit.kind, PacketType::Hello | PacketType::Bye)
        {
            // Control is off on the device: answer what needs a HELLO now
            // rather than send one per request (the keepalive tries again).
            if self.disabled_backoff(now) {
                self.fail_queued(VcStatus::NoDevice);
                return;
            }
            self.queue.push_front(Pending::hello(true));
        }
        let mut p = self.queue.pop_front().unwrap();
        if p.submit.kind == PacketType::Hello {
            p.take = self.take_next;
            p.claims = self.needs_hello(now) || self.take_next || !self.holding;
            if let Some(id) = &self.identity {
                p.submit.payload = id.hello_payload(self.take_next);
                p.submit.w_length = p.submit.payload.len() as u16;
            }
        }
        self.seq = self.seq.wrapping_add(1);
        let datagram = self.encode(&p, self.seq);
        self.in_flight = Some(InFlight { pending: p, seq: self.seq, datagram, sends: 0, deadline: now });
        self.transmit(now);
    }

    fn transmit(&mut self, now: Duration) {
        let n = self.tuning.resend.len().max(1);
        let Some(f) = self.in_flight.as_mut() else { return };
        f.sends += 1;
        self.counters.sent += 1;
        let wait = self.tuning.resend.get((f.sends as usize).min(n) - 1).copied().unwrap_or(Duration::from_millis(150));
        f.deadline = now + wait;
        self.out.push(Action::Send(f.datagram.clone()));
    }

    fn finish(&mut self, now: Duration, result: Outcome) {
        let Some(f) = self.in_flight.take() else { return };
        let failed = result.is_err();
        if self.tuning.single_flight && !self.tuning.poll_hold.is_zero() {
            let starved = self.polls.front().is_some_and(|p| now.saturating_sub(p.queued_at) >= self.tuning.poll_deadline);
            self.poll_hold_until = (!starved).then(|| now + self.tuning.poll_hold);
        }
        self.complete(f.pending.id, result.clone());
        // The device did not answer the HELLO: the request it guarded fails the same way.
        if f.pending.guard_hello && failed {
            if let Some(guarded) = self.queue.pop_front() {
                self.complete(guarded.id, result);
            }
        }
        self.pump(now);
        self.pump_poll(now);
    }

    fn complete(&mut self, id: RequestId, result: Outcome) {
        if id != 0 {
            self.out.push(Action::Complete(id, result));
        }
    }

    fn fail_queued(&mut self, status: VcStatus) {
        let waiting: Vec<Pending> = self.queue.drain(..).chain(self.polls.drain(..)).collect();
        for p in waiting {
            self.complete(p.id, Err(status));
        }
    }

    fn fail_all(&mut self, status: VcStatus) {
        self.poll_hold_until = None;
        let mut waiting = Vec::new();
        if let Some(f) = self.in_flight.take() {
            waiting.push(f.pending);
        }
        waiting.extend(self.queue.drain(..));
        if let Some(f) = self.poll_in_flight.take() {
            waiting.push(f.pending);
        }
        waiting.extend(self.polls.drain(..));
        for p in waiting {
            self.complete(p.id, Err(status));
        }
    }

    fn become_terminal(&mut self, problem: AccessProblem) {
        self.holding = false;
        self.take_next = false;
        self.set_access(Some(problem));
        self.set_liveness(Liveness::Offline);
        self.fail_all(VcStatus::NoDevice);
    }

    // ── Time ──

    pub fn on_tick(&mut self, now: Duration) {
        if self.in_flight.as_ref().is_some_and(|f| f.deadline <= now) {
            let sends = self.in_flight.as_ref().unwrap().sends as usize;
            if sends < self.tuning.resend.len() {
                self.transmit(now);
            } else {
                self.finish(now, Err(VcStatus::Timeout));
            }
        }
        if self.poll_in_flight.as_ref().is_some_and(|f| f.deadline <= now) {
            self.counters.dropped_polls += 1;
            self.finish_poll(now, Err(VcStatus::Timeout));
        }
        if self.poll_hold_until.is_some_and(|t| t <= now) {
            self.poll_hold_until = None;
            self.pump_poll(now);
        }
        if self.next_liveness.is_some_and(|t| t <= now) {
            self.next_liveness = Some(now + self.tuning.liveness_check);
            self.evaluate_liveness(now);
        }
    }

    // ── Datagrams ──

    pub fn on_datagram(&mut self, now: Duration, data: &[u8]) {
        if !self.running {
            return;
        }
        match wire::decode(data) {
            Some(Datagram::Notification(pkt)) => {
                if pkt.first() == Some(&0x02) {
                    self.out.push(Action::Event(LinkEvent::Notification(pkt)));
                }
            }
            Some(Datagram::Telemetry(t)) => {
                if !self.holding || self.access.is_some() {
                    return;
                }
                self.last_push = Some(now);
                self.out.push(Action::Event(LinkEvent::Telemetry(t)));
            }
            Some(Datagram::ControlTaken(name)) => {
                // A notice racing this computer's own take is from before it.
                let taking = self.take_next && self.in_flight.as_ref().is_some_and(|f| f.pending.submit.kind == PacketType::Hello);
                if !self.holding || taking {
                    return;
                }
                self.become_terminal(AccessProblem::control_taken(Some(name).filter(|n| !n.is_empty())));
            }
            Some(Datagram::Reply(r)) => self.handle_reply(now, r),
            None => {}
        }
    }

    fn handle_reply(&mut self, now: Duration, r: wire::Reply) {
        // Seqs are never reused, so a late reply to a dropped poll matches
        // nothing and cannot answer a later request.
        let reliable = if self.in_flight.as_ref().is_some_and(|f| f.seq == r.seq && f.pending.submit.kind == r.kind) {
            true
        } else if self.poll_in_flight.as_ref().is_some_and(|f| f.seq == r.seq && f.pending.submit.kind == r.kind) {
            false
        } else {
            self.counters.stale += 1;
            return;
        };
        let (sends, kind, take) = {
            let f = if reliable { self.in_flight.as_ref() } else { self.poll_in_flight.as_ref() }.unwrap();
            (f.sends, f.pending.submit.kind, f.pending.take)
        };
        let answer = Answer { status: r.status, payload: r.payload.clone(), sends };
        match r.status {
            access_status::AUTH => {
                let p = if self.is_open_mode() { AccessProblem::OPEN_MODE_OFF } else { AccessProblem::TOKEN_REJECTED };
                self.become_terminal(p);
                return;
            }
            access_status::DISABLED => {
                // Control is off on the device. Nothing is resent, and the
                // next request says HELLO again.
                self.set_access(Some(AccessProblem::CONTROL_DISABLED));
                self.set_liveness(Liveness::Offline);
                self.holding = false;
                self.hello_due = true;
                if reliable && kind == PacketType::Hello {
                    self.disabled_hello_at = Some(now);
                    let f = self.in_flight.take().unwrap();
                    self.complete(f.pending.id, Ok(answer));
                    // The guarded request and those behind it would only meet DISABLED.
                    self.fail_queued(VcStatus::NoDevice);
                    return;
                }
            }
            access_status::IN_USE if self.take_next && !(kind == PacketType::Hello && take) => {
                // Take Control was pressed after this went out: it met the
                // other holder, but the take is still to be sent.
                self.retry_with_take(now, reliable, answer);
                return;
            }
            access_status::IN_USE => {
                // Only a HELLO's IN_USE names the holder.
                let name = (r.kind == PacketType::Hello).then(|| wire::holder_name(&r.payload)).filter(|n| !n.is_empty());
                let p = if self.ever_held { AccessProblem::control_taken(name) } else { AccessProblem::in_use(name) };
                self.become_terminal(p);
                return;
            }
            _ => {
                if self.access.as_ref().is_some_and(|a| a.kind == AccessKind::ControlDisabled) {
                    self.set_access(None);
                }
                self.disabled_hello_at = None;
                self.last_reply = Some(now);
                if r.kind == PacketType::Hello && r.status == 0 {
                    self.hello_due = false;
                    self.take_next = false;
                    self.ever_held = true;
                    self.holding = true;
                    let claims = if reliable { self.in_flight.as_ref().is_some_and(|f| f.pending.claims) } else { false };
                    if claims {
                        self.out.push(Action::Event(LinkEvent::Claim));
                    }
                }
                self.evaluate_liveness(now);
            }
        }
        if reliable {
            self.finish(now, Ok(answer));
        } else {
            self.finish_poll(now, Ok(answer));
        }
    }

    fn retry_with_take(&mut self, now: Duration, reliable: bool, answer: Answer) {
        self.hello_due = true;
        if !reliable {
            let f = self.poll_in_flight.take().unwrap();
            self.complete(f.pending.id, Err(VcStatus::Timeout));
            let hello_waiting = self.queue.iter().any(|q| q.submit.kind == PacketType::Hello)
                || self.in_flight.as_ref().is_some_and(|f| f.pending.submit.kind == PacketType::Hello);
            if !hello_waiting {
                self.queue.push_front(Pending::hello(false));
            }
            self.pump(now);
            self.pump_poll(now);
            return;
        }
        let f = self.in_flight.take().unwrap();
        let mut p = f.pending;
        if p.submit.kind == PacketType::Hello {
            // A guard HELLO is simply replaced by the take; an asked-for one is answered.
            if !p.guard_hello {
                self.complete(p.id, Ok(answer));
                if self.queue.is_empty() {
                    self.queue.push_back(Pending::hello(false));
                }
            }
        } else {
            // Refused with IN_USE, so not run: safe to send again on a new seq.
            p.guard_hello = false;
            self.queue.push_front(p);
        }
        self.pump(now);
    }

    // ── Liveness ──

    fn evaluate_liveness(&mut self, now: Duration) {
        if !self.running {
            return;
        }
        if self.access.is_some() || self.carrier_down {
            self.set_liveness(Liveness::Offline);
            return;
        }
        let heard = match (self.last_reply, self.last_push) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let next = match heard {
            Some(last) => {
                let age = now.saturating_sub(last);
                if age < self.tuning.degraded_after {
                    Liveness::Online
                } else if age < self.tuning.offline_after {
                    Liveness::Degraded
                } else {
                    Liveness::Offline
                }
            }
            None if now.saturating_sub(self.started_at) < self.tuning.offline_after => Liveness::Idle,
            None => Liveness::Offline,
        };
        self.set_liveness(next);
    }

    fn set_liveness(&mut self, v: Liveness) {
        if self.liveness != v {
            self.liveness = v;
            self.out.push(Action::Event(LinkEvent::Liveness(v)));
        }
    }

    fn set_access(&mut self, v: Option<AccessProblem>) {
        if self.access != v {
            self.access = v.clone();
            self.out.push(Action::Event(LinkEvent::Access(v)));
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// Tests: the link in virtual time (macOS WiFiTransportTests and
// WiFiControlHolderTests, Windows WifiLinkTests)
// ═══════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wifi::wire::Reply;

    const TOKEN: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    struct Rig {
        e: Engine,
        now: Duration,
        sent: Vec<Request>,
        done: Vec<(RequestId, Outcome)>,
        events: Vec<LinkEvent>,
    }

    fn ident() -> Identity {
        Identity { client_id: [9; 8], name: "Desk".into() }
    }

    impl Rig {
        fn new() -> Rig {
            Rig::with(&TOKEN, Some(ident()))
        }
        fn with(token: &[u8], id: Option<Identity>) -> Rig {
            let mut r = Rig { e: Engine::new(token, id, Tuning::default(), 100), now: Duration::ZERO, sent: vec![], done: vec![], events: vec![] };
            r.e.start(r.now);
            r.drain();
            r
        }
        fn drain(&mut self) {
            for a in self.e.take_actions() {
                match a {
                    Action::Send(d) => self.sent.push(Request::decode(&d).expect("request")),
                    Action::Complete(id, o) => self.done.push((id, o)),
                    Action::Event(ev) => self.events.push(ev),
                }
            }
        }
        fn advance(&mut self, ms: u64) {
            let end = self.now + Duration::from_millis(ms);
            while let Some(d) = self.e.next_deadline().filter(|d| *d <= end) {
                self.now = d.max(self.now);
                self.e.on_tick(self.now);
                self.drain();
            }
            self.now = end;
            self.e.on_tick(self.now);
            self.drain();
        }
        fn submit(&mut self, id: RequestId, s: Submit) {
            self.e.submit(self.now, id, s);
            self.drain();
        }
        fn reply_to(&mut self, req: &Request, status: u8, payload: &[u8]) {
            let d = Reply { kind: req.kind, seq: req.seq, status, payload: payload.to_vec() }.encode();
            self.e.on_datagram(self.now, &d);
            self.drain();
        }
        fn last(&self) -> Request {
            self.sent.last().unwrap().clone()
        }
        fn outcome(&self, id: RequestId) -> Option<&Outcome> {
            self.done.iter().find(|(i, _)| *i == id).map(|(_, o)| o)
        }
        /// HELLO answered OK, so the link holds control.
        fn hold(&mut self) {
            self.submit(99, Submit::hello());
            let h = self.last();
            assert_eq!(h.kind, PacketType::Hello);
            self.reply_to(&h, 0, &[]);
            assert!(self.e.holding());
        }
    }

    fn levels() -> Submit {
        Submit::get(0x0910, 0, 41, Delivery::Reliable)
    }

    #[test]
    fn first_request_is_preceded_by_hello_with_identity() {
        let mut r = Rig::new();
        r.submit(1, levels());
        assert_eq!(r.sent.len(), 1);
        let h = r.last();
        assert_eq!(h.kind, PacketType::Hello);
        assert_eq!(h.token, TOKEN);
        assert_eq!(h.payload, ident().hello_payload(false));
        assert_eq!(h.w_length, 33);
        r.reply_to(&h, 0, &[]);
        assert!(r.events.contains(&LinkEvent::Claim));
        let g = r.last();
        assert_eq!(g.kind, PacketType::Get);
        assert_eq!(g.w_index, 0x0900);
        assert_eq!(g.b_request, 0x10);
        r.reply_to(&g, 0, &[7; 41]);
        assert_eq!(r.outcome(1), Some(&Ok(Answer { status: 0, payload: vec![7; 41], sends: 1 })));
        assert_eq!(r.e.liveness(), Liveness::Online);
    }

    #[test]
    fn lost_request_is_resent_on_the_same_seq_with_identical_bytes_on_schedule() {
        let mut r = Rig::new();
        r.hold();
        r.submit(1, Submit::set(0x0521, 2, &[0, 0, 128, 63]));
        let first = r.last();
        let n = r.sent.len();
        r.advance(149);
        assert_eq!(r.sent.len(), n);
        r.advance(1);
        assert_eq!(r.sent.len(), n + 1);
        assert_eq!(r.last(), first);
        r.advance(300);
        assert_eq!(r.sent.len(), n + 2);
        r.advance(600);
        assert_eq!(r.sent.len(), n + 3);
        assert!(r.sent[n..].iter().all(|q| *q == first));
        r.advance(1199);
        assert!(r.outcome(1).is_none());
        r.advance(1);
        assert_eq!(r.outcome(1), Some(&Err(VcStatus::Timeout)));
        assert_eq!(r.sent.len(), n + 3, "four sends in all");
    }

    #[test]
    fn reply_reports_how_many_sends_it_took() {
        let mut r = Rig::new();
        r.hold();
        r.submit(1, Submit::set(0x0521, 2, &[0; 4]));
        r.advance(150);
        let q = r.last();
        r.reply_to(&q, 0, &[]);
        assert_eq!(r.outcome(1).unwrap().as_ref().unwrap().sends, 2);
    }

    #[test]
    fn one_request_in_flight() {
        let mut r = Rig::new();
        r.hold();
        let n = r.sent.len();
        r.submit(1, levels());
        r.submit(2, levels());
        assert_eq!(r.sent.len(), n + 1);
        let a = r.last();
        r.reply_to(&a, 0, &[1]);
        assert_eq!(r.sent.len(), n + 2);
        assert_ne!(r.last().seq, a.seq);
    }

    #[test]
    fn starting_seq_is_random_per_instance() {
        let a = crate::wifi::clock::random_u16();
        let b = (0..8).map(|_| crate::wifi::clock::random_u16()).collect::<Vec<_>>();
        assert!(b.iter().any(|&x| x != a));
    }

    #[test]
    fn poll_is_sent_once_and_dropped_at_its_deadline() {
        let mut r = Rig::new();
        r.hold();
        let n = r.sent.len();
        r.submit(5, Submit::get(0x0910, 0, 41, Delivery::Disposable));
        assert_eq!(r.sent.len(), n + 1);
        r.advance(199);
        assert!(r.outcome(5).is_none());
        r.advance(1);
        assert_eq!(r.outcome(5), Some(&Err(VcStatus::Timeout)));
        r.advance(3000);
        assert_eq!(r.sent.len(), n + 1, "never resent");
        assert_eq!(r.e.counters().dropped_polls, 1);
    }

    #[test]
    fn only_plain_gets_are_disposable() {
        let mut r = Rig::new();
        r.hold();
        let mut s = Submit::set(0x0521, 0, &[0; 4]);
        s.delivery = Delivery::Disposable;
        r.submit(1, s);
        r.advance(150);
        let q = r.last();
        assert_eq!(r.sent.iter().filter(|x| **x == q).count(), 2, "a SET is resent: it went reliable");
    }

    #[test]
    fn late_reply_is_never_taken_for_a_later_poll() {
        let mut r = Rig::new();
        r.hold();
        r.submit(1, Submit::get(0x0910, 0, 41, Delivery::Disposable));
        let old = r.last();
        r.advance(200);
        r.submit(2, Submit::get(0x0910, 0, 41, Delivery::Disposable));
        r.reply_to(&old, 0, &[1]);
        assert!(r.outcome(2).is_none());
        assert_eq!(r.e.counters().stale, 1);
        let new = r.last();
        r.reply_to(&new, 0, &[2]);
        assert_eq!(r.outcome(2).unwrap().as_ref().unwrap().payload, vec![2]);
    }

    #[test]
    fn polls_keep_flowing_while_a_reliable_request_resends() {
        let mut r = Rig::new();
        r.hold();
        r.submit(1, Submit::set(0x0521, 0, &[0; 4]));
        r.submit(2, Submit::get(0x0910, 0, 41, Delivery::Disposable));
        let p = r.last();
        assert_eq!(p.kind, PacketType::Get);
        r.reply_to(&p, 0, &[3]);
        assert!(r.outcome(2).unwrap().is_ok());
        assert!(r.outcome(1).is_none());
    }

    #[test]
    fn poll_before_hello_is_dropped_and_hello_goes_first() {
        let mut r = Rig::new();
        r.submit(1, Submit::get(0x0910, 0, 41, Delivery::Disposable));
        assert_eq!(r.outcome(1), Some(&Err(VcStatus::Timeout)));
        assert_eq!(r.sent.len(), 1);
        assert_eq!(r.last().kind, PacketType::Hello);
    }

    #[test]
    fn dropped_polls_alone_never_mark_the_device_offline() {
        let mut r = Rig::new();
        r.hold();
        for i in 0..20 {
            r.submit(10 + i, Submit::get(0x0910, 0, 41, Delivery::Disposable));
            r.advance(200);
        }
        // 4 s passed with only polls lost: degraded at most, never offline.
        assert_ne!(r.e.liveness(), Liveness::Offline);
    }

    #[test]
    fn liveness_degrades_goes_offline_and_recovers() {
        let mut r = Rig::new();
        r.hold();
        assert_eq!(r.e.liveness(), Liveness::Online);
        r.advance(4000);
        assert_eq!(r.e.liveness(), Liveness::Degraded);
        r.advance(6000);
        assert_eq!(r.e.liveness(), Liveness::Offline);
        r.submit(1, levels());
        // 10 s quiet: a HELLO goes first again.
        let h = r.last();
        assert_eq!(h.kind, PacketType::Hello);
        r.reply_to(&h, 0, &[]);
        assert_eq!(r.e.liveness(), Liveness::Online);
    }

    #[test]
    fn never_answered_goes_offline_after_the_offline_time() {
        let mut r = Rig::new();
        assert_eq!(r.e.liveness(), Liveness::Idle);
        r.advance(9500);
        assert_eq!(r.e.liveness(), Liveness::Idle);
        r.advance(1000);
        assert_eq!(r.e.liveness(), Liveness::Offline);
    }

    #[test]
    fn auth_goes_offline_and_stops_sending() {
        let mut r = Rig::new();
        r.submit(1, levels());
        let h = r.last();
        r.reply_to(&h, access_status::AUTH, &[]);
        assert_eq!(r.e.access(), Some(&AccessProblem::TOKEN_REJECTED));
        assert_eq!(r.e.liveness(), Liveness::Offline);
        assert_eq!(r.outcome(1), Some(&Err(VcStatus::NoDevice)));
        let n = r.sent.len();
        r.submit(2, levels());
        assert_eq!(r.outcome(2), Some(&Err(VcStatus::NoDevice)));
        r.advance(10_000);
        assert_eq!(r.sent.len(), n);
    }

    #[test]
    fn open_mode_accepts_no_token_and_auth_means_open_mode_off() {
        let mut r = Rig::with(&[], Some(ident()));
        assert!(r.e.is_open_mode());
        r.submit(1, levels());
        let h = r.last();
        assert_eq!(h.token, [0; 8]);
        r.reply_to(&h, access_status::AUTH, &[]);
        assert_eq!(r.e.access(), Some(&AccessProblem::OPEN_MODE_OFF));
    }

    #[test]
    fn disabled_maps_to_control_disabled_and_recovers() {
        let mut r = Rig::new();
        r.hold();
        r.submit(1, levels());
        let g = r.last();
        r.reply_to(&g, access_status::DISABLED, &[]);
        assert_eq!(r.e.access(), Some(&AccessProblem::CONTROL_DISABLED));
        assert_eq!(r.outcome(1).unwrap().as_ref().unwrap().status, access_status::DISABLED);
        assert!(!r.e.holding());
        // Not terminal: control coming back starts a new claim.
        r.advance(3000);
        r.submit(2, levels());
        let h = r.last();
        assert_eq!(h.kind, PacketType::Hello);
        r.reply_to(&h, 0, &[]);
        assert_eq!(r.e.access(), None);
        let g = r.last();
        r.reply_to(&g, 0, &[1]);
        assert!(r.outcome(2).unwrap().is_ok());
    }

    /// Windows bug 1: a DISABLED reply to a guard HELLO looped forever and
    /// later sent timed-out SETs.
    #[test]
    fn regression_bug01_disabled_hello_fails_the_guarded_request_and_does_not_flood() {
        let mut r = Rig::new();
        r.submit(1, Submit::set(0x0521, 0, &[0; 4]));
        r.submit(2, Submit::set(0x0521, 1, &[0; 4]));
        let h = r.last();
        assert_eq!(h.kind, PacketType::Hello);
        r.reply_to(&h, access_status::DISABLED, &[]);
        assert_eq!(r.outcome(1), Some(&Err(VcStatus::NoDevice)));
        assert_eq!(r.outcome(2), Some(&Err(VcStatus::NoDevice)));
        let n = r.sent.len();
        // More requests inside the hello interval fail without a datagram.
        for i in 0..10 {
            r.submit(10 + i, Submit::set(0x0521, 0, &[0; 4]));
        }
        assert_eq!(r.sent.len(), n);
        // Nothing is sent late either.
        r.advance(2900);
        assert_eq!(r.sent.len(), n);
        assert!(!r.sent.iter().any(|q| q.kind == PacketType::Set));
        // After the interval a request says HELLO again.
        r.advance(200);
        r.submit(30, Submit::set(0x0521, 0, &[0; 4]));
        assert_eq!(r.last().kind, PacketType::Hello);
    }

    #[test]
    fn disabled_to_a_request_says_hello_again_next() {
        let mut r = Rig::new();
        r.hold();
        r.submit(1, levels());
        let g = r.last();
        r.reply_to(&g, access_status::DISABLED, &[]);
        r.submit(2, levels());
        assert_eq!(r.last().kind, PacketType::Hello);
    }

    fn name_payload(n: &str) -> Vec<u8> {
        let mut p = vec![0u8; 24];
        p[..n.len()].copy_from_slice(n.as_bytes());
        p
    }

    #[test]
    fn second_controller_is_refused_with_the_holders_name_and_then_sends_nothing() {
        let mut r = Rig::new();
        r.submit(1, levels());
        let h = r.last();
        r.reply_to(&h, access_status::IN_USE, &name_payload("Ann's Mac"));
        assert_eq!(r.e.access(), Some(&AccessProblem::in_use(Some("Ann's Mac".into()))));
        assert_eq!(r.outcome(1), Some(&Err(VcStatus::NoDevice)));
        let n = r.sent.len();
        r.submit(2, levels());
        r.advance(20_000);
        assert_eq!(r.sent.len(), n);
    }

    #[test]
    fn in_use_on_a_get_names_nobody() {
        let mut r = Rig::new();
        r.hold();
        r.submit(1, levels());
        let g = r.last();
        r.reply_to(&g, access_status::IN_USE, &name_payload("x"));
        // Held before: it was taken.
        assert_eq!(r.e.access(), Some(&AccessProblem::control_taken(None)));
    }

    #[test]
    fn take_control_displaces_and_the_notice_ends_the_old_holder() {
        // This link takes control.
        let mut r = Rig::new();
        r.submit(1, levels());
        let h = r.last();
        r.reply_to(&h, access_status::IN_USE, &name_payload("Ann"));
        r.e.take_control();
        assert_eq!(r.e.access(), None);
        r.submit(2, levels());
        let t = r.last();
        assert_eq!(t.kind, PacketType::Hello);
        assert_eq!(t.payload[32], 1, "take flag");
        r.reply_to(&t, 0, &[]);
        assert!(r.e.holding());
        assert!(!r.e.take_pending());
        // The displaced link gets the notice and stops.
        let mut old = Rig::new();
        old.hold();
        let taken = [&[0xA5u8, 0x41, 0, 0, 24, 0][..], &name_payload("Desk")].concat();
        old.e.on_datagram(old.now, &taken);
        old.drain();
        assert_eq!(old.e.access(), Some(&AccessProblem::control_taken(Some("Desk".into()))));
        let n = old.sent.len();
        old.submit(1, levels());
        old.advance(30_000);
        assert_eq!(old.sent.len(), n, "a displaced link never reclaims by itself");
    }

    #[test]
    fn taken_notice_ignored_unless_holding() {
        let mut r = Rig::new();
        let taken = [&[0xA5u8, 0x41, 0, 0, 24, 0][..], &name_payload("Desk")].concat();
        r.e.on_datagram(r.now, &taken);
        r.drain();
        assert_eq!(r.e.access(), None);
    }

    #[test]
    fn lost_notice_is_caught_by_the_next_in_use_reply() {
        let mut r = Rig::new();
        r.hold();
        r.submit(1, Submit::set(0x0521, 0, &[0; 4]));
        let s = r.last();
        r.reply_to(&s, access_status::IN_USE, &[]);
        assert_eq!(r.e.access().unwrap().kind, AccessKind::ControlTaken);
    }

    /// Windows bug 4: Take Control pressed while the plain HELLO was out was lost.
    #[test]
    fn regression_bug04_take_pressed_while_the_plain_hello_is_out_still_takes() {
        let mut r = Rig::new();
        r.submit(1, levels());
        let plain = r.last();
        assert_eq!(plain.payload[32], 0);
        r.e.take_control();
        r.reply_to(&plain, access_status::IN_USE, &name_payload("Ann"));
        assert_eq!(r.e.access(), None, "not terminal: the take is still to go");
        let t = r.last();
        assert_eq!(t.kind, PacketType::Hello);
        assert_eq!(t.payload[32], 1);
        r.reply_to(&t, 0, &[]);
        let g = r.last();
        assert_eq!(g.kind, PacketType::Get);
        r.reply_to(&g, 0, &[5]);
        assert!(r.outcome(1).unwrap().is_ok());
    }

    #[test]
    fn take_while_a_request_meets_in_use_resends_it_after_the_take() {
        let mut r = Rig::new();
        r.hold();
        r.submit(1, Submit::set(0x0521, 0, &[1; 4]));
        let s = r.last();
        r.e.take_control();
        r.reply_to(&s, access_status::IN_USE, &[]);
        let t = r.last();
        assert_eq!((t.kind, t.payload[32]), (PacketType::Hello, 1));
        r.reply_to(&t, 0, &[]);
        let again = r.last();
        assert_eq!(again.kind, PacketType::Set);
        assert_ne!(again.seq, s.seq, "a new seq: the refused one never ran");
        r.reply_to(&again, 0, &[]);
        assert!(r.outcome(1).unwrap().is_ok());
    }

    #[test]
    fn two_takeovers_in_quick_succession() {
        let mut r = Rig::new();
        r.e.take_control();
        r.submit(1, levels());
        let t = r.last();
        r.reply_to(&t, 0, &[]);
        let g = r.last();
        r.reply_to(&g, 0, &[1]);
        // Taken by someone else, then this person takes it back.
        let taken = [&[0xA5u8, 0x41, 0, 0, 24, 0][..], &name_payload("B")].concat();
        r.e.on_datagram(r.now, &taken);
        r.drain();
        assert_eq!(r.e.access().unwrap().kind, AccessKind::ControlTaken);
        r.e.take_control();
        r.submit(2, levels());
        let t2 = r.last();
        assert_eq!(t2.payload[32], 1);
        r.reply_to(&t2, 0, &[]);
        assert!(r.e.holding());
    }

    #[test]
    fn sleep_past_the_lapse_reclaims_when_free() {
        let mut r = Rig::new();
        r.hold();
        r.advance(8000);
        r.submit(1, levels());
        let h = r.last();
        assert_eq!(h.kind, PacketType::Hello);
        assert_eq!(h.payload[32], 0, "a plain HELLO: never a take");
        r.reply_to(&h, 0, &[]);
        assert!(r.events.iter().filter(|e| **e == LinkEvent::Claim).count() >= 2);
    }

    #[test]
    fn sleep_past_the_lapse_finds_it_held_and_stays_kicked() {
        let mut r = Rig::new();
        r.hold();
        r.advance(8000);
        r.submit(1, levels());
        let h = r.last();
        r.reply_to(&h, access_status::IN_USE, &name_payload("Ann"));
        assert_eq!(r.e.access(), Some(&AccessProblem::control_taken(Some("Ann".into()))));
        assert!(!r.e.take_pending());
    }

    #[test]
    fn stop_says_bye_when_holding_and_a_refused_client_says_nothing() {
        let mut r = Rig::new();
        r.hold();
        let n = r.sent.len();
        r.e.stop(r.now);
        r.drain();
        assert_eq!(r.sent.len(), n + 1);
        assert_eq!(r.last().kind, PacketType::Bye);
        assert_eq!(r.e.liveness(), Liveness::Idle);

        let mut q = Rig::new();
        q.submit(1, levels());
        let h = q.last();
        q.reply_to(&h, access_status::IN_USE, &[]);
        let n = q.sent.len();
        q.e.stop(q.now);
        q.drain();
        assert_eq!(q.sent.len(), n);
    }

    #[test]
    fn prepare_to_connect_allows_one_more_plain_hello() {
        let mut r = Rig::new();
        r.submit(1, levels());
        let h = r.last();
        r.reply_to(&h, access_status::IN_USE, &[]);
        r.e.prepare_to_connect();
        r.submit(2, levels());
        let h2 = r.last();
        assert_eq!((h2.kind, h2.payload[32]), (PacketType::Hello, 0));
    }

    #[test]
    fn firmware_without_the_rule_keeps_working_anonymous() {
        // No identity: no HELLO, requests go straight out.
        let mut r = Rig::with(&TOKEN, None);
        r.submit(1, levels());
        assert_eq!(r.last().kind, PacketType::Get);
    }

    #[test]
    fn notifications_arrive_only_as_v2_packets() {
        let mut r = Rig::new();
        r.hold();
        r.e.on_datagram(r.now, &[0xA5, 0x40, 0, 0, 2, 0, 1, 5]);
        r.e.on_datagram(r.now, &[0xA5, 0x40, 0, 0, 4, 0, 2, 3, 0, 1]);
        r.drain();
        let n: Vec<_> = r.events.iter().filter_map(|e| if let LinkEvent::Notification(p) = e { Some(p.clone()) } else { None }).collect();
        assert_eq!(n, vec![vec![2, 3, 0, 1]]);
    }

    #[test]
    fn telemetry_only_while_holding_and_counts_for_liveness() {
        let mut r = Rig::new();
        let t = TelemetryPacket { seq: 0, device_time_us: 0, part: 0, part_count: 1, epoch: 1, sections: vec![] }.encode();
        r.e.on_datagram(r.now, &t);
        r.drain();
        assert!(!r.events.iter().any(|e| matches!(e, LinkEvent::Telemetry(_))));
        r.hold();
        r.advance(3900);
        r.e.on_datagram(r.now, &t);
        r.drain();
        assert!(r.events.iter().any(|e| matches!(e, LinkEvent::Telemetry(_))));
        r.advance(3000);
        assert_eq!(r.e.liveness(), Liveness::Online, "pushes keep the link online");
    }

    /// The round trip that gave up is never sent late.
    #[test]
    fn a_round_trip_that_gave_up_is_never_sent_late() {
        let mut r = Rig::new();
        r.hold();
        r.submit(1, Submit::set(0x0521, 0, &[0; 4]));
        r.submit(2, Submit::set(0x0521, 9, &[0; 4]));
        r.e.abandon(r.now, 2);
        r.drain();
        assert_eq!(r.outcome(2), Some(&Err(VcStatus::Timeout)));
        r.advance(3000);
        assert!(!r.sent.iter().any(|q| q.w_value == 9));
    }

    #[test]
    fn only_take_control_sets_the_take_flag() {
        let mut r = Rig::new();
        r.hold();
        // Every automatic path: lapse, reclaim, disabled, offline, reset.
        r.advance(30_000);
        r.submit(1, levels());
        let h = r.last();
        r.reply_to(&h, access_status::DISABLED, &[]);
        r.advance(4000);
        r.e.prepare_to_connect();
        r.e.socket_replaced();
        r.e.reset(r.now, &TOKEN);
        r.drain();
        r.submit(2, levels());
        assert_eq!(r.e.counters().takes, 0);
        assert!(r.sent.iter().filter(|q| q.kind == PacketType::Hello).all(|q| q.payload[32] == 0));
    }
}
