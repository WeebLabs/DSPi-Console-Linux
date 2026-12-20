//! The command router for one device (spec 8.2, 8.3, 7.7, 7.15).
//!
//! Every request for the device goes through here, from every session (the
//! local UI, remote clients, the hub's own reads and the poll scheduler), in
//! arrival order, one at a time: the firmware ends a chunk session if any
//! other request lands between chunks, so nothing may bypass the queue. The
//! router checks the role and the lock, caps remote sessions' in-flight
//! work, times the device out, remembers who wrote what so the notification
//! that follows can be attributed, and keeps the analyser's STOP per session.
//!
//! Port of the macOS `CommandRouter`, with the Windows router's structure:
//! polls run through it as the internal session (exempt from the lock and
//! from analyser watching), rejections are answered in turn on the worker so
//! a session's answers keep the order it sent them, and SETs the firmware
//! documents as never notifying are not recorded as writers.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::clock::Clock;
use super::device::{cmd, HubDevice};
use super::SessionId;
use crate::link::frames::{CmdRequest, CmdResponse, Direction};
use crate::link::policy::{Policy, Role};
use crate::link::status::LinkStatus;

/// The hub's reserved session ids (spec 5).
pub mod session_ids {
    /// "Nobody" in a NOTIFY origin.
    pub const NONE: u16 = 0;
    /// The local UI.
    pub const LOCAL: u16 = 1;
    /// The hub's own reads (snapshot, polls, name adoption).
    pub const INTERNAL: u16 = 0xFFFF;
}

/// What the router needs to know about a session: the live role (it can
/// change mid-session) and the id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouterSession {
    pub id: SessionId,
    pub role: Role,
    /// The local UI and the hub's own work cannot retry a RATE_LIMITED.
    pub exempt_from_inflight_cap: bool,
}

impl RouterSession {
    pub fn internal() -> Self {
        RouterSession { id: session_ids::INTERNAL, role: Role::Admin, exempt_from_inflight_cap: true }
    }
}

/// A completed command and the session a successful SET is attributed to
/// (0 for a GET, a failure or a rejection).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutedResult {
    pub response: CmdResponse,
    pub attributed_to: SessionId,
}

pub type Completion = Box<dyn FnOnce(RoutedResult) + Send>;

/// Whether a session other than the given one polls one of the commands
/// (wired to the poll scheduler).
pub type OtherSessionPolls = Arc<dyn Fn(&HashSet<u16>, SessionId) -> bool + Send + Sync>;

#[derive(Clone, Debug)]
pub struct RouterConfig {
    pub command_timeout: Duration,
    pub bulk_timeout: Duration,
    pub max_inflight_per_session: usize,
}

impl Default for RouterConfig {
    fn default() -> Self {
        RouterConfig {
            command_timeout: Duration::from_secs(2),
            bulk_timeout: Duration::from_secs(5),
            max_inflight_per_session: 8,
        }
    }
}

/// `hub.stats` counters (spec 7.9): every answered command, those not OK,
/// and the device time of those that reached it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RouterStats {
    pub commands: u64,
    pub errors: u64,
    pub executed: u64,
    pub total_exec: Duration,
}

impl RouterStats {
    pub fn avg_rtt_ms(&self) -> f64 {
        if self.executed == 0 {
            0.0
        } else {
            self.total_exec.as_secs_f64() / self.executed as f64 * 1000.0
        }
    }
}

/// The firmware's analyser idle timeout: a swallowed STOP never keeps the
/// analyser running longer than an unread one would.
pub const RTA_WATCH_WINDOW: Duration = Duration::from_secs(5);

/// The analyser reads that count as watching (spec 7.15), by full id.
pub fn rta_watch_commands() -> HashSet<u16> {
    [cmd::MEAS_RTA_BANDS, cmd::MEAS_RTA_BINS, cmd::MEAS_RTA_BANDS_ALL].into_iter().collect()
}

/// The commands the registry flags BULK: they get the bulk timeout.
fn is_bulk(id: u16) -> bool {
    matches!(id, cmd::STORE_ALL_PARAMS | cmd::STORE_ALL_PARAMS_CHUNK | cmd::MEAS_RTA_BANDS_ALL)
}

/// SETs the firmware documents as never notifying, so not writers for
/// attribution: an entry would only sit in the queue and claim the next
/// session's notification (the Windows hub's `NonNotifyingSets`; C-link 6.2).
/// The analyser's start, stop and reset; OUTPUT.LATENCY; FX.SUBHARM_SOLO;
/// CS.BINDING and CS.SLOT_NAME.
pub fn is_non_notifying_set(id: u16) -> bool {
    matches!(
        id,
        cmd::MEAS_RTA_START
            | cmd::MEAS_RTA_STOP
            | cmd::MEAS_RTA_RESET
            | cmd::OUTPUT_LATENCY
            | cmd::FX_SUBHARM_SOLO
            | cmd::CS_BINDING
            | cmd::CS_SLOT_NAME
    )
}

/// The attribution queue holds at most this many writers.
const MAX_WRITERS: usize = 64;

#[derive(Clone, Copy, Debug)]
struct WriterEntry {
    token: u64,
    session: SessionId,
    command: u16,
    /// The parameter a write targets: a paged command addresses it in wValue.
    param: u32,
    at: Instant,
}

struct State {
    lock_holder: Option<SessionId>,
    lock_deadline: Option<Instant>,
    inflight: HashMap<SessionId, usize>,
    shut_down: bool,
    writers: Vec<WriterEntry>,
    /// The writer the last attribution went to: a merged repeat's extra
    /// notify (the firmware coalesced two writes into two notifies, or one
    /// write notified twice) still belongs to it within the window.
    last_consumed: Option<WriterEntry>,
    next_token: u64,
    rta_watchers: HashMap<SessionId, Instant>,
    stats: RouterStats,
}

type Job = Box<dyn FnOnce() + Send>;

struct Inner {
    handle: u8,
    device: Arc<dyn HubDevice>,
    policy: Arc<Policy>,
    clock: Arc<dyn Clock>,
    config: RouterConfig,
    state: Mutex<State>,
    other_session_polls: Mutex<Option<OtherSessionPolls>>,
    /// The exec thread's queue; taken when the worker ends.
    exec: Mutex<Option<Sender<ExecCall>>>,
}

/// Serialises one device's commands. Cheap to clone (a shared handle).
#[derive(Clone)]
pub struct CommandRouter {
    inner: Arc<Inner>,
    queue: Arc<Mutex<Option<Sender<Job>>>>,
}

/// One blocking device call handed to the exec thread, so the router can give
/// up on a call that wedges. A late answer is dropped.
struct CallSlot {
    state: Mutex<CallState>,
    cv: Condvar,
}

enum CallState {
    Pending,
    Done(CmdResponse),
    Abandoned,
}

struct ExecCall {
    request: CmdRequest,
    slot: Arc<CallSlot>,
}

impl CommandRouter {
    pub fn new(handle: u8, device: Arc<dyn HubDevice>, policy: Arc<Policy>, clock: Arc<dyn Clock>, config: RouterConfig) -> Self {
        let inner = Arc::new(Inner {
            handle,
            device,
            policy,
            clock,
            config,
            state: Mutex::new(State {
                lock_holder: None,
                lock_deadline: None,
                inflight: HashMap::new(),
                shut_down: false,
                writers: Vec::new(),
                last_consumed: None,
                next_token: 0,
                rta_watchers: HashMap::new(),
                stats: RouterStats::default(),
            }),
            other_session_polls: Mutex::new(None),
            exec: Mutex::new(None),
        });

        // The exec thread runs the blocking device calls; it ends when the
        // worker (its only sender) does.
        let (exec_tx, exec_rx) = channel::<ExecCall>();
        let exec_inner = Arc::clone(&inner);
        std::thread::Builder::new()
            .name(format!("DSPi Link device {handle}"))
            .spawn(move || {
                for call in exec_rx {
                    if matches!(*call.slot.state.lock().unwrap(), CallState::Abandoned) {
                        // Its caller was told TIMEOUT while a wedged call held
                        // this thread: running it now would surprise everyone.
                        continue;
                    }
                    let started = Instant::now();
                    let response = exec_inner.device.execute(&call.request);
                    let elapsed = started.elapsed();
                    {
                        let mut st = exec_inner.state.lock().unwrap();
                        st.stats.executed += 1;
                        st.stats.total_exec += elapsed;
                    }
                    let mut s = call.slot.state.lock().unwrap();
                    if matches!(*s, CallState::Pending) {
                        *s = CallState::Done(response);
                        call.slot.cv.notify_all();
                    }
                }
            })
            .expect("spawn exec thread");

        // The worker runs the queue in order. When it ends (the queue closed
        // and drained) it drops the exec sender, which ends the exec thread.
        *inner.exec.lock().unwrap() = Some(exec_tx);
        let (tx, rx) = channel::<Job>();
        let worker_inner = Arc::clone(&inner);
        std::thread::Builder::new()
            .name(format!("DSPi Link router {handle}"))
            .spawn(move || {
                for job in rx {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                        log::error!("link hub: router {handle} job panicked");
                    }
                }
                worker_inner.exec.lock().unwrap().take();
            })
            .expect("spawn router thread");

        CommandRouter { inner, queue: Arc::new(Mutex::new(Some(tx))) }
    }

    pub fn handle(&self) -> u8 {
        self.inner.handle
    }

    /// Whether two handles are the same router (one attachment).
    pub fn same(&self, other: &CommandRouter) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    pub fn set_other_session_polls(&self, f: Option<OtherSessionPolls>) {
        *self.inner.other_session_polls.lock().unwrap() = f;
    }

    /// Submits one command. Rejections (role, lock, rate) are decided now,
    /// before the device is touched, but answered in turn like every other
    /// command, so a session's answers come in the order it sent them (spec
    /// 8.2). Every command completes exactly once.
    pub fn submit(&self, request: CmdRequest, session: RouterSession, done: Completion) {
        let inner = Arc::clone(&self.inner);
        let completion: Completion = Box::new(move |result: RoutedResult| {
            {
                let mut st = inner.state.lock().unwrap();
                st.stats.commands += 1;
                if result.response.status != LinkStatus::OK {
                    st.stats.errors += 1;
                }
            }
            done(result);
        });

        // 1. Role, by command id and direction (spec 6.3). Fails safe.
        if !self.inner.policy.is_allowed(session.role, request.command_id(), request.direction) {
            return self.answer_in_turn(reject(&request, LinkStatus::DENIED), completion);
        }
        let rejected = {
            let mut st = self.inner.state.lock().unwrap();
            if st.shut_down {
                Some(reject(&request, LinkStatus::NO_DEVICE))
            } else {
                self.admit_locked(&mut st, &request, session)
            }
        };
        if let Some(r) = rejected {
            return self.answer_in_turn(r, completion);
        }
        self.enqueue(request, session, completion);
    }

    /// Submits and waits (for the hub's own reads and the poll scheduler,
    /// which run off the UI thread). TIMEOUT if no answer within `wait`.
    pub fn run(&self, request: CmdRequest, session: RouterSession, wait: Duration) -> CmdResponse {
        let tag = request.tag;
        let (tx, rx) = channel();
        self.submit(request, session, Box::new(move |r| {
            let _ = tx.send(r.response);
        }));
        rx.recv_timeout(wait).unwrap_or(CmdResponse { tag, status: LinkStatus::TIMEOUT, payload: vec![] })
    }

    fn answer_in_turn(&self, result: RoutedResult, completion: Completion) {
        let job: Job = Box::new(move || completion(result));
        let sender = self.queue.lock().unwrap().clone();
        match sender {
            Some(tx) => {
                if let Err(e) = tx.send(job) {
                    (e.0)();
                }
            }
            None => job(),
        }
    }

    /// Lock and in-flight checks; `None` admits (and counts it in flight).
    fn admit_locked(&self, st: &mut State, request: &CmdRequest, session: RouterSession) -> Option<RoutedResult> {
        // 2. Lock: while another session holds it only its commands run. An
        // expired lock counts as released. The hub's own reads (polls, the
        // snapshot) carry on through one, as the Mac's polls never met it.
        if let Some(holder) = st.lock_holder {
            if holder != session.id && session.id != session_ids::INTERNAL {
                if st.lock_deadline.is_some_and(|d| d < self.inner.clock.now()) {
                    st.lock_holder = None;
                    st.lock_deadline = None;
                } else {
                    return Some(reject(request, LinkStatus::LOCKED));
                }
            }
        }
        // 3. In-flight cap, remote sessions only.
        let count = st.inflight.get(&session.id).copied().unwrap_or(0);
        if !session.exempt_from_inflight_cap && count >= self.inner.config.max_inflight_per_session {
            return Some(reject(request, LinkStatus::RATE_LIMITED));
        }
        st.inflight.insert(session.id, count + 1);
        None
    }

    fn enqueue(&self, request: CmdRequest, session: RouterSession, completion: Completion) {
        // Bound to the attachment current now: a switch landing before the
        // queue reaches this command fails it rather than sending it to the
        // board that replaced the one it was meant for.
        let generation = self.inner.device.generation();
        let timeout =
            if is_bulk(request.command_id()) { self.inner.config.bulk_timeout } else { self.inner.config.command_timeout };
        let inner = Arc::clone(&self.inner);
        let job: Job = Box::new(move || {
            let result = execute(&inner, &request, session, generation, timeout);
            {
                let mut st = inner.state.lock().unwrap();
                if let Some(n) = st.inflight.get_mut(&session.id) {
                    if *n <= 1 {
                        st.inflight.remove(&session.id);
                    } else {
                        *n -= 1;
                    }
                }
            }
            completion(result);
        });
        let sender = self.queue.lock().unwrap().clone();
        let failed = match sender {
            Some(tx) => tx.send(job).err().map(|e| e.0),
            None => Some(job),
        };
        if failed.is_some() {
            // Shut down between the check and the send: still answer.
            // (The job would answer NO_DEVICE itself; run it here.)
            self.inner.state.lock().unwrap().shut_down = true;
            if let Some(job) = failed {
                job();
            }
        }
    }

    /// The device is gone: queued commands answer NO_DEVICE without touching
    /// it, and so does anything submitted later. A command already inside the
    /// device finishes and reports as usual. The threads end once the queue
    /// is drained.
    pub fn shutdown(&self) {
        self.inner.state.lock().unwrap().shut_down = true;
        self.queue.lock().unwrap().take();
    }

    pub fn is_shut_down(&self) -> bool {
        self.inner.state.lock().unwrap().shut_down
    }

    // ── Locks (spec 7.7) ──

    /// Takes the device lock; fails while another session holds a live one.
    /// Taking it again extends the holder's own.
    pub fn acquire_lock(&self, session: SessionId, timeout: Duration) -> bool {
        let mut st = self.inner.state.lock().unwrap();
        if st.shut_down {
            return false;
        }
        let now = self.inner.clock.now();
        if let Some(holder) = st.lock_holder {
            if holder != session && st.lock_deadline.is_none_or(|d| d >= now) {
                return false;
            }
        }
        st.lock_holder = Some(session);
        st.lock_deadline = Some(now + timeout);
        true
    }

    pub fn release_lock(&self, session: SessionId) {
        let mut st = self.inner.state.lock().unwrap();
        if st.lock_holder == Some(session) {
            st.lock_holder = None;
            st.lock_deadline = None;
        }
    }

    /// The holder of a live lock; `None` once it expired.
    pub fn current_lock_holder(&self) -> Option<SessionId> {
        let st = self.inner.state.lock().unwrap();
        if st.lock_deadline.is_some_and(|d| d < self.inner.clock.now()) {
            return None;
        }
        st.lock_holder
    }

    /// When the current lock runs out.
    pub fn lock_deadline(&self) -> Option<Instant> {
        self.inner.state.lock().unwrap().lock_deadline
    }

    /// A session went away: its lock, in-flight count and analyser watching
    /// go with it. Nothing is sent; the firmware idles itself.
    pub fn session_did_close(&self, session: SessionId) {
        let mut st = self.inner.state.lock().unwrap();
        if st.lock_holder == Some(session) {
            st.lock_holder = None;
            st.lock_deadline = None;
        }
        st.inflight.remove(&session);
        st.rta_watchers.remove(&session);
    }

    // ── Attribution (spec 8.3) ──

    /// The oldest writer within `window`, consumed, for one host-sourced
    /// notification. With none left, the writer the previous notification
    /// went to while its write is still within the window (the Windows
    /// Console's `_lastConsumed`: a merged repeat can notify once more than
    /// it was recorded); else 0.
    pub fn consume_attribution(&self, window: Duration) -> SessionId {
        let mut st = self.inner.state.lock().unwrap();
        let now = self.inner.clock.now();
        st.writers.retain(|w| now.saturating_duration_since(w.at) <= window);
        if st.writers.is_empty() {
            return match st.last_consumed {
                Some(last) if now.saturating_duration_since(last.at) <= window => last.session,
                _ => 0,
            };
        }
        let first = st.writers.remove(0);
        st.last_consumed = Some(first);
        first.session
    }

    /// Writers waiting to be consumed (diagnostics and tests).
    pub fn pending_writers(&self) -> Vec<(SessionId, u16, u32)> {
        self.inner.state.lock().unwrap().writers.iter().map(|w| (w.session, w.command, w.param)).collect()
    }

    pub fn stats(&self) -> RouterStats {
        self.inner.state.lock().unwrap().stats
    }

    pub fn inflight(&self, session: SessionId) -> usize {
        self.inner.state.lock().unwrap().inflight.get(&session).copied().unwrap_or(0)
    }
}

fn reject(request: &CmdRequest, status: LinkStatus) -> RoutedResult {
    RoutedResult { response: CmdResponse { tag: request.tag, status, payload: vec![] }, attributed_to: 0 }
}

/// Runs one admitted command on the worker.
fn execute(inner: &Inner, request: &CmdRequest, session: RouterSession, generation: u64, timeout: Duration) -> RoutedResult {
    let shut_down = inner.state.lock().unwrap().shut_down;
    if shut_down || !inner.device.is_connected() || inner.device.generation() != generation {
        return reject(request, LinkStatus::NO_DEVICE);
    }

    // Decided here, in queue order, so a band read queued ahead of a STOP
    // counts as watching. Answered as the board would: a SET, no data.
    if rta_stop_is_swallowed(inner, request, session.id) {
        return RoutedResult { response: CmdResponse { tag: request.tag, status: LinkStatus::OK, payload: vec![] }, attributed_to: 0 };
    }

    // Every SET that notifies is a write for attribution (a GET changes
    // nothing in 1.1.7).
    let id = request.command_id();
    let mut token = None;
    let mut previous = None;
    if request.direction == Direction::Set && !is_non_notifying_set(id) {
        let param = request.w_value as u32;
        let mut st = inner.state.lock().unwrap();
        let now = inner.clock.now();
        // A repeat of one parameter by one session is one entry, merged where
        // it sits, as the firmware coalesces into an unsent slot.
        if let Some(i) = st.writers.iter().rposition(|w| w.session == session.id && w.command == id && w.param == param) {
            previous = Some(st.writers[i]);
            st.writers[i].at = now;
            token = Some(st.writers[i].token);
        } else {
            let t = st.next_token;
            st.next_token = st.next_token.wrapping_add(1);
            st.writers.push(WriterEntry { token: t, session: session.id, command: id, param, at: now });
            if st.writers.len() > MAX_WRITERS {
                st.writers.remove(0);
            }
            token = Some(t);
        }
    }

    let mut response = call_with_timeout(inner, request, timeout);
    response.tag = request.tag;

    // A failed write gives back only its own attribution: a failed repeat
    // restores the earlier entry and its expiry. One already consumed by its
    // notification stays consumed.
    if let Some(t) = token {
        if response.status != LinkStatus::OK {
            let mut st = inner.state.lock().unwrap();
            if let Some(i) = st.writers.iter().position(|w| w.token == t) {
                match previous {
                    Some(p) => st.writers[i] = p,
                    None => {
                        st.writers.remove(i);
                    }
                }
            }
        }
    }

    // Replaced while the command ran: not this session's result.
    if inner.device.generation() != generation {
        return reject(request, LinkStatus::NO_DEVICE);
    }
    let attributed_to = if request.direction == Direction::Set && response.status == LinkStatus::OK { session.id } else { 0 };
    RoutedResult { response, attributed_to }
}

fn call_with_timeout(inner: &Inner, request: &CmdRequest, timeout: Duration) -> CmdResponse {
    let slot = Arc::new(CallSlot { state: Mutex::new(CallState::Pending), cv: Condvar::new() });
    let sent = inner
        .exec
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|tx| tx.send(ExecCall { request: request.clone(), slot: Arc::clone(&slot) }).is_ok());
    let fail = |status| CmdResponse { tag: request.tag, status, payload: vec![] };
    if !sent {
        return fail(LinkStatus::NO_DEVICE);
    }
    let guard = slot.state.lock().unwrap();
    let (mut guard, _) = slot.cv.wait_timeout_while(guard, timeout, |s| matches!(s, CallState::Pending)).unwrap();
    match std::mem::replace(&mut *guard, CallState::Abandoned) {
        CallState::Done(r) => r,
        // Answered TIMEOUT now, so the exec thread skips it or drops a late
        // reply; one already on its way would have won above.
        _ => fail(LinkStatus::TIMEOUT),
    }
}

/// Records analyser watching, and answers whether this is a STOP that must
/// not reach the device because another session watches (spec 7.15).
fn rta_stop_is_swallowed(inner: &Inner, request: &CmdRequest, session: SessionId) -> bool {
    // The scheduler's reads run as the hub; who they are for is asked of the
    // scheduler itself.
    if session == session_ids::INTERNAL {
        return false;
    }
    let id = request.command_id();
    let start = id == cmd::MEAS_RTA_START;
    let stop = id == cmd::MEAS_RTA_STOP;
    let watch = rta_watch_commands();
    if !start && !stop && !watch.contains(&id) {
        return false;
    }
    let now = inner.clock.now();
    if !stop {
        inner.state.lock().unwrap().rta_watchers.insert(session, now);
        return false;
    }
    let others = {
        let mut st = inner.state.lock().unwrap();
        st.rta_watchers.remove(&session);
        st.rta_watchers.retain(|_, &mut t| now.saturating_duration_since(t) <= RTA_WATCH_WINDOW);
        !st.rta_watchers.is_empty()
    };
    // Asked outside the lock: the scheduler has its own.
    let polls = inner.other_session_polls.lock().unwrap().clone();
    others || polls.is_some_and(|f| f(&watch, session))
}

#[cfg(test)]
mod tests {
    //! Port of the Windows `CommandRouterTests` (which carry the macOS
    //! router and RTA arbitration tests forward).

    use super::*;
    use crate::link::hub::clock::ManualClock;
    use crate::link::hub::device::fake::FakeHubDevice;
    use std::sync::mpsc;

    const LOCAL: RouterSession = RouterSession { id: 1, role: Role::Admin, exempt_from_inflight_cap: true };
    const REMOTE: RouterSession = RouterSession { id: 2, role: Role::Control, exempt_from_inflight_cap: false };
    const OTHER: RouterSession = RouterSession { id: 3, role: Role::Control, exempt_from_inflight_cap: false };
    const VIEWER: RouterSession = RouterSession { id: 4, role: Role::Viewer, exempt_from_inflight_cap: false };

    const USER_VOLUME: u16 = 0x0560; // ROUTE.USER_VOLUME: control
    const PLATFORM: u16 = 0x0120; // SYS.PLATFORM: read
    const ENTER_BOOTLOADER: u16 = 0x0130; // config
    const WINDOW: Duration = Duration::from_millis(500);

    fn set(id: u16, value: u16, tag: u16) -> CmdRequest {
        CmdRequest::for_command(tag, 0, id, Direction::Set, value, 4, vec![1, 2, 3, 4])
    }
    fn get(id: u16, tag: u16) -> CmdRequest {
        CmdRequest::for_command(tag, 0, id, Direction::Get, 0, 7, vec![])
    }
    fn vol() -> CmdRequest {
        set(USER_VOLUME, 0, 1)
    }

    struct Rig {
        clock: Arc<ManualClock>,
        device: Arc<FakeHubDevice>,
        router: CommandRouter,
    }

    fn rig_with(config: RouterConfig) -> Rig {
        let clock = Arc::new(ManualClock::new());
        let device = FakeHubDevice::new("E46058388B1A2E2C");
        let router = CommandRouter::new(0, device.clone(), Policy::shared(), clock.clone(), config);
        Rig { clock, device, router }
    }

    fn rig() -> Rig {
        rig_with(RouterConfig::default())
    }

    fn run(router: &CommandRouter, request: CmdRequest, session: RouterSession) -> RoutedResult {
        let (tx, rx) = mpsc::channel();
        router.submit(request, session, Box::new(move |r| tx.send(r).unwrap()));
        rx.recv_timeout(Duration::from_secs(5)).expect("the router never answered")
    }

    fn submit(router: &CommandRouter, request: CmdRequest, session: RouterSession) -> mpsc::Receiver<RoutedResult> {
        let (tx, rx) = mpsc::channel();
        router.submit(request, session, Box::new(move |r| {
            let _ = tx.send(r);
        }));
        rx
    }

    fn wait(rx: &mpsc::Receiver<RoutedResult>) -> RoutedResult {
        rx.recv_timeout(Duration::from_secs(5)).expect("no answer")
    }

    #[test]
    fn a_set_is_run_and_attributed_to_its_session() {
        let r = rig();
        let res = run(&r.router, set(USER_VOLUME, 0, 77), REMOTE);
        assert_eq!(res.response.status, LinkStatus::OK);
        assert_eq!(res.response.tag, 77);
        assert_eq!(res.attributed_to, REMOTE.id);
        assert_eq!(r.device.requests().len(), 1);
    }

    #[test]
    fn a_get_is_not_attributed() {
        let r = rig();
        assert_eq!(run(&r.router, get(PLATFORM, 1), REMOTE).attributed_to, 0);
    }

    #[test]
    fn a_viewer_cant_write_and_control_cant_configure() {
        let r = rig();
        assert_eq!(run(&r.router, vol(), VIEWER).response.status, LinkStatus::DENIED);
        assert_eq!(run(&r.router, set(ENTER_BOOTLOADER, 0, 1), REMOTE).response.status, LinkStatus::DENIED);
        assert_eq!(run(&r.router, get(PLATFORM, 1), VIEWER).response.status, LinkStatus::OK);
        assert_eq!(r.device.requests().len(), 1);
    }

    #[test]
    fn a_lock_keeps_other_sessions_out_until_released() {
        let r = rig();
        assert!(r.router.acquire_lock(REMOTE.id, Duration::from_secs(10)));
        assert!(!r.router.acquire_lock(OTHER.id, Duration::from_secs(10)));
        assert_eq!(run(&r.router, vol(), OTHER).response.status, LinkStatus::LOCKED);
        // The local UI is not exempt from locks (spec 7.7).
        assert_eq!(run(&r.router, vol(), LOCAL).response.status, LinkStatus::LOCKED);
        // The hub's own reads (polls, the snapshot) carry on.
        assert_eq!(run(&r.router, get(PLATFORM, 1), RouterSession::internal()).response.status, LinkStatus::OK);
        assert_eq!(run(&r.router, vol(), REMOTE).response.status, LinkStatus::OK);
        assert_eq!(r.router.current_lock_holder(), Some(REMOTE.id));
        r.router.release_lock(REMOTE.id);
        assert_eq!(run(&r.router, vol(), OTHER).response.status, LinkStatus::OK);
    }

    #[test]
    fn an_expired_lock_counts_as_released() {
        let r = rig();
        assert!(r.router.acquire_lock(REMOTE.id, Duration::from_secs(5)));
        r.clock.advance(Duration::from_secs(6));
        assert_eq!(r.router.current_lock_holder(), None);
        assert_eq!(run(&r.router, vol(), OTHER).response.status, LinkStatus::OK);
        assert!(r.router.acquire_lock(OTHER.id, Duration::from_secs(5)));
    }

    #[test]
    fn a_closed_sessions_lock_goes_with_it() {
        let r = rig();
        r.router.acquire_lock(REMOTE.id, Duration::from_secs(30));
        r.router.session_did_close(REMOTE.id);
        assert_eq!(r.router.current_lock_holder(), None);
    }

    #[test]
    fn a_remote_session_is_capped_in_flight_but_the_local_ui_isnt() {
        let r = rig_with(RouterConfig { max_inflight_per_session: 2, ..RouterConfig::default() });
        r.device.close_gate();
        let pending: Vec<_> = (0..2).map(|i| submit(&r.router, set(USER_VOLUME, 0, i), REMOTE)).collect();
        // Refused at once, answered in turn after the session's earlier two.
        let third = submit(&r.router, set(USER_VOLUME, 0, 9), REMOTE);
        let local: Vec<_> = (0..5).map(|_| submit(&r.router, vol(), LOCAL)).collect();
        assert!(third.recv_timeout(Duration::from_millis(100)).is_err(), "answered in turn, not at once");
        r.device.open_gate();
        for p in pending.iter().chain(local.iter()) {
            assert_eq!(wait(p).response.status, LinkStatus::OK);
        }
        assert_eq!(wait(&third).response.status, LinkStatus::RATE_LIMITED);
        // The cap counts in flight, not ever.
        assert_eq!(run(&r.router, vol(), REMOTE).response.status, LinkStatus::OK);
        assert_eq!(r.router.inflight(REMOTE.id), 0);
    }

    #[test]
    fn commands_run_in_submission_order_across_sessions() {
        let r = rig_with(RouterConfig { max_inflight_per_session: 100, ..RouterConfig::default() });
        let all: Vec<_> =
            (0..20).map(|i| submit(&r.router, set(USER_VOLUME, i, 1), if i % 2 == 0 { REMOTE } else { OTHER })).collect();
        for rx in &all {
            wait(rx);
        }
        let values: Vec<u16> = r.device.requests().iter().map(|r| r.w_value).collect();
        assert_eq!(values, (0..20).collect::<Vec<_>>());
    }

    /// Answers for one session come in the order it sent them, rejections
    /// included (spec 8.2).
    #[test]
    fn a_rejection_is_answered_in_turn() {
        let r = rig();
        r.device.close_gate();
        let (tx, rx) = mpsc::channel();
        for (tag, req) in [(1u16, vol()), (2, set(ENTER_BOOTLOADER, 0, 2)), (3, get(PLATFORM, 3))] {
            let tx = tx.clone();
            let mut req = req;
            req.tag = tag;
            r.router.submit(req, REMOTE, Box::new(move |res| tx.send(res.response.tag).unwrap()));
        }
        r.device.open_gate();
        let order: Vec<u16> = (0..3).map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        assert_eq!(order, vec![1, 2, 3]);
    }

    #[test]
    fn attribution_goes_to_the_oldest_writer_in_the_window() {
        let r = rig();
        run(&r.router, set(USER_VOLUME, 1, 1), REMOTE);
        run(&r.router, set(USER_VOLUME, 2, 1), OTHER);
        assert_eq!(r.router.consume_attribution(WINDOW), REMOTE.id);
        assert_eq!(r.router.consume_attribution(WINDOW), OTHER.id);
        // An extra notify goes to the last writer while its write is within
        // the window (Windows' `_lastConsumed`; macOS answers 0).
        assert_eq!(r.router.consume_attribution(WINDOW), OTHER.id);
    }

    #[test]
    fn an_extra_notify_after_the_window_is_nobodys() {
        let r = rig();
        run(&r.router, set(USER_VOLUME, 1, 1), REMOTE);
        assert_eq!(r.router.consume_attribution(WINDOW), REMOTE.id);
        r.clock.advance(WINDOW + Duration::from_millis(1));
        assert_eq!(r.router.consume_attribution(WINDOW), 0);
    }

    #[test]
    fn a_new_writer_takes_over_from_the_last_consumed() {
        let r = rig();
        run(&r.router, set(USER_VOLUME, 1, 1), REMOTE);
        assert_eq!(r.router.consume_attribution(WINDOW), REMOTE.id);
        run(&r.router, set(USER_VOLUME, 2, 1), OTHER);
        assert_eq!(r.router.consume_attribution(WINDOW), OTHER.id);
        assert_eq!(r.router.consume_attribution(WINDOW), OTHER.id);
    }

    #[test]
    fn repeated_writes_to_one_parameter_merge_as_the_firmware_coalesces() {
        let r = rig();
        for _ in 0..5 {
            run(&r.router, set(USER_VOLUME, 7, 1), REMOTE);
        }
        run(&r.router, set(USER_VOLUME, 8, 1), OTHER);
        assert_eq!(r.router.pending_writers().len(), 2);
        assert_eq!(r.router.consume_attribution(WINDOW), REMOTE.id);
        assert_eq!(r.router.consume_attribution(WINDOW), OTHER.id);
    }

    #[test]
    fn repeated_paged_writes_merge_per_command_and_address() {
        let r = rig();
        let w = |id| CmdRequest::for_command(1, 0, id, Direction::Set, 1, 4, vec![0; 4]);
        run(&r.router, w(0x0521), LOCAL);
        run(&r.router, w(0x0621), LOCAL); // same number, another page
        run(&r.router, w(0x0521), LOCAL); // a repeat: merges
        run(&r.router, w(0x0521), REMOTE);
        let w1 = Duration::from_secs(1);
        let got: Vec<_> = (0..3).map(|_| r.router.consume_attribution(w1)).collect();
        assert_eq!(got, vec![LOCAL.id, LOCAL.id, REMOTE.id]);
    }

    #[test]
    fn the_parameter_key_is_the_address() {
        let r = rig();
        let w = |v| CmdRequest::for_command(1, 0, 0x0610, Direction::Set, v, 16, vec![0; 16]);
        run(&r.router, w(0x0305), LOCAL);
        run(&r.router, w(0x0306), LOCAL);
        assert_eq!(r.router.pending_writers().len(), 2);
    }

    #[test]
    fn an_old_writer_expires() {
        let r = rig();
        run(&r.router, vol(), REMOTE);
        r.clock.advance(Duration::from_secs(1));
        assert_eq!(r.router.consume_attribution(WINDOW), 0);
    }

    #[test]
    fn a_failed_write_gives_back_its_attribution() {
        let r = rig();
        r.device.refuse(USER_VOLUME, Direction::Set, LinkStatus::ERROR);
        let res = run(&r.router, vol(), REMOTE);
        assert_eq!(res.response.status, LinkStatus::ERROR);
        assert_eq!(res.attributed_to, 0);
        assert_eq!(r.router.consume_attribution(WINDOW), 0);
    }

    /// A failed repeat restores the earlier entry rather than dropping it.
    #[test]
    fn a_failed_repeat_restores_the_earlier_entry() {
        let r = rig();
        run(&r.router, vol(), REMOTE);
        r.device.refuse(USER_VOLUME, Direction::Set, LinkStatus::VC_BUSY);
        run(&r.router, vol(), REMOTE);
        assert_eq!(r.router.consume_attribution(WINDOW), REMOTE.id);
    }

    #[test]
    fn a_notify_arriving_during_the_write_is_attributed() {
        let r = rig();
        let seen = Arc::new(Mutex::new(None));
        let (s2, router2) = (Arc::clone(&seen), r.router.clone());
        r.device.set_handler(move |req| {
            if req.direction == Direction::Set {
                *s2.lock().unwrap() = Some(router2.consume_attribution(WINDOW));
            }
            None
        });
        run(&r.router, vol(), REMOTE);
        assert_eq!(*seen.lock().unwrap(), Some(REMOTE.id));
    }

    #[test]
    fn a_command_for_a_replaced_board_answers_no_device() {
        let r = rig();
        r.device.close_gate();
        let first = submit(&r.router, get(PLATFORM, 1), REMOTE);
        let queued = submit(&r.router, vol(), REMOTE);
        std::thread::sleep(Duration::from_millis(50));
        r.device.bump_generation(); // a switch while the first runs
        r.device.open_gate();
        assert_eq!(wait(&first).response.status, LinkStatus::NO_DEVICE);
        assert_eq!(wait(&queued).response.status, LinkStatus::NO_DEVICE);
        assert_eq!(r.device.requests().len(), 1);
    }

    #[test]
    fn shutdown_answers_every_queued_command() {
        let r = rig();
        r.device.close_gate();
        let results: Vec<_> = (0..4).map(|_| submit(&r.router, vol(), LOCAL)).collect();
        std::thread::sleep(Duration::from_millis(50));
        r.router.shutdown();
        r.device.open_gate();
        let statuses: Vec<_> = results.iter().map(|rx| wait(rx).response.status).collect();
        assert_eq!(&statuses[1..], &[LinkStatus::NO_DEVICE; 3]);
        assert_eq!(run(&r.router, vol(), LOCAL).response.status, LinkStatus::NO_DEVICE);
        assert!(!r.router.acquire_lock(LOCAL.id, Duration::from_secs(1)));
    }

    #[test]
    fn a_wedged_device_times_out_and_a_call_queued_behind_it_isnt_run_late() {
        let r = rig_with(RouterConfig { command_timeout: Duration::from_millis(100), ..RouterConfig::default() });
        r.device.close_gate();
        assert_eq!(run(&r.router, get(PLATFORM, 1), REMOTE).response.status, LinkStatus::TIMEOUT);
        // The next call also times out while the first still holds the
        // device; once the device frees up, it must not run late.
        assert_eq!(run(&r.router, vol(), REMOTE).response.status, LinkStatus::TIMEOUT);
        r.device.open_gate();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(r.device.command_ids(), vec![PLATFORM]);
        assert_eq!(run(&r.router, get(PLATFORM, 1), REMOTE).response.status, LinkStatus::OK);
    }

    #[test]
    fn a_whole_blob_read_gets_the_bulk_timeout() {
        let r = rig_with(RouterConfig {
            command_timeout: Duration::from_millis(50),
            bulk_timeout: Duration::from_secs(5),
            ..RouterConfig::default()
        });
        r.device.set_delay(Duration::from_millis(30));
        let req = CmdRequest::for_command(1, 0, cmd::STORE_ALL_PARAMS, Direction::Get, 0, u16::MAX, vec![]);
        let res = run(&r.router, req, RouterSession::internal());
        assert_eq!(res.response.status, LinkStatus::OK);
        assert_eq!(res.response.payload.len(), 6136);
    }

    #[test]
    fn stats_count_commands_and_errors() {
        let r = rig();
        run(&r.router, get(PLATFORM, 1), REMOTE);
        run(&r.router, vol(), VIEWER); // denied
        let s = r.router.stats();
        assert_eq!((s.commands, s.errors, s.executed), (2, 1, 1));
        assert!(s.avg_rtt_ms() >= 0.0);
    }

    // ── Analyser sharing (spec 7.15) ──

    fn rta_bands() -> CmdRequest {
        CmdRequest::for_command(1, 0, cmd::MEAS_RTA_BANDS, Direction::Get, 0, 82, vec![])
    }
    fn rta(id: u16) -> CmdRequest {
        CmdRequest::for_command(1, 0, id, Direction::Set, 0, 0, vec![])
    }
    fn stops(d: &FakeHubDevice) -> usize {
        d.command_ids().iter().filter(|&&id| id == cmd::MEAS_RTA_STOP).count()
    }
    fn is_rta_control(id: u16) -> bool {
        matches!(id, cmd::MEAS_RTA_START | cmd::MEAS_RTA_STOP | cmd::MEAS_RTA_RESET)
    }

    #[test]
    fn a_stop_is_swallowed_while_another_session_watches() {
        let r = rig();
        run(&r.router, rta_bands(), REMOTE);
        let mut stop_req = rta(cmd::MEAS_RTA_STOP);
        stop_req.tag = 2;
        let stop = run(&r.router, stop_req, OTHER);
        assert_eq!(stop.response.status, LinkStatus::OK);
        assert_eq!(stop.response.tag, 2);
        assert!(stop.response.payload.is_empty());
        assert_eq!(stop.attributed_to, 0);
        assert!(!r.device.command_ids().iter().any(|&id| is_rta_control(id)));
    }

    #[test]
    fn a_stop_reaches_the_device_once_nobody_else_watches() {
        let r = rig();
        run(&r.router, rta_bands(), REMOTE);
        r.clock.advance(Duration::from_secs(6));
        run(&r.router, rta(cmd::MEAS_RTA_STOP), OTHER);
        assert_eq!(stops(&r.device), 1);
    }

    #[test]
    fn a_stop_is_swallowed_just_inside_the_watch_window() {
        let r = rig();
        run(&r.router, rta_bands(), REMOTE);
        r.clock.advance(Duration::from_millis(4900));
        run(&r.router, rta(cmd::MEAS_RTA_STOP), OTHER);
        assert_eq!(stops(&r.device), 0);
    }

    #[test]
    fn a_sessions_own_watching_doesnt_swallow_its_stop() {
        let r = rig();
        run(&r.router, rta_bands(), REMOTE);
        run(&r.router, rta(cmd::MEAS_RTA_STOP), REMOTE);
        assert_eq!(stops(&r.device), 1);
    }

    #[test]
    fn another_sessions_poll_counts_as_watching() {
        let r = rig();
        r.router.set_other_session_polls(Some(Arc::new(|codes: &HashSet<u16>, excluding| {
            excluding != REMOTE.id && codes.contains(&cmd::MEAS_RTA_BANDS)
        })));
        run(&r.router, rta(cmd::MEAS_RTA_STOP), OTHER);
        assert_eq!(stops(&r.device), 0);
        run(&r.router, rta(cmd::MEAS_RTA_STOP), REMOTE);
        assert_eq!(stops(&r.device), 1);
    }

    #[test]
    fn a_band_read_queued_ahead_of_a_stop_counts() {
        let r = rig();
        r.device.close_gate();
        let first = submit(&r.router, get(PLATFORM, 1), LOCAL); // holds the queue
        let _bands = submit(&r.router, rta_bands(), REMOTE);
        let stop = submit(&r.router, rta(cmd::MEAS_RTA_STOP), OTHER);
        r.device.open_gate();
        wait(&first);
        assert!(wait(&stop).response.payload.is_empty());
        assert_eq!(stops(&r.device), 0);
    }

    #[test]
    fn start_bins_and_all_bands_count_as_watching() {
        let r = rig();
        let third = RouterSession { id: 5, ..REMOTE };
        let fourth = RouterSession { id: 6, ..REMOTE };
        run(&r.router, rta(cmd::MEAS_RTA_START), REMOTE);
        run(&r.router, rta(cmd::MEAS_RTA_STOP), OTHER);
        run(&r.router, CmdRequest::for_command(1, 0, cmd::MEAS_RTA_BINS, Direction::Get, 0, 64, vec![]), third);
        r.clock.advance(Duration::from_secs(6));
        run(&r.router, CmdRequest::for_command(1, 0, cmd::MEAS_RTA_BANDS_ALL, Direction::Get, 0, 64, vec![]), fourth);
        run(&r.router, rta(cmd::MEAS_RTA_STOP), OTHER);
        assert_eq!(stops(&r.device), 0);
    }

    #[test]
    fn a_closed_session_stops_watching_and_nothing_is_sent() {
        let r = rig();
        run(&r.router, rta_bands(), REMOTE);
        r.router.session_did_close(REMOTE.id);
        assert!(!r.device.command_ids().iter().any(|&id| is_rta_control(id)));
        run(&r.router, rta(cmd::MEAS_RTA_STOP), OTHER);
        assert_eq!(stops(&r.device), 1);
    }

    #[test]
    fn start_and_reset_are_always_forwarded() {
        let r = rig();
        run(&r.router, rta_bands(), REMOTE);
        run(&r.router, rta(cmd::MEAS_RTA_START), OTHER);
        run(&r.router, rta(cmd::MEAS_RTA_RESET), OTHER);
        let ctl: Vec<u16> = r.device.command_ids().into_iter().filter(|&id| is_rta_control(id)).collect();
        assert_eq!(ctl, vec![cmd::MEAS_RTA_START, cmd::MEAS_RTA_RESET]);
    }

    /// The hub's own reads (polls) never count as watching on their own.
    #[test]
    fn the_internal_session_does_not_watch() {
        let r = rig();
        run(&r.router, rta_bands(), RouterSession::internal());
        run(&r.router, rta(cmd::MEAS_RTA_STOP), OTHER);
        assert_eq!(stops(&r.device), 1);
    }

    // ── The paged protocol ──

    #[test]
    fn a_paged_request_is_served_by_the_policy() {
        let r = rig();
        let gain = CmdRequest::for_command(1, 0, 0x0521, Direction::Get, 0, 4, vec![]);
        assert_eq!(run(&r.router, gain.clone(), LOCAL).response.status, LinkStatus::OK);
        assert_eq!(run(&r.router, gain, VIEWER).response.status, LinkStatus::OK);
        let w = CmdRequest::for_command(1, 0, 0x0521, Direction::Set, 1, 4, vec![0; 4]);
        assert_eq!(run(&r.router, w, VIEWER).response.status, LinkStatus::DENIED);
        assert_eq!(r.device.requests().len(), 2);
    }

    /// A 1.1.6 opcode (page 0) names no command in the table, so it is
    /// config: refused to all but an admin.
    #[test]
    fn a_page_zero_request_is_config() {
        let r = rig();
        let legacy = CmdRequest::get(1, 0, 0x50, 9, 2, 24);
        assert_eq!(run(&r.router, legacy, REMOTE).response.status, LinkStatus::DENIED);
        assert!(r.device.requests().is_empty());
    }

    #[test]
    fn a_paged_set_is_a_write_and_a_paged_get_is_not() {
        let r = rig();
        let w1 = Duration::from_secs(1);
        run(&r.router, CmdRequest::for_command(1, 0, 0x0521, Direction::Get, 0, 4, vec![]), LOCAL);
        assert_eq!(r.router.consume_attribution(w1), 0);
        run(&r.router, CmdRequest::for_command(1, 0, 0x0521, Direction::Set, 1, 4, vec![0; 4]), LOCAL);
        assert_eq!(r.router.consume_attribution(w1), LOCAL.id);
    }

    /// START, STOP and reset never notify, so they leave nothing in the
    /// attribution queue for another session's notification to take; nor do
    /// the other SETs the firmware documents as silent.
    #[test]
    fn silent_sets_leave_no_attribution_behind() {
        let r = rig();
        for id in [cmd::MEAS_RTA_START, cmd::MEAS_RTA_RESET, cmd::MEAS_RTA_STOP, 0x0420, 0x082B, 0x0A20, 0x0A21] {
            run(&r.router, CmdRequest::for_command(1, 0, id, Direction::Set, 0, 1, vec![0]), LOCAL);
            assert_eq!(r.router.consume_attribution(Duration::from_secs(1)), 0, "0x{id:04X}");
        }
        run(&r.router, rta(cmd::MEAS_RTA_START), LOCAL);
        run(&r.router, vol(), REMOTE);
        assert_eq!(r.router.consume_attribution(Duration::from_secs(1)), REMOTE.id);
    }

    #[test]
    fn the_writer_queue_is_capped() {
        let r = rig();
        for i in 0..70u16 {
            run(&r.router, set(USER_VOLUME, i, 1), if i < 6 { OTHER } else { REMOTE });
        }
        let writers = r.router.pending_writers();
        assert_eq!(writers.len(), 64);
        assert!(writers.iter().all(|w| w.0 == REMOTE.id), "the oldest went first");
    }
}
