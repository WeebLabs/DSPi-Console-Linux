//! Hub-side polling (spec 7.6, 8.4): a session subscribes a GET in one of
//! its 16 slots at a rate, the hub reads it on that schedule and sends the
//! result as a POLL frame. Identical specs from several sessions are read
//! once, at the highest rate granted, and each subscriber gets its share.
//!
//! Port of the Windows `PollScheduler` (the macOS one, with the Windows
//! timing): the elapsed time since the last tick drives the reads, so a slow
//! tick neither speeds nor bursts a poll; rates cap at 20 Hz and a session's
//! polls fit 200 kB/s together; three failures in a row send one
//! `poll.error` per subscriber and halve the rate until a read succeeds.
//! Reads go through the device's router as the hub (see `LinkHub`): over USB
//! they queue with every other command, over a wireless link beside it.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::clock::Clock;
use super::SessionId;
use crate::link::frames::{CmdRequest, CmdResponse, Direction};
use crate::link::messages::LinkKind;
use crate::link::policy::{CommandClass, Policy, Role};
use crate::link::status::LinkStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PollSpec {
    pub handle: u8,
    pub req: u8,
    pub w_value: u16,
    pub w_index: u16,
    pub len: u16,
}

impl PollSpec {
    pub fn command_id(&self) -> u16 {
        (self.w_index & 0xFF00) | self.req as u16
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PollRequest {
    pub slot: i64,
    pub spec: PollSpec,
    pub hz: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PollGrant {
    pub slot: i64,
    /// 0 when refused.
    pub hz: f64,
}

pub const MAX_SLOT: i64 = 15;
/// Reads per second for the polls of a device reached over Wi-Fi and over
/// Bluetooth LE (macOS `WiFiTuning` / `BLETuning.maxPollRequestsPerSecond`).
pub const WIFI_MAX_REQUESTS_PER_SECOND: f64 = 50.0;
pub const BLE_MAX_REQUESTS_PER_SECOND: f64 = 8.0;

/// The cap for a device reached over `link`.
pub fn max_requests_over(link: &LinkKind) -> Option<f64> {
    match link {
        LinkKind::Wifi => Some(WIFI_MAX_REQUESTS_PER_SECOND),
        LinkKind::Ble => Some(BLE_MAX_REQUESTS_PER_SECOND),
        _ => None,
    }
}

pub const FAILURES_BEFORE_ERROR: u32 = 3;

pub type ExecuteFn = Arc<dyn Fn(CmdRequest) -> CmdResponse + Send + Sync>;
/// (session, slot, handle, payload)
pub type OnPoll = Arc<dyn Fn(SessionId, u8, u8, Vec<u8>) + Send + Sync>;
/// (session, slot, handle, status)
pub type OnPollError = Arc<dyn Fn(SessionId, u8, u8, LinkStatus) + Send + Sync>;

#[derive(Clone, Debug)]
pub struct PollConfig {
    pub max_hz: f64,
    pub budget_bytes_per_second: f64,
    pub tick_interval: Duration,
    /// Run a tick thread; tests call `tick` themselves.
    pub drive_with_thread: bool,
}

impl Default for PollConfig {
    fn default() -> Self {
        PollConfig {
            max_hz: 20.0,
            budget_bytes_per_second: 200_000.0,
            tick_interval: Duration::from_millis(50),
            drive_with_thread: true,
        }
    }
}

struct Sub {
    id: u64,
    capped_hz: f64,
    /// Within the session's byte budget.
    budget_hz: f64,
    granted_hz: f64,
    deliver_acc: f64,
}

struct SpecState {
    id: u64,
    spec: PollSpec,
    subs: HashMap<(SessionId, u8), Sub>,
    exec_acc: f64,
    consecutive_failures: u32,
    error_reported: bool,
    rate_factor: f64,
}

impl SpecState {
    fn max_granted(&self) -> f64 {
        self.subs.values().map(|s| s.granted_hz).fold(0.0, f64::max)
    }
}

struct State {
    specs: HashMap<PollSpec, SpecState>,
    session_slots: HashMap<SessionId, HashMap<u8, PollSpec>>,
    last_tick: Instant,
    /// What the device's link takes, `None` without a limit (USB).
    max_requests: Option<f64>,
    next_id: u64,
}

struct Inner {
    state: Mutex<State>,
    tick_gate: Mutex<()>,
    stopped: AtomicBool,
    wake: Condvar,
    wake_lock: Mutex<()>,
    execute: ExecuteFn,
    policy: Arc<Policy>,
    on_poll: OnPoll,
    on_poll_error: Option<OnPollError>,
    clock: Arc<dyn Clock>,
    config: PollConfig,
}

#[derive(Clone)]
pub struct PollScheduler {
    inner: Arc<Inner>,
}

impl PollScheduler {
    pub fn new(
        execute: ExecuteFn,
        policy: Arc<Policy>,
        on_poll: OnPoll,
        on_poll_error: Option<OnPollError>,
        clock: Arc<dyn Clock>,
        config: PollConfig,
    ) -> Self {
        let now = clock.now();
        let drive = config.drive_with_thread;
        let inner = Arc::new(Inner {
            state: Mutex::new(State { specs: HashMap::new(), session_slots: HashMap::new(), last_tick: now, max_requests: None, next_id: 0 }),
            tick_gate: Mutex::new(()),
            stopped: AtomicBool::new(false),
            wake: Condvar::new(),
            wake_lock: Mutex::new(()),
            execute,
            policy,
            on_poll,
            on_poll_error,
            clock,
            config,
        });
        if drive {
            let weak = Arc::downgrade(&inner);
            std::thread::Builder::new()
                .name("DSPi Link polls".into())
                .spawn(move || Self::run(weak))
                .expect("spawn poll thread");
        }
        PollScheduler { inner }
    }

    /// The tick thread: every tick interval while something is subscribed,
    /// asleep (no timer) while nothing is. Ends when stopped or dropped.
    fn run(weak: std::sync::Weak<Inner>) {
        loop {
            let Some(inner) = weak.upgrade() else { return };
            if inner.stopped.load(Ordering::SeqCst) {
                return;
            }
            let idle = inner.state.lock().unwrap().specs.is_empty();
            {
                let guard = inner.wake_lock.lock().unwrap();
                if idle {
                    // Woken by a subscribe or stop; time spent idle is not
                    // owed to anyone.
                    let _g = inner.wake.wait_timeout(guard, Duration::from_secs(1)).unwrap();
                    inner.state.lock().unwrap().last_tick = inner.clock.now();
                    continue;
                }
                let _g = inner.wake.wait_timeout(guard, inner.config.tick_interval).unwrap();
            }
            if inner.stopped.load(Ordering::SeqCst) {
                return;
            }
            let s = PollScheduler { inner };
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.tick())).is_err() {
                log::error!("link hub: poll tick panicked");
            }
        }
    }

    /// Whether two handles are the same scheduler (one attachment).
    pub fn is_same(&self, other: &PollScheduler) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    // ── Subscription ──

    /// Sets slots for a session (replacing what each slot held) and answers
    /// the granted rate per request, 0 where refused: a slot out of range,
    /// a spec that is not a pollable read for this role, or a rate not above
    /// zero. A refused request still clears its slot.
    pub fn subscribe(&self, session: SessionId, role: Role, requests: &[PollRequest]) -> Vec<PollGrant> {
        let mut st = self.inner.state.lock().unwrap();
        if self.inner.stopped.load(Ordering::SeqCst) {
            return requests.iter().map(|r| PollGrant { slot: r.slot, hz: 0.0 }).collect();
        }
        for r in requests {
            if !(0..=MAX_SLOT).contains(&r.slot) {
                continue;
            }
            let slot = r.slot as u8;
            remove_slot_locked(&mut st, session, slot);
            if !self.is_pollable(role, &r.spec) {
                continue;
            }
            // NaN and negatives are refused along with zero.
            if r.hz.is_nan() || r.hz <= 0.0 {
                continue;
            }
            let capped = r.hz.min(self.inner.config.max_hz);
            st.next_id += 1;
            let sub_id = st.next_id;
            st.next_id += 1;
            let spec_id = st.next_id;
            let state = st.specs.entry(r.spec).or_insert_with(|| SpecState {
                id: spec_id,
                spec: r.spec,
                subs: HashMap::new(),
                exec_acc: 0.0,
                consecutive_failures: 0,
                error_reported: false,
                rate_factor: 1.0,
            });
            state.subs.insert((session, slot), Sub { id: sub_id, capped_hz: capped, budget_hz: 0.0, granted_hz: 0.0, deliver_acc: 0.0 });
            st.session_slots.entry(session).or_default().insert(slot, r.spec);
        }
        self.rescale_locked(&mut st, session);
        let grants = requests
            .iter()
            .map(|r| PollGrant {
                slot: r.slot,
                hz: if (0..=MAX_SLOT).contains(&r.slot) { granted_locked(&st, session, r.slot as u8).unwrap_or(0.0) } else { 0.0 },
            })
            .collect();
        drop(st);
        self.inner.wake.notify_all();
        grants
    }

    pub fn unsubscribe(&self, session: SessionId, slots: &[i64]) {
        let mut st = self.inner.state.lock().unwrap();
        for &slot in slots {
            if (0..=MAX_SLOT).contains(&slot) {
                remove_slot_locked(&mut st, session, slot as u8);
            }
        }
        // The session's remaining polls may fit the budget better now.
        self.rescale_locked(&mut st, session);
    }

    /// Reads per second the device's link takes over all sessions (a
    /// wireless one shares the air with the audio), `None` without a limit.
    /// Rates already granted change with it.
    pub fn set_max_requests_per_second(&self, max: Option<f64>) {
        let mut st = self.inner.state.lock().unwrap();
        st.max_requests = max;
        fit_to_link_locked(&mut st);
    }

    pub fn unsubscribe_all(&self, session: SessionId) {
        let mut st = self.inner.state.lock().unwrap();
        let Some(slots) = st.session_slots.get(&session) else { return };
        let slots: Vec<u8> = slots.keys().copied().collect();
        for slot in slots {
            remove_slot_locked(&mut st, session, slot);
        }
        st.session_slots.remove(&session);
        fit_to_link_locked(&mut st);
    }

    // ── Queries ──

    /// Whether any session but `excluding` polls one of `codes` (full ids).
    pub fn sessions_subscribed(&self, codes: &HashSet<u16>, excluding: SessionId) -> bool {
        let st = self.inner.state.lock().unwrap();
        st.specs
            .values()
            .filter(|s| codes.contains(&s.spec.command_id()))
            .any(|s| s.subs.keys().any(|(session, _)| *session != excluding))
    }

    pub fn granted_hz(&self, session: SessionId, slot: u8) -> Option<f64> {
        granted_locked(&self.inner.state.lock().unwrap(), session, slot)
    }

    pub fn active_spec_count(&self) -> usize {
        self.inner.state.lock().unwrap().specs.len()
    }

    // ── Lifecycle ──

    pub fn stop(&self) {
        self.inner.stopped.store(true, Ordering::SeqCst);
        {
            let mut st = self.inner.state.lock().unwrap();
            st.specs.clear();
            st.session_slots.clear();
        }
        self.inner.wake.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::SeqCst)
    }

    /// Runs every read that fell due since the last tick. Reentrant calls
    /// (a slow tick overlapping the next) return at once.
    pub fn tick(&self) {
        let Ok(_gate) = self.inner.tick_gate.try_lock() else { return };
        let due = self.collect_due();
        for (spec, id) in due {
            if self.is_stopped() {
                return;
            }
            self.run_one(spec, id);
        }
    }

    fn collect_due(&self) -> Vec<(PollSpec, u64)> {
        let mut due = Vec::new();
        let mut st = self.inner.state.lock().unwrap();
        if self.is_stopped() {
            return due;
        }
        let now = self.inner.clock.now();
        let elapsed = now.saturating_duration_since(st.last_tick).as_secs_f64();
        st.last_tick = now;
        let mut specs: Vec<&mut SpecState> = st.specs.values_mut().collect();
        // Oldest subscription first, so the order is stable.
        specs.sort_by_key(|s| s.id);
        for state in specs {
            // The read runs at the highest rate any subscriber was granted;
            // slower subscribers get a share of the results.
            let max_granted = state.max_granted();
            if max_granted <= 0.0 {
                continue;
            }
            state.exec_acc += max_granted * state.rate_factor * elapsed;
            if state.exec_acc < 1.0 {
                continue;
            }
            // Keep the fraction (so 12 Hz averages 12 Hz on a 50 ms tick) but
            // not whole periods a stall missed: no catch-up burst.
            state.exec_acc -= state.exec_acc.floor();
            due.push((state.spec, state.id));
        }
        due
    }

    fn is_current(st: &State, spec: &PollSpec, id: u64) -> bool {
        st.specs.get(spec).is_some_and(|s| s.id == id)
    }

    fn run_one(&self, spec: PollSpec, id: u64) {
        {
            let st = self.inner.state.lock().unwrap();
            // Unsubscribed since it was found due: don't read it at all.
            if self.is_stopped() || !Self::is_current(&st, &spec, id) {
                return;
            }
        }
        let request = CmdRequest {
            tag: 0,
            handle: spec.handle,
            direction: Direction::Get,
            b_request: spec.req,
            w_value: spec.w_value,
            w_index: spec.w_index,
            w_length: spec.len,
            payload: vec![],
        };
        let execute = Arc::clone(&self.inner.execute);
        let response = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(request)))
            .unwrap_or(CmdResponse { tag: 0, status: LinkStatus::ERROR, payload: vec![] });

        let mut deliveries: Vec<(SessionId, u8, u64)> = Vec::new();
        let mut errors: Vec<(SessionId, u8)> = Vec::new();
        {
            let mut st = self.inner.state.lock().unwrap();
            if self.is_stopped() || !Self::is_current(&st, &spec, id) {
                return;
            }
            let state = st.specs.get_mut(&spec).unwrap();
            if response.status == LinkStatus::OK {
                state.consecutive_failures = 0;
                state.error_reported = false;
                state.rate_factor = 1.0;
                let max_granted = state.max_granted();
                if max_granted > 0.0 {
                    let mut keys: Vec<_> = state.subs.keys().copied().collect();
                    keys.sort();
                    for key in keys {
                        let sub = state.subs.get_mut(&key).unwrap();
                        // Deliver grantedHz / maxGranted of the results, so
                        // a half-rate subscriber sees every other one.
                        sub.deliver_acc += sub.granted_hz / max_granted;
                        if sub.deliver_acc < 1.0 {
                            continue;
                        }
                        sub.deliver_acc -= 1.0;
                        deliveries.push((key.0, key.1, sub.id));
                    }
                }
            } else {
                // Spec 8.4: nothing for a failed tick; after three in a row,
                // one poll.error per subscriber and half rate until a read
                // succeeds.
                state.consecutive_failures += 1;
                if state.consecutive_failures >= FAILURES_BEFORE_ERROR && !state.error_reported {
                    state.error_reported = true;
                    state.rate_factor = 0.5;
                    let mut keys: Vec<_> = state.subs.keys().copied().collect();
                    keys.sort();
                    errors = keys;
                }
            }
        }
        for (session, slot, sub_id) in deliveries {
            if self.is_stopped() {
                return;
            }
            {
                // Unsubscribed, or the slot given another poll, since the
                // list was made: a client reads a POLL by its slot alone.
                let st = self.inner.state.lock().unwrap();
                let current = st
                    .specs
                    .get(&spec)
                    .filter(|s| s.id == id)
                    .and_then(|s| s.subs.get(&(session, slot)))
                    .is_some_and(|s| s.id == sub_id);
                if !current {
                    continue;
                }
            }
            (self.inner.on_poll)(session, slot, spec.handle, response.payload.clone());
        }
        if let Some(on_error) = &self.inner.on_poll_error {
            for (session, slot) in errors {
                if self.is_stopped() {
                    return;
                }
                on_error(session, slot, spec.handle, response.status);
            }
        }
    }

    // ── Helpers ──

    fn is_pollable(&self, role: Role, spec: &PollSpec) -> bool {
        let id = spec.command_id();
        (spec.w_index >> 8) != 0
            && spec.len != 0
            && id != 0x0240
            && id != 0x0241
            && self.inner.policy.classify(id, Direction::Get) == CommandClass::Read
            && self.inner.policy.is_allowed(role, id, Direction::Get)
    }

    /// Scales a session's polls down together so they fit the byte budget.
    fn rescale_locked(&self, st: &mut State, session: SessionId) {
        let Some(slots) = st.session_slots.get(&session).cloned() else { return };
        let total: f64 = slots
            .iter()
            .filter_map(|(slot, spec)| st.specs.get(spec)?.subs.get(&(session, *slot)).map(|s| spec.len as f64 * s.capped_hz))
            .sum();
        let budget = self.inner.config.budget_bytes_per_second;
        let scale = if total > budget && total > 0.0 { budget / total } else { 1.0 };
        for (slot, spec) in slots {
            if let Some(sub) = st.specs.get_mut(&spec).and_then(|s| s.subs.get_mut(&(session, slot))) {
                sub.budget_hz = sub.capped_hz * scale;
            }
        }
        fit_to_link_locked(st);
    }
}

/// Every grant from its budgeted rate, scaled by one common factor when the
/// executed reads (each spec runs at its fastest reader's rate) would pass
/// what the link takes.
fn fit_to_link_locked(st: &mut State) {
    let factor = match st.max_requests {
        Some(cap) => {
            let total: f64 = st.specs.values().map(|s| s.subs.values().map(|s| s.budget_hz).fold(0.0, f64::max)).sum();
            if total > cap { cap / total } else { 1.0 }
        }
        None => 1.0,
    };
    for sub in st.specs.values_mut().flat_map(|s| s.subs.values_mut()) {
        sub.granted_hz = sub.budget_hz * factor;
    }
}

fn granted_locked(st: &State, session: SessionId, slot: u8) -> Option<f64> {
    let spec = st.session_slots.get(&session)?.get(&slot)?;
    st.specs.get(spec)?.subs.get(&(session, slot)).map(|s| s.granted_hz)
}

fn remove_slot_locked(st: &mut State, session: SessionId, slot: u8) {
    let Some(slots) = st.session_slots.get_mut(&session) else { return };
    let Some(spec) = slots.remove(&slot) else { return };
    if slots.is_empty() {
        st.session_slots.remove(&session);
    }
    if let Some(state) = st.specs.get_mut(&spec) {
        state.subs.remove(&(session, slot));
        // Last reader gone: stop polling it now (spec 7.6).
        if state.subs.is_empty() {
            st.specs.remove(&spec);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::hub::clock::ManualClock;

    const LEVELS: PollSpec = PollSpec { handle: 0, req: 0x10, w_value: 0, w_index: 0x0902, len: 41 };

    struct Rig {
        clock: Arc<ManualClock>,
        sched: PollScheduler,
        reads: Arc<Mutex<Vec<u16>>>,
        polls: Arc<Mutex<Vec<(SessionId, u8, Vec<u8>)>>>,
        errors: Arc<Mutex<Vec<(SessionId, u8, LinkStatus)>>>,
        status: Arc<Mutex<LinkStatus>>,
    }

    fn rig() -> Rig {
        rig_with(PollConfig { drive_with_thread: false, ..PollConfig::default() })
    }

    fn rig_with(config: PollConfig) -> Rig {
        let clock = Arc::new(ManualClock::new());
        let reads = Arc::new(Mutex::new(vec![]));
        let polls = Arc::new(Mutex::new(vec![]));
        let errors = Arc::new(Mutex::new(vec![]));
        let status = Arc::new(Mutex::new(LinkStatus::OK));
        let (r, s) = (Arc::clone(&reads), Arc::clone(&status));
        let execute: ExecuteFn = Arc::new(move |req: CmdRequest| {
            r.lock().unwrap().push(req.command_id());
            let st = *s.lock().unwrap();
            CmdResponse { tag: 0, status: st, payload: if st == LinkStatus::OK { vec![7; req.w_length as usize] } else { vec![] } }
        });
        let p = Arc::clone(&polls);
        let e = Arc::clone(&errors);
        let sched = PollScheduler::new(
            execute,
            Policy::shared(),
            Arc::new(move |session, slot, _h, payload| p.lock().unwrap().push((session, slot, payload))),
            Some(Arc::new(move |session, slot, _h, status| e.lock().unwrap().push((session, slot, status)))),
            clock.clone(),
            config,
        );
        Rig { clock, sched, reads, polls, errors, status }
    }

    fn req(slot: i64, spec: PollSpec, hz: f64) -> PollRequest {
        PollRequest { slot, spec, hz }
    }

    /// Advance in 50 ms ticks.
    fn run(r: &Rig, ms: u64) {
        for _ in 0..ms / 50 {
            r.clock.advance_ms(50);
            r.sched.tick();
        }
    }

    #[test]
    fn a_poll_runs_at_its_rate() {
        let r = rig();
        let g = r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 10.0)]);
        assert_eq!(g, vec![PollGrant { slot: 0, hz: 10.0 }]);
        run(&r, 1000);
        assert_eq!(r.reads.lock().unwrap().len(), 10);
        assert_eq!(r.polls.lock().unwrap().len(), 10);
        assert_eq!(r.polls.lock().unwrap()[0].2.len(), 41);
    }

    #[test]
    fn a_fractional_rate_averages_out_on_a_50ms_tick() {
        let r = rig();
        r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 12.0)]);
        run(&r, 5000);
        let n = r.reads.lock().unwrap().len();
        assert!((59..=60).contains(&n), "{n}");
    }

    #[test]
    fn rates_cap_at_20_hz() {
        let r = rig();
        let g = r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 100.0)]);
        assert_eq!(g[0].hz, 20.0);
    }

    /// A stall does not cause a burst of catch-up reads.
    #[test]
    fn a_stall_does_not_burst() {
        let r = rig();
        r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 10.0)]);
        r.clock.advance(Duration::from_secs(5));
        r.sched.tick();
        assert_eq!(r.reads.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_byte_budget_scales_a_sessions_polls_together() {
        let r = rig();
        let big = PollSpec { len: 8000, ..LEVELS };
        let bins = PollSpec { req: 0x24, w_index: 0x0902, len: 8000, ..LEVELS };
        let g = r.sched.subscribe(2, Role::Viewer, &[req(0, big, 20.0), req(1, bins, 20.0)]);
        // 2 × 8000 × 20 = 320 kB/s → scaled by 200/320.
        assert!((g[0].hz - 12.5).abs() < 1e-9);
        assert!((g[1].hz - 12.5).abs() < 1e-9);
        // Dropping one gives the other its full rate back.
        r.sched.unsubscribe(2, &[1]);
        assert_eq!(r.sched.granted_hz(2, 0), Some(20.0));
    }

    /// macOS BLEPollCapTests / WiFiLinkHubTests: what a wireless link takes
    /// is shared by all sessions, and a move back to USB lifts it.
    #[test]
    fn a_wireless_link_caps_the_reads_of_all_sessions() {
        let r = rig();
        let other = PollSpec { w_value: 1, ..LEVELS };
        r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 20.0)]);
        r.sched.subscribe(3, Role::Viewer, &[req(0, LEVELS, 20.0), req(1, other, 20.0)]);
        r.sched.set_max_requests_per_second(max_requests_over(&LinkKind::Ble));
        // Two specs at 20 Hz (the shared one runs once) are 40/s: a fifth of it.
        for (session, slot) in [(2, 0), (3, 0), (3, 1)] {
            assert!((r.sched.granted_hz(session, slot).unwrap() - 4.0).abs() < 1e-9);
        }
        run(&r, 5000);
        let n = r.reads.lock().unwrap().len();
        assert!((38..=40).contains(&n), "{n}");
        r.sched.set_max_requests_per_second(max_requests_over(&LinkKind::Wifi));
        assert_eq!(r.sched.granted_hz(3, 1), Some(20.0), "40/s fit into 50");
        r.sched.set_max_requests_per_second(max_requests_over(&LinkKind::Usb));
        assert_eq!(r.sched.granted_hz(2, 0), Some(20.0));
    }

    #[test]
    fn refusals_answer_zero_and_clear_the_slot() {
        let r = rig();
        r.sched.subscribe(2, Role::Viewer, &[req(3, LEVELS, 10.0)]);
        let bulk = PollSpec { req: 0x40, w_index: 0x0202, len: 100, ..LEVELS };
        let chunk = PollSpec { req: 0x41, w_index: 0x0202, len: 100, ..LEVELS };
        let page0 = PollSpec { w_index: 0x0002, ..LEVELS };
        let empty = PollSpec { len: 0, ..LEVELS };
        let g = r.sched.subscribe(
            2,
            Role::Viewer,
            &[req(3, bulk, 10.0), req(4, chunk, 10.0), req(5, page0, 10.0), req(6, empty, 10.0), req(7, LEVELS, 0.0),
              req(8, LEVELS, f64::NAN), req(16, LEVELS, 10.0), req(-1, LEVELS, 10.0)],
        );
        assert!(g.iter().all(|g| g.hz == 0.0), "{g:?}");
        assert_eq!(r.sched.granted_hz(2, 3), None, "a refused request clears its slot");
        assert_eq!(r.sched.active_spec_count(), 0);
    }

    #[test]
    fn only_reads_the_role_may_make_are_pollable() {
        let r = rig();
        // SYS.PLATFORM (0x0120) is a read; a config GET is not pollable.
        let platform = PollSpec { req: 0x20, w_index: 0x0102, len: 7, ..LEVELS };
        assert_eq!(r.sched.subscribe(2, Role::Viewer, &[req(0, platform, 1.0)])[0].hz, 1.0);
        let policy = Policy::shared();
        let config_get = policy
            .entries()
            .iter()
            .find(|e| e.class_for(Direction::Get) == Some(CommandClass::Config) && (e.id >> 8) != 0)
            .map(|e| e.id);
        if let Some(id) = config_get {
            let spec = PollSpec { req: (id & 0xFF) as u8, w_index: (id & 0xFF00) | 2, len: 4, ..LEVELS };
            assert_eq!(r.sched.subscribe(2, Role::Admin, &[req(1, spec, 1.0)])[0].hz, 0.0);
        }
    }

    #[test]
    fn identical_specs_share_one_read() {
        let r = rig();
        r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 20.0)]);
        r.sched.subscribe(3, Role::Viewer, &[req(5, LEVELS, 10.0)]);
        assert_eq!(r.sched.active_spec_count(), 1);
        run(&r, 1000);
        assert_eq!(r.reads.lock().unwrap().len(), 20);
        let polls = r.polls.lock().unwrap();
        assert_eq!(polls.iter().filter(|p| p.0 == 2).count(), 20);
        assert_eq!(polls.iter().filter(|p| p.0 == 3 && p.1 == 5).count(), 10);
    }

    #[test]
    fn three_failures_send_one_error_each_and_halve_the_rate() {
        let r = rig();
        r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 10.0)]);
        r.sched.subscribe(3, Role::Viewer, &[req(1, LEVELS, 10.0)]);
        *r.status.lock().unwrap() = LinkStatus::TIMEOUT;
        run(&r, 200);
        assert!(r.errors.lock().unwrap().is_empty());
        run(&r, 100);
        assert_eq!(*r.errors.lock().unwrap(), vec![(2, 0, LinkStatus::TIMEOUT), (3, 1, LinkStatus::TIMEOUT)]);
        // Half rate, and no second error.
        r.reads.lock().unwrap().clear();
        run(&r, 2000);
        assert_eq!(r.reads.lock().unwrap().len(), 10);
        assert_eq!(r.errors.lock().unwrap().len(), 2);
        assert!(r.polls.lock().unwrap().is_empty());
        // A success restores the rate and re-arms the error.
        *r.status.lock().unwrap() = LinkStatus::OK;
        run(&r, 200);
        r.reads.lock().unwrap().clear();
        run(&r, 1000);
        assert_eq!(r.reads.lock().unwrap().len(), 10);
        *r.status.lock().unwrap() = LinkStatus::ERROR;
        run(&r, 500);
        assert_eq!(r.errors.lock().unwrap().len(), 4);
    }

    #[test]
    fn unsubscribe_stops_the_read_and_sessions_subscribed_sees_it() {
        let r = rig();
        r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 10.0)]);
        let codes: HashSet<u16> = [0x0910].into_iter().collect();
        assert!(r.sched.sessions_subscribed(&codes, 3));
        assert!(!r.sched.sessions_subscribed(&codes, 2));
        r.sched.unsubscribe_all(2);
        assert_eq!(r.sched.active_spec_count(), 0);
        run(&r, 500);
        assert!(r.reads.lock().unwrap().is_empty());
    }

    #[test]
    fn a_resubscribed_slot_replaces_its_spec() {
        let r = rig();
        r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 10.0)]);
        let other = PollSpec { w_value: 1, ..LEVELS };
        r.sched.subscribe(2, Role::Viewer, &[req(0, other, 10.0)]);
        assert_eq!(r.sched.active_spec_count(), 1);
        run(&r, 100);
        assert_eq!(r.polls.lock().unwrap().len(), 1);
    }

    #[test]
    fn stop_refuses_and_clears() {
        let r = rig();
        r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 10.0)]);
        r.sched.stop();
        assert_eq!(r.sched.active_spec_count(), 0);
        assert_eq!(r.sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 10.0)])[0].hz, 0.0);
        run(&r, 500);
        assert!(r.reads.lock().unwrap().is_empty());
    }

    #[test]
    fn the_thread_drives_ticks() {
        let clock: Arc<dyn Clock> = Arc::new(crate::link::hub::clock::SystemClock);
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let sched = PollScheduler::new(
            Arc::new(|req: CmdRequest| CmdResponse { tag: 0, status: LinkStatus::OK, payload: vec![1; req.w_length as usize] }),
            Policy::shared(),
            Arc::new(move |s, slot, _h, _p| {
                let _ = tx.lock().unwrap().send((s, slot));
            }),
            None,
            clock,
            PollConfig::default(),
        );
        sched.subscribe(2, Role::Viewer, &[req(0, LEVELS, 20.0)]);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), (2, 0));
        sched.stop();
    }
}
