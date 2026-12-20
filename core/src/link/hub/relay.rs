//! Fans the board's notifications out to every session (spec 8.3).
//!
//! Each session has its own bounded FIFO of NOTIFY and RESYNC frames, in the
//! order they happened. A session that falls behind loses its oldest
//! notifications, never anyone else's time: once it catches up it gets one
//! `RESYNC` (reason 0) per device it lost notifications for, and re-reads.
//! The tag is a per-session counter that wraps.
//!
//! Pull-based: the session's writer (a socket task in the next phase, the
//! local UI's pump) takes frames with [`RelayQueue::pop`]; the waker runs
//! when the queue goes from empty to non-empty, outside every lock. The
//! Windows relay has the same semantics with a thread per session; the macOS
//! one a dispatch queue per session and a single resync for any loss.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use super::SessionId;
use crate::link::frames::{resync_reason, NotifyFrame, ResyncFrame};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayItem {
    Notify(NotifyFrame),
    Resync(ResyncFrame),
}

pub type Waker = Arc<dyn Fn() + Send + Sync>;

struct QueueState {
    items: VecDeque<RelayItem>,
    notifies: usize,
    next_tag: u16,
    dropped_handles: Vec<u8>,
    closed: bool,
}

/// One session's queue. The relay holds it while the session is registered.
pub struct RelayQueue {
    state: Mutex<QueueState>,
    waker: Waker,
    capacity: usize,
}

impl RelayQueue {
    /// The next frame, or `None` when there is nothing (or the session was
    /// removed). After notifications were lost the session gets, once its
    /// queue is empty, a resync for each device it lost them for.
    pub fn pop(&self) -> Option<RelayItem> {
        let mut st = self.state.lock().unwrap();
        if st.closed {
            return None;
        }
        if let Some(item) = st.items.pop_front() {
            if matches!(item, RelayItem::Notify(_)) {
                st.notifies -= 1;
            }
            return Some(item);
        }
        if !st.dropped_handles.is_empty() {
            let handle = st.dropped_handles.remove(0);
            return Some(RelayItem::Resync(ResyncFrame { handle, reason: resync_reason::NOTIFICATIONS_DROPPED }));
        }
        None
    }

    /// Notifications waiting.
    pub fn pending_notifies(&self) -> usize {
        self.state.lock().unwrap().notifies
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    fn is_idle(st: &QueueState) -> bool {
        st.items.is_empty() && st.dropped_handles.is_empty()
    }

    /// Returns whether it was idle (so the waker should run) and how many
    /// notifications the push displaced; `None` once closed.
    fn push_notify(&self, handle: u8, origin: SessionId, packet: &[u8]) -> Option<(bool, u64)> {
        let mut st = self.state.lock().unwrap();
        if st.closed {
            return None;
        }
        let was_idle = Self::is_idle(&st);
        let tag = st.next_tag;
        st.next_tag = st.next_tag.wrapping_add(1);
        st.items.push_back(RelayItem::Notify(NotifyFrame { tag, handle, origin, packet: packet.to_vec() }));
        st.notifies += 1;
        let mut dropped = 0;
        while st.notifies > self.capacity {
            // The oldest notification goes; a resync waiting in the queue
            // stays, since it marks a change the session must still see.
            if let Some(i) = st.items.iter().position(|it| matches!(it, RelayItem::Notify(_))) {
                if let Some(RelayItem::Notify(n)) = st.items.remove(i) {
                    st.notifies -= 1;
                    dropped += 1;
                    if !st.dropped_handles.contains(&n.handle) {
                        st.dropped_handles.push(n.handle);
                    }
                }
            } else {
                break;
            }
        }
        Some((was_idle, dropped))
    }

    fn push_resync(&self, frame: ResyncFrame) -> bool {
        let mut st = self.state.lock().unwrap();
        if st.closed {
            return false;
        }
        let was_idle = Self::is_idle(&st);
        st.items.push_back(RelayItem::Resync(frame));
        was_idle
    }

    fn close(&self) {
        let mut st = self.state.lock().unwrap();
        st.closed = true;
        st.items.clear();
        st.notifies = 0;
        st.dropped_handles.clear();
    }
}

pub struct NotifyRelay {
    sessions: Mutex<HashMap<SessionId, Arc<RelayQueue>>>,
    capacity: usize,
    dropped: Mutex<u64>,
}

impl Default for NotifyRelay {
    fn default() -> Self {
        Self::new(256)
    }
}

impl NotifyRelay {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "capacity must be positive");
        NotifyRelay { sessions: Mutex::new(HashMap::new()), capacity, dropped: Mutex::new(0) }
    }

    pub fn session_count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    /// Registers a session (replacing one with the same id, whose queue is
    /// closed). `waker` runs when the queue gains a frame while empty.
    pub fn add_session(&self, id: SessionId, waker: Waker) -> Arc<RelayQueue> {
        let queue = Arc::new(RelayQueue {
            state: Mutex::new(QueueState {
                items: VecDeque::new(),
                notifies: 0,
                next_tag: 0,
                dropped_handles: Vec::new(),
                closed: false,
            }),
            waker,
            capacity: self.capacity,
        });
        let replaced = self.sessions.lock().unwrap().insert(id, Arc::clone(&queue));
        if let Some(old) = replaced {
            old.close();
        }
        queue
    }

    /// Unregisters a session; anything queued for it is discarded.
    pub fn remove_session(&self, id: SessionId) {
        let removed = self.sessions.lock().unwrap().remove(&id);
        if let Some(q) = removed {
            q.close();
        }
    }

    pub fn queue(&self, id: SessionId) -> Option<Arc<RelayQueue>> {
        self.sessions.lock().unwrap().get(&id).cloned()
    }

    fn targets(&self, excluding: &HashSet<SessionId>) -> Vec<Arc<RelayQueue>> {
        let s = self.sessions.lock().unwrap();
        let mut v: Vec<_> = s.iter().filter(|(id, _)| !excluding.contains(id)).collect();
        // A stable order keeps the tests deterministic.
        v.sort_by_key(|(id, _)| **id);
        v.into_iter().map(|(_, q)| Arc::clone(q)).collect()
    }

    /// One v2 notification to every session, with the session that caused it
    /// (0 for nobody). A v1 packet or event 0 (none) is not relayed.
    pub fn publish(&self, handle: u8, origin: SessionId, packet: &[u8]) {
        if packet.len() < 2 || packet[0] != 0x02 || packet[1] == 0x00 {
            return;
        }
        for q in self.targets(&HashSet::new()) {
            if let Some((was_idle, lost)) = q.push_notify(handle, origin, packet) {
                if lost > 0 {
                    *self.dropped.lock().unwrap() += lost;
                }
                if was_idle {
                    (q.waker)();
                }
            }
        }
    }

    /// A RESYNC to every session but those excluded, behind what is queued.
    pub fn resync_all(&self, handle: u8, reason: u8, excluding: &HashSet<SessionId>) {
        for q in self.targets(excluding) {
            if q.push_resync(ResyncFrame { handle, reason }) {
                (q.waker)();
            }
        }
    }

    pub fn pending_depth(&self, id: SessionId) -> usize {
        self.queue(id).map(|q| q.pending_notifies()).unwrap_or(0)
    }

    /// Notifications dropped from slow sessions since the relay was made.
    pub fn dropped_count(&self) -> u64 {
        *self.dropped.lock().unwrap()
    }

    /// Closes every queue.
    pub fn close_all(&self) {
        let all: Vec<_> = self.sessions.lock().unwrap().drain().map(|(_, q)| q).collect();
        for q in all {
            q.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn packet(seq: u8) -> Vec<u8> {
        vec![0x02, 0x02, 0x01, seq, 0, 0, 0, 0, 0]
    }

    fn counter() -> (Arc<AtomicUsize>, Waker) {
        let c = Arc::new(AtomicUsize::new(0));
        let c2 = Arc::clone(&c);
        (c, Arc::new(move || {
            c2.fetch_add(1, Ordering::SeqCst);
        }))
    }

    fn drain(q: &RelayQueue) -> Vec<RelayItem> {
        std::iter::from_fn(|| q.pop()).collect()
    }

    #[test]
    fn every_session_gets_every_notification_with_its_own_tags() {
        let relay = NotifyRelay::new(8);
        let (_, w) = counter();
        let a = relay.add_session(2, Arc::clone(&w));
        relay.publish(0, 0, &packet(1));
        let b = relay.add_session(3, w);
        relay.publish(0, 2, &packet(2));
        let ta: Vec<_> = drain(&a).into_iter().map(|i| match i {
            RelayItem::Notify(n) => (n.tag, n.origin, n.packet[3]),
            _ => panic!(),
        }).collect();
        assert_eq!(ta, vec![(0, 0, 1), (1, 2, 2)]);
        match b.pop().unwrap() {
            RelayItem::Notify(n) => assert_eq!((n.tag, n.origin), (0, 2)),
            _ => panic!(),
        }
    }

    #[test]
    fn v1_and_event_zero_are_not_relayed() {
        let relay = NotifyRelay::new(8);
        let (_, w) = counter();
        let q = relay.add_session(2, w);
        relay.publish(0, 0, &[0x01, 0x02, 0, 0]);
        relay.publish(0, 0, &[0x02, 0x00, 0, 0]);
        relay.publish(0, 0, &[0x02]);
        assert!(q.pop().is_none());
    }

    #[test]
    fn the_waker_runs_only_when_the_queue_becomes_non_empty() {
        let relay = NotifyRelay::new(8);
        let (c, w) = counter();
        let q = relay.add_session(2, w);
        relay.publish(0, 0, &packet(1));
        relay.publish(0, 0, &packet(2));
        assert_eq!(c.load(Ordering::SeqCst), 1);
        drain(&q);
        relay.resync_all(0, 1, &HashSet::new());
        assert_eq!(c.load(Ordering::SeqCst), 2);
    }

    /// Mac/Windows NotifyRelay tests: overflow drops the oldest, then one
    /// resync per device once the backlog drains.
    #[test]
    fn a_slow_session_loses_its_oldest_and_gets_a_resync_per_device() {
        let relay = NotifyRelay::new(4);
        let (_, w) = counter();
        let slow = relay.add_session(2, Arc::clone(&w));
        let fast = relay.add_session(3, w);
        for i in 0..5 {
            relay.publish(0, 0, &packet(i));
            drain(&fast);
        }
        relay.publish(1, 0, &packet(0));
        drain(&fast);
        assert_eq!(relay.pending_depth(2), 4);
        assert_eq!(relay.dropped_count(), 2);
        let items = drain(&slow);
        let seqs: Vec<_> = items.iter().filter_map(|i| match i {
            RelayItem::Notify(n) => Some((n.handle, n.packet[3])),
            _ => None,
        }).collect();
        assert_eq!(seqs, vec![(0, 2), (0, 3), (0, 4), (1, 0)]);
        let resyncs: Vec<_> = items.iter().filter_map(|i| match i {
            RelayItem::Resync(r) => Some((r.handle, r.reason)),
            _ => None,
        }).collect();
        assert_eq!(resyncs, vec![(0, 0)], "only device 0's were lost");
        assert!(matches!(items.last(), Some(RelayItem::Resync(_))), "the resync comes once the backlog drained");
        assert_eq!(relay.pending_depth(3), 0);
    }

    #[test]
    fn resync_all_skips_the_excluded_and_keeps_order() {
        let relay = NotifyRelay::new(8);
        let (_, w) = counter();
        let local = relay.add_session(1, Arc::clone(&w));
        let remote = relay.add_session(2, w);
        relay.publish(0, 0, &packet(1));
        relay.resync_all(0, 1, &HashSet::from([1]));
        let items = drain(&remote);
        assert!(matches!(items[0], RelayItem::Notify(_)));
        assert_eq!(items[1], RelayItem::Resync(ResyncFrame { handle: 0, reason: 1 }));
        assert_eq!(drain(&local).len(), 1);
    }

    #[test]
    fn a_removed_session_gets_nothing_more() {
        let relay = NotifyRelay::new(8);
        let (_, w) = counter();
        let q = relay.add_session(2, w);
        relay.publish(0, 0, &packet(1));
        relay.remove_session(2);
        assert!(q.is_closed());
        assert!(q.pop().is_none());
        relay.publish(0, 0, &packet(2));
        assert_eq!(relay.session_count(), 0);
    }

    #[test]
    fn tags_wrap() {
        let relay = NotifyRelay::new(2);
        let (_, w) = counter();
        let q = relay.add_session(2, w);
        q.state.lock().unwrap().next_tag = u16::MAX;
        relay.publish(0, 0, &packet(1));
        relay.publish(0, 0, &packet(2));
        let tags: Vec<_> = drain(&q).into_iter().map(|i| match i {
            RelayItem::Notify(n) => n.tag,
            _ => panic!(),
        }).collect();
        assert_eq!(tags, vec![u16::MAX, 0]);
    }
}
