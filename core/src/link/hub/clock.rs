//! Time and deferred work for the hub, injectable so tests run without
//! sleeping: [`SystemClock`] and [`ThreadTimers`] in production,
//! [`ManualClock`] (both at once) in tests.

use std::collections::BinaryHeap;
use std::cmp::Reverse;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Monotonic time for deadlines and windows, wall time for timestamps that
/// are shown or stored (`created`, `last_seen`).
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn wall(&self) -> SystemTime;
}

/// One-shot deferred work. The callback runs on a timer thread (or, for
/// [`ManualClock`], inside `advance`), never under a hub lock.
pub trait Timers: Send + Sync {
    fn after(&self, delay: Duration, f: Box<dyn FnOnce() + Send>);
}

#[derive(Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn wall(&self) -> SystemTime {
        SystemTime::now()
    }
}

type Job = Box<dyn FnOnce() + Send>;

struct Pending {
    due: Instant,
    seq: u64,
    job: Job,
}

impl PartialEq for Pending {
    fn eq(&self, o: &Self) -> bool {
        (self.due, self.seq) == (o.due, o.seq)
    }
}
impl Eq for Pending {}
impl PartialOrd for Pending {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Pending {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        (self.due, self.seq).cmp(&(o.due, o.seq))
    }
}

struct TimerState {
    heap: BinaryHeap<Reverse<Pending>>,
    seq: u64,
    started: bool,
}

/// Production timers: one thread, started on first use, sleeping until the
/// earliest deadline (and not at all while nothing is pending).
pub struct ThreadTimers {
    shared: Arc<(Mutex<TimerState>, Condvar)>,
}

impl Default for ThreadTimers {
    fn default() -> Self {
        ThreadTimers {
            shared: Arc::new((Mutex::new(TimerState { heap: BinaryHeap::new(), seq: 0, started: false }), Condvar::new())),
        }
    }
}

impl ThreadTimers {
    fn run(shared: Arc<(Mutex<TimerState>, Condvar)>) {
        let (lock, cv) = &*shared;
        let mut st = lock.lock().unwrap();
        loop {
            let now = Instant::now();
            match st.heap.peek() {
                None => st = cv.wait(st).unwrap(),
                Some(Reverse(p)) if p.due > now => {
                    let wait = p.due - now;
                    st = cv.wait_timeout(st, wait).unwrap().0;
                }
                Some(_) => {
                    let Reverse(p) = st.heap.pop().unwrap();
                    drop(st);
                    (p.job)();
                    st = lock.lock().unwrap();
                }
            }
        }
    }
}

impl Timers for ThreadTimers {
    fn after(&self, delay: Duration, f: Box<dyn FnOnce() + Send>) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        st.seq += 1;
        let seq = st.seq;
        st.heap.push(Reverse(Pending { due: Instant::now() + delay, seq, job: f }));
        if !st.started {
            st.started = true;
            let shared = Arc::clone(&self.shared);
            std::thread::Builder::new()
                .name("DSPi Link timers".into())
                .spawn(move || Self::run(shared))
                .expect("spawn timer thread");
        }
        cv.notify_one();
    }
}

struct ManualState {
    offset: Duration,
    heap: BinaryHeap<Reverse<Pending>>,
    seq: u64,
}

/// A clock and timer queue that move only when told: `advance` moves time
/// and runs every timer that falls due, in deadline order.
pub struct ManualClock {
    base: Instant,
    wall_base: SystemTime,
    state: Mutex<ManualState>,
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ManualClock {
    pub fn new() -> Self {
        ManualClock {
            base: Instant::now(),
            // A fixed, whole-second wall time keeps timestamps predictable.
            wall_base: SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
            state: Mutex::new(ManualState { offset: Duration::ZERO, heap: BinaryHeap::new(), seq: 0 }),
        }
    }

    pub fn advance(&self, by: Duration) {
        let target = {
            let mut st = self.state.lock().unwrap();
            st.offset += by;
            st.offset
        };
        loop {
            let job = {
                let mut st = self.state.lock().unwrap();
                match st.heap.peek() {
                    Some(Reverse(p)) if p.due <= self.base + target => st.heap.pop().map(|Reverse(p)| p.job),
                    _ => None,
                }
            };
            match job {
                Some(job) => job(),
                None => break,
            }
        }
    }

    pub fn advance_ms(&self, ms: u64) {
        self.advance(Duration::from_millis(ms))
    }

    /// Timers not yet due.
    pub fn pending_timers(&self) -> usize {
        self.state.lock().unwrap().heap.len()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.base + self.state.lock().unwrap().offset
    }
    fn wall(&self) -> SystemTime {
        self.wall_base + self.state.lock().unwrap().offset
    }
}

impl Timers for ManualClock {
    fn after(&self, delay: Duration, f: Box<dyn FnOnce() + Send>) {
        let mut st = self.state.lock().unwrap();
        st.seq += 1;
        let seq = st.seq;
        let due = self.base + st.offset + delay;
        st.heap.push(Reverse(Pending { due, seq, job: f }));
    }
}

/// ISO-8601 UTC with a `Z` and whole seconds (spec 7.1).
pub fn iso8601(t: SystemTime) -> String {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// The inverse of [`iso8601`] for the forms it writes (fractions ignored).
pub fn parse_iso8601(s: &str) -> Option<SystemTime> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    if !s.ends_with('Z') {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d, hh, mm, ss) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hh * 3600 + mm * 60 + ss;
    if secs < 0 {
        return None;
    }
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn manual_timers_fire_in_deadline_order_when_due() {
        let clock = Arc::new(ManualClock::new());
        let order = Arc::new(Mutex::new(Vec::new()));
        for (ms, tag) in [(30u64, 3), (10, 1), (20, 2)] {
            let o = Arc::clone(&order);
            clock.after(Duration::from_millis(ms), Box::new(move || o.lock().unwrap().push(tag)));
        }
        clock.advance_ms(15);
        assert_eq!(*order.lock().unwrap(), vec![1]);
        clock.advance_ms(100);
        assert_eq!(*order.lock().unwrap(), vec![1, 2, 3]);
    }

    #[test]
    fn a_timer_may_schedule_another() {
        let clock = Arc::new(ManualClock::new());
        let hits = Arc::new(AtomicUsize::new(0));
        let (c, h) = (Arc::clone(&clock), Arc::clone(&hits));
        clock.after(
            Duration::from_millis(10),
            Box::new(move || {
                h.fetch_add(1, Ordering::SeqCst);
                let h2 = Arc::clone(&h);
                c.after(Duration::from_millis(10), Box::new(move || {
                    h2.fetch_add(1, Ordering::SeqCst);
                }));
            }),
        );
        clock.advance_ms(10);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        clock.advance_ms(10);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn thread_timers_run_jobs() {
        let t = ThreadTimers::default();
        let (tx, rx) = std::sync::mpsc::channel();
        t.after(Duration::from_millis(5), Box::new(move || tx.send(1).unwrap()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
    }

    #[test]
    fn iso8601_round_trips() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_792_362_920);
        let s = iso8601(t);
        assert_eq!(s, "2026-10-18T22:35:20Z");
        assert_eq!(parse_iso8601(&s), Some(t));
        assert_eq!(iso8601(SystemTime::UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(parse_iso8601("2024-02-29T12:00:00Z").map(iso8601).as_deref(), Some("2024-02-29T12:00:00Z"));
        assert_eq!(parse_iso8601("nonsense"), None);
    }
}
