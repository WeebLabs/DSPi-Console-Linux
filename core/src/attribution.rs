//! Who wrote what, so the notification a write causes can name the session
//! it came from (DSPi Link spec 8.3, macOS `CommandRouter` writer queue).
//!
//! The firmware tags a notification only with a source (HOST_SET, BULK_SET,
//! ...), never with which host session wrote. A link that several sessions
//! write through (the USB board this Console shares through its hub: the
//! local UI and every remote client) records each SET just before it goes to
//! the board, in the order they reach it, and gives each host-sourced
//! notification to the oldest writer still within the window.
//!
//! Shared by the hub's router (a device that does not attribute itself) and
//! the USB transport (which records under its device lock, so the queue's
//! order is the order the board ran the writes in).

use std::time::{Duration, Instant};

use crate::transport::SessionId;

/// The queue holds at most this many writers.
pub const MAX_WRITERS: usize = 64;

/// A host-sourced notification is attributed to a write this recent.
pub const ATTRIBUTION_WINDOW: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug)]
struct WriterEntry {
    token: u64,
    session: SessionId,
    command: u16,
    /// The parameter a write targets: a paged command addresses it in wValue.
    param: u32,
    at: Instant,
}

/// One recorded write, to give back if the write failed.
#[derive(Clone, Copy, Debug)]
pub struct WriterToken {
    token: u64,
    /// The entry a repeat merged into, as it was before.
    previous: Option<WriterEntry>,
}

/// The writer queue of one device.
#[derive(Default, Debug)]
pub struct WriterFifo {
    writers: Vec<WriterEntry>,
    /// The writer the last attribution went to: a merged repeat's extra
    /// notify (the firmware coalesced two writes into two notifies, or one
    /// write notified twice) still belongs to it within the window.
    last_consumed: Option<WriterEntry>,
    next_token: u64,
}

impl WriterFifo {
    /// Records a write about to go to the device. A repeat of one parameter
    /// by one session is one entry, merged where it sits, as the firmware
    /// coalesces into an unsent slot.
    pub fn record(&mut self, session: SessionId, command: u16, param: u32, now: Instant) -> WriterToken {
        if let Some(i) = self.writers.iter().rposition(|w| w.session == session && w.command == command && w.param == param) {
            let previous = Some(self.writers[i]);
            self.writers[i].at = now;
            return WriterToken { token: self.writers[i].token, previous };
        }
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);
        self.writers.push(WriterEntry { token, session, command, param, at: now });
        if self.writers.len() > MAX_WRITERS {
            self.writers.remove(0);
        }
        WriterToken { token, previous: None }
    }

    /// A failed write gives back only its own attribution: a failed repeat
    /// restores the earlier entry and its expiry. One already consumed by its
    /// notification stays consumed.
    pub fn rollback(&mut self, t: WriterToken) {
        if let Some(i) = self.writers.iter().position(|w| w.token == t.token) {
            match t.previous {
                Some(p) => self.writers[i] = p,
                None => {
                    self.writers.remove(i);
                }
            }
        }
    }

    /// The oldest writer within `window`, consumed, for one host-sourced
    /// notification. With none left, the writer the previous notification
    /// went to while its write is still within the window (the Windows
    /// Console's `_lastConsumed`); else 0.
    pub fn consume(&mut self, now: Instant, window: Duration) -> SessionId {
        self.writers.retain(|w| now.saturating_duration_since(w.at) <= window);
        if self.writers.is_empty() {
            return match self.last_consumed {
                Some(last) if now.saturating_duration_since(last.at) <= window => last.session,
                _ => 0,
            };
        }
        let first = self.writers.remove(0);
        self.last_consumed = Some(first);
        first.session
    }

    /// Writers waiting to be consumed (diagnostics and tests).
    pub fn pending(&self) -> Vec<(SessionId, u16, u32)> {
        self.writers.iter().map(|w| (w.session, w.command, w.param)).collect()
    }

    /// Forget everything (a new connection).
    pub fn clear(&mut self) {
        self.writers.clear();
        self.last_consumed = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: Duration = ATTRIBUTION_WINDOW;

    #[test]
    fn oldest_writer_first_then_the_last_one_while_recent() {
        let t0 = Instant::now();
        let mut f = WriterFifo::default();
        f.record(1, 0x100, 0, t0);
        f.record(2, 0x101, 0, t0);
        assert_eq!(f.consume(t0, W), 1);
        assert_eq!(f.consume(t0, W), 2);
        assert_eq!(f.consume(t0, W), 2, "an extra notify goes to the last writer");
        assert_eq!(f.consume(t0 + W + Duration::from_millis(1), W), 0, "not after the window");
    }

    #[test]
    fn a_repeat_merges_and_a_failure_restores() {
        let t0 = Instant::now();
        let mut f = WriterFifo::default();
        f.record(1, 0x100, 3, t0);
        f.record(2, 0x200, 0, t0);
        let t = f.record(1, 0x100, 3, t0 + Duration::from_millis(10));
        assert_eq!(f.pending(), vec![(1, 0x100, 3), (2, 0x200, 0)], "merged where it sits");
        f.rollback(t);
        assert_eq!(f.pending().len(), 2, "a failed repeat keeps the earlier write");
        let t = f.record(3, 0x300, 0, t0);
        f.rollback(t);
        assert_eq!(f.pending().len(), 2, "a failed first write leaves nothing");
    }

    #[test]
    fn the_queue_is_capped() {
        let t0 = Instant::now();
        let mut f = WriterFifo::default();
        for i in 0..(MAX_WRITERS as u32 + 5) {
            f.record(1, 0x100, i, t0);
        }
        assert_eq!(f.pending().len(), MAX_WRITERS);
        assert_eq!(f.pending()[0].2, 5, "the oldest went first");
    }
}
