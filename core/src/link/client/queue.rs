//! A serial queue with timers: one thread that runs posted jobs in order and
//! delayed jobs when they fall due. The client side's transports, composite
//! and browser keep their state on it, as the macOS classes keep theirs on
//! the main thread, so their reactions to events never race each other.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce() + Send>;

enum Msg {
    Run(Job),
    At(Instant, Job),
    Stop,
}

struct Timed {
    due: Instant,
    seq: u64,
    job: Job,
}

impl PartialEq for Timed {
    fn eq(&self, o: &Self) -> bool {
        (self.due, self.seq) == (o.due, o.seq)
    }
}
impl Eq for Timed {}
impl PartialOrd for Timed {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Timed {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        (self.due, self.seq).cmp(&(o.due, o.seq))
    }
}

/// A cancellable delayed job: dropping the handle does not cancel it.
#[derive(Clone, Default)]
pub struct TimerHandle(Arc<Mutex<bool>>);

impl TimerHandle {
    pub fn cancel(&self) {
        *self.0.lock().unwrap() = true;
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.lock().unwrap()
    }
}

/// The queue. Cheap to clone; the thread ends when [`SerialQueue::stop`] is
/// called or every clone is gone.
#[derive(Clone)]
pub struct SerialQueue {
    tx: Sender<Msg>,
    thread: ThreadId,
}

impl SerialQueue {
    pub fn new(name: &str) -> SerialQueue {
        let (tx, rx) = mpsc::channel::<Msg>();
        let handle = thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let mut timers: BinaryHeap<Reverse<Timed>> = BinaryHeap::new();
                let mut seq = 0u64;
                loop {
                    // Everything due runs first, in deadline order.
                    let now = Instant::now();
                    while timers.peek().is_some_and(|Reverse(t)| t.due <= now) {
                        let Reverse(t) = timers.pop().unwrap();
                        (t.job)();
                    }
                    let msg = match timers.peek() {
                        Some(Reverse(t)) => match rx.recv_timeout(t.due.saturating_duration_since(Instant::now())) {
                            Ok(m) => m,
                            Err(RecvTimeoutError::Timeout) => continue,
                            Err(RecvTimeoutError::Disconnected) => return,
                        },
                        None => match rx.recv() {
                            Ok(m) => m,
                            Err(_) => return,
                        },
                    };
                    match msg {
                        Msg::Run(job) => job(),
                        Msg::At(due, job) => {
                            seq += 1;
                            timers.push(Reverse(Timed { due, seq, job }));
                        }
                        Msg::Stop => return,
                    }
                }
            })
            .expect("spawn link client queue");
        SerialQueue { tx, thread: handle.thread().id() }
    }

    /// True on the queue's own thread.
    pub fn is_current(&self) -> bool {
        thread::current().id() == self.thread
    }

    pub fn post(&self, f: impl FnOnce() + Send + 'static) {
        let _ = self.tx.send(Msg::Run(Box::new(f)));
    }

    /// Runs `f` now when already on the queue, otherwise posts it (the
    /// macOS `onMain`).
    pub fn run_or_post(&self, f: impl FnOnce() + Send + 'static) {
        if self.is_current() {
            f()
        } else {
            self.post(f)
        }
    }

    pub fn after(&self, delay: Duration, f: impl FnOnce() + Send + 'static) -> TimerHandle {
        let handle = TimerHandle::default();
        let h = handle.clone();
        let _ = self.tx.send(Msg::At(
            Instant::now() + delay,
            Box::new(move || {
                if !h.is_cancelled() {
                    f()
                }
            }),
        ));
        handle
    }

    /// Runs `f` on the queue and waits for its result; on the queue itself
    /// it runs at once. None if the queue has stopped.
    pub fn sync<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
        if self.is_current() {
            return Some(f());
        }
        let (tx, rx) = mpsc::channel();
        self.post(move || {
            let _ = tx.send(f());
        });
        rx.recv().ok()
    }

    /// Waits until every job posted before this call has run.
    pub fn flush(&self) {
        let _ = self.sync(|| ());
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_run_in_order_and_timers_when_due() {
        let q = SerialQueue::new("test queue");
        let log = Arc::new(Mutex::new(Vec::new()));
        // Hold the queue while the jobs go in, so the cancel always comes
        // before the cancelled timer could run.
        let (release, held) = mpsc::channel::<()>();
        q.post(move || {
            let _ = held.recv();
        });
        // Deadlines are taken when each call is made, and the posted job must
        // reach the queue before the first one falls due: the gaps are wide
        // enough that a test thread descheduled on a loaded machine cannot
        // close them (20 ms gaps could).
        let l = Arc::clone(&log);
        q.after(Duration::from_millis(400), move || l.lock().unwrap().push(3));
        let l = Arc::clone(&log);
        q.after(Duration::from_millis(200), move || l.lock().unwrap().push(2));
        let l = Arc::clone(&log);
        q.post(move || l.lock().unwrap().push(1));
        let l = Arc::clone(&log);
        let cancelled = q.after(Duration::from_millis(300), move || l.lock().unwrap().push(99));
        cancelled.cancel();
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while log.lock().unwrap().len() < 3 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        q.flush();
        assert_eq!(*log.lock().unwrap(), vec![1, 2, 3]);
        assert_eq!(q.sync(|| 7), Some(7));
        let q2 = q.clone();
        assert_eq!(q.sync(move || q2.is_current()), Some(true));
        assert!(!q.is_current());
        q.stop();
    }
}
