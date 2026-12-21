//! Filter band writes (FILTER.BAND / FILTER.BAND_BYPASS), coalesced per band.
//! A port of the macOS Console's `BandWriter.swift`.
//!
//! FILTER.BAND is deferred on the device: it answers VC_ERR_BUSY while the
//! previous band change is still being applied. A drag sends far more values
//! than the device can take, so only the newest value of each band is kept:
//! writes queue per address `(channel << 8) | band` and drain in order on a
//! worker thread, one at a time. A busy band is resent with its newest value
//! after 1.5 ms, for up to 50 ms; then it is kept and retried 200 ms later so
//! other bands are not held up. A bypass toggle on a band with a full record
//! pending, or in flight on a busy retry, is merged into that record. Pending
//! writes for one connection are dropped when the connection changes.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use log::warn;

use crate::registry::{vc, VendorCommand};
use crate::transport::{Device, VcStatus};

#[derive(Debug, Clone, PartialEq)]
enum Pending {
    Record([u8; 16]),
    Bypass(bool),
}

impl Pending {
    fn command(&self) -> VendorCommand {
        match self {
            Pending::Record(_) => vc::FILTER::BAND,
            Pending::Bypass(_) => vc::FILTER::BAND_BYPASS,
        }
    }
}

#[derive(Default)]
struct State {
    device: Option<Device>,
    pending: HashMap<u16, Pending>,
    order: VecDeque<u16>,
    draining: bool,
}

/// Timing, adjustable for tests.
#[derive(Clone, Copy)]
pub struct Timing {
    pub retry_delay: Duration,
    pub busy_budget: Duration,
    pub busy_backoff: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            retry_delay: Duration::from_micros(1500),
            busy_budget: Duration::from_millis(50),
            busy_backoff: Duration::from_millis(200),
        }
    }
}

struct Inner {
    state: Mutex<State>,
    idle: Condvar,
    timing: Timing,
}

pub struct BandWriter {
    inner: Arc<Inner>,
}

impl Default for BandWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl BandWriter {
    pub fn new() -> Self {
        Self::with_timing(Timing::default())
    }

    pub fn with_timing(timing: Timing) -> Self {
        Self { inner: Arc::new(Inner { state: Mutex::new(State::default()), idle: Condvar::new(), timing }) }
    }

    /// Queue a full 16-byte band record for `address`.
    pub fn write(&self, dev: &Device, address: u16, record: [u8; 16]) {
        self.enqueue(dev, address, Pending::Record(record));
    }

    /// Queue a bypass toggle; merged into a pending record of the same band.
    pub fn write_bypass(&self, dev: &Device, address: u16, bypass: bool) {
        {
            let mut st = self.inner.state.lock().unwrap();
            if Self::same_connection(&st, dev) {
                if let Some(Pending::Record(r)) = st.pending.get_mut(&address) {
                    r[1] = bypass as u8;
                    drop(st);
                    Inner::start_draining(&self.inner);
                    return;
                }
            }
        }
        self.enqueue(dev, address, Pending::Bypass(bypass));
    }

    /// Nothing pending or in flight.
    pub fn is_idle(&self) -> bool {
        let st = self.inner.state.lock().unwrap();
        st.pending.is_empty() && !st.draining
    }

    /// Wait until every queued write has gone out (or `timeout` passes), so
    /// an operation that reads or stores the whole state sees them.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut st = self.inner.state.lock().unwrap();
        while !(st.pending.is_empty() && !st.draining) {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            st = self.inner.idle.wait_timeout(st, deadline - now).unwrap().0;
        }
        true
    }

    fn same_connection(st: &State, dev: &Device) -> bool {
        st.device.as_ref().is_some_and(|d| d.generation() == dev.generation())
    }

    fn enqueue(&self, dev: &Device, address: u16, write: Pending) {
        {
            let mut st = self.inner.state.lock().unwrap();
            // A new device must not receive the old one's pending bands.
            if !Self::same_connection(&st, dev) {
                st.pending.clear();
                st.order.clear();
                st.device = Some(dev.clone());
            }
            if !st.pending.contains_key(&address) {
                st.order.push_back(address);
            }
            st.pending.insert(address, write);
        }
        Inner::start_draining(&self.inner);
    }
}

impl Inner {
    fn start_draining(inner: &Arc<Inner>) {
        {
            let mut st = inner.state.lock().unwrap();
            if st.draining || st.pending.is_empty() {
                return;
            }
            st.draining = true;
        }
        let me = Arc::clone(inner);
        let spawned = thread::Builder::new().name("dspi-bands".into()).spawn(move || me.run());
        if spawned.is_err() {
            inner.state.lock().unwrap().draining = false;
        }
    }

    /// Drain until nothing is pending, backing off after a band stays busy.
    fn run(&self) {
        loop {
            let retry_after = self.drain();
            let mut st = self.state.lock().unwrap();
            if st.pending.is_empty() || retry_after.is_none() && st.device.is_none() {
                st.draining = false;
                self.idle.notify_all();
                return;
            }
            drop(st);
            if let Some(delay) = retry_after {
                thread::sleep(delay);
            }
        }
    }

    /// Send everything pending, in order. Some(backoff) when a band stayed
    /// busy past the budget and was kept for later.
    fn drain(&self) -> Option<Duration> {
        while let Some((dev, address, write)) = self.take_next() {
            let started = Instant::now();
            let mut current = write;
            loop {
                let status = Self::send(&dev, address, &current);
                if status != VcStatus::VcBusy {
                    if status != VcStatus::Ok {
                        dev.report(&current.command(), address, status);
                    }
                    break;
                }
                // Resend the newest value for this band, which may have
                // changed while we waited.
                thread::sleep(self.timing.retry_delay);
                if let Some(newer) = self.take_if_pending(address) {
                    current = Self::merge(current, newer);
                }
                if started.elapsed() > self.timing.busy_budget {
                    warn!("[BANDWRITER] band 0x{address:x} still busy after {} ms; retrying shortly",
                          self.timing.busy_budget.as_millis());
                    self.keep_pending(address, current);
                    return Some(self.timing.busy_backoff);
                }
            }
        }
        None
    }

    fn take_next(&self) -> Option<(Device, u16, Pending)> {
        let mut st = self.state.lock().unwrap();
        let dev = st.device.clone()?;
        // The connection went away: its bands go with it.
        if !dev.transport.is_connected() {
            st.pending.clear();
            st.order.clear();
            return None;
        }
        while let Some(address) = st.order.pop_front() {
            if let Some(write) = st.pending.remove(&address) {
                return Some((dev, address, write));
            }
        }
        None
    }

    fn take_if_pending(&self, address: u16) -> Option<Pending> {
        let mut st = self.state.lock().unwrap();
        let write = st.pending.remove(&address)?;
        st.order.retain(|&a| a != address);
        Some(write)
    }

    fn keep_pending(&self, address: u16, write: Pending) {
        let mut st = self.state.lock().unwrap();
        match st.pending.remove(&address) {
            None => {
                st.pending.insert(address, write);
                st.order.push_front(address);
            }
            Some(newer) => {
                st.pending.insert(address, Self::merge(write, newer));
            }
        }
    }

    /// The write that replaces `current` when `newer` arrives for the same
    /// band. A bypass toggle that arrives while a record is in flight is
    /// merged into the record, or the record's new frequency, gain and Q
    /// would be lost (macOS `BandWriter` drops them).
    fn merge(current: Pending, newer: Pending) -> Pending {
        match (current, newer) {
            (Pending::Record(mut r), Pending::Bypass(b)) => {
                r[1] = b as u8;
                Pending::Record(r)
            }
            (_, newer) => newer,
        }
    }

    fn send(dev: &Device, address: u16, write: &Pending) -> VcStatus {
        // retry: false, since drain resends the newest value itself.
        match write {
            Pending::Record(r) => dev.set(&vc::FILTER::BAND, address, r, false),
            Pending::Bypass(b) => dev.set(&vc::FILTER::BAND_BYPASS, address, &[*b as u8], false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::{device, MockTransport};
    use crate::transport::CmdRequest;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    fn record(gain: u8) -> [u8; 16] {
        let mut r = [0u8; 16];
        r[0] = 1;
        r[15] = gain;
        r
    }

    fn fast() -> BandWriter {
        BandWriter::with_timing(Timing {
            retry_delay: Duration::from_micros(200),
            busy_budget: Duration::from_millis(20),
            busy_backoff: Duration::from_millis(30),
        })
    }

    /// A transport whose first call waits for `release` (a slow board), then
    /// answers busy `busy` times in all, then OK: whatever the test queues
    /// before releasing is queued while the first write is in flight, however
    /// slowly the test thread runs.
    fn held_then_busy(busy: usize) -> (Arc<MockTransport>, Arc<AtomicUsize>, mpsc::Sender<()>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let (release, held) = mpsc::channel::<()>();
        let t = MockTransport::new(move |_| {
            let n = c.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // Released, or the test gave up (sender dropped).
                let _ = held.recv();
            }
            if n < busy { Err(VcStatus::VcBusy) } else { Ok(vec![]) }
        });
        (t, calls, release)
    }

    fn wait_for_first_call(calls: &AtomicUsize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while calls.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the first write never reached the transport");
            thread::sleep(Duration::from_micros(50));
        }
    }

    #[test]
    fn coalesces_per_band_and_keeps_order() {
        // The first write is held in flight until the rest have queued up.
        let (t, calls, release) = held_then_busy(3);
        let (dev, q) = device(Arc::clone(&t));
        let w = fast();
        w.write(&dev, 0x0300, record(1));
        wait_for_first_call(&calls);
        for g in 2..=20 {
            w.write(&dev, 0x0300, record(g));
        }
        w.write(&dev, 0x0301, record(7));
        w.write_bypass(&dev, 0x0301, true);
        release.send(()).unwrap();
        assert!(w.wait_idle(Duration::from_secs(2)));
        let sent: Vec<CmdRequest> = t.requests();
        // Band 0x0300: only a few sends despite 20 writes, the last one the newest
        let b0: Vec<_> = sent.iter().filter(|r| r.w_value == 0x0300).collect();
        assert!(b0.len() <= 5, "{} sends", b0.len());
        assert_eq!(b0.last().unwrap().payload[15], 20);
        // Band 0x0301: one record carrying the merged bypass
        let b1: Vec<_> = sent.iter().filter(|r| r.w_value == 0x0301).collect();
        assert_eq!(b1.len(), 1);
        assert_eq!((b1[0].b_request, b1[0].payload[1], b1[0].payload[15]), (0x10, 1, 7));
        assert!(q.take().is_none());
    }

    #[test]
    fn a_band_busy_past_the_budget_is_retried_later() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let started = Instant::now();
        let t = MockTransport::new(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            if started.elapsed() < Duration::from_millis(40) { Err(VcStatus::VcBusy) } else { Ok(vec![]) }
        });
        let (dev, q) = device(Arc::clone(&t));
        let w = fast();
        w.write(&dev, 0x0505, record(3));
        assert!(w.wait_idle(Duration::from_secs(2)));
        assert!(started.elapsed() >= Duration::from_millis(40));
        assert_eq!(t.requests().last().unwrap().payload[15], 3);
        assert!(q.take().is_none());
    }

    #[test]
    fn refusals_are_reported_against_the_band() {
        let t = MockTransport::new(|r| if r.b_request == 0x11 { Err(VcStatus::VcAddress) } else { Ok(vec![]) });
        let (dev, q) = device(Arc::clone(&t));
        let w = fast();
        w.write_bypass(&dev, 0x0216, true);
        assert!(w.wait_idle(Duration::from_secs(1)));
        let r = q.take().unwrap();
        assert_eq!((r.command, r.value, r.status), (0x0611, 0x0216, VcStatus::VcAddress));
        assert_eq!(t.requests()[0].payload, vec![1]);
    }

    #[test]
    fn a_bypass_during_a_busy_record_is_merged_into_it() {
        // The record stays busy for a while; a bypass toggle arrives meanwhile
        // (while its first send is held in flight, no longer pending).
        let (t, calls, release) = held_then_busy(4);
        let (dev, q) = device(Arc::clone(&t));
        let w = fast();
        w.write(&dev, 0x0402, record(9));
        wait_for_first_call(&calls);
        w.write_bypass(&dev, 0x0402, true);
        release.send(()).unwrap();
        assert!(w.wait_idle(Duration::from_secs(2)));
        let sent = t.requests();
        let last = sent.last().unwrap();
        // The final write is the record (new gain) carrying the bypass
        assert_eq!((last.b_request, last.payload[1], last.payload[15]), (0x10, 1, 9));
        assert!(sent.iter().all(|r| r.b_request == 0x10), "no bare bypass replaced the record");
        assert!(q.take().is_none());
    }

    #[test]
    fn a_bypass_queued_behind_a_kept_record_is_merged() {
        let r = BandWriter::with_timing(Timing::default());
        let inner = &r.inner;
        inner.state.lock().unwrap().pending.insert(0x0101, Pending::Bypass(true));
        inner.keep_pending(0x0101, Pending::Record(record(4)));
        let st = inner.state.lock().unwrap();
        match st.pending.get(&0x0101) {
            Some(Pending::Record(rec)) => assert_eq!((rec[1], rec[15]), (1, 4)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn wait_idle_holds_until_pending_writes_land() {
        // A save waits for this: every queued band has gone out once it returns.
        let t = MockTransport::new(|_| { thread::sleep(Duration::from_millis(3)); Ok(vec![]) });
        let (dev, _) = device(Arc::clone(&t));
        let w = fast();
        for b in 0..8u16 {
            w.write(&dev, 0x0200 | b, record(b as u8));
        }
        assert!(w.wait_idle(Duration::from_secs(2)));
        assert!(w.is_idle());
        assert_eq!(t.requests().len(), 8);
    }

    #[test]
    fn a_new_connection_drops_the_old_ones_bands() {
        let t1 = MockTransport::new(|_| { thread::sleep(Duration::from_millis(5)); Ok(vec![]) });
        let t2 = MockTransport::new(|_| Ok(vec![]));
        let (d1, _) = device(Arc::clone(&t1));
        let (d2, _) = device(Arc::clone(&t2));
        let w = fast();
        w.write(&d1, 0x0100, record(1));
        w.write(&d1, 0x0101, record(1));
        w.write(&d1, 0x0102, record(1));
        w.write(&d2, 0x0200, record(2));
        assert!(w.wait_idle(Duration::from_secs(1)));
        assert!(t1.requests().len() <= 1);
        assert_eq!(t2.requests().len(), 1);
    }
}
