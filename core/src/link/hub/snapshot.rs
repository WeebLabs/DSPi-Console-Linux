//! The last known `STORE.ALL_PARAMS` blob of the attached board (spec 7.6),
//! kept current from `PARAM_CHANGED` notifications so `device.snapshot` is
//! usually served without touching the device.
//!
//! Port of the Windows `SnapshotCache`: a read started before a change
//! replays the changes it missed (a patch log) instead of being thrown away,
//! and an invalidation (a bulk change, a lost notification) makes every read
//! started before it unusable. The macOS cache drops a read overlapped by
//! any change; the epoch here (`generation`) serves the same check.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use super::clock::Clock;

/// v2 `PARAM_CHANGED`: 12-byte header, then `size` bytes for `offset`.
const PARAM_HEADER_LEN: usize = 12;
const NOTIFY_VERSION: u8 = 0x02;
const EVENT_PARAM_CHANGED: u8 = 0x02;
const PATCH_LOG_LIMIT: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSnapshot {
    pub wire_version: u8,
    pub bulk: Vec<u8>,
    /// The last status read, when the hub has one.
    pub status: Option<Vec<u8>>,
    pub updated_at: SystemTime,
    pub age: Duration,
}

/// Taken before a bulk read; [`SnapshotCache::set_bulk`] uses it to replay
/// what changed during the read, or to refuse a read overtaken by an
/// invalidation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadToken {
    invalidations: u64,
    patch_seq: u64,
}

struct Patch {
    seq: u64,
    offset: usize,
    value: Vec<u8>,
}

struct State {
    bulk: Option<Vec<u8>>,
    status: Option<Vec<u8>>,
    updated_at: SystemTime,
    updated_mono: Option<Instant>,
    generation: u64,
    invalidations: u64,
    patches: Vec<Patch>,
    patch_seq: u64,
}

pub struct SnapshotCache {
    state: Mutex<State>,
    clock: Arc<dyn Clock>,
}

impl SnapshotCache {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        SnapshotCache {
            state: Mutex::new(State {
                bulk: None,
                status: None,
                updated_at: SystemTime::UNIX_EPOCH,
                updated_mono: None,
                generation: 0,
                invalidations: 0,
                patches: Vec::new(),
                patch_seq: 0,
            }),
            clock,
        }
    }

    /// Bumps on every change to the cache (the macOS epoch).
    pub fn generation(&self) -> u64 {
        self.state.lock().unwrap().generation
    }

    pub fn has_bulk(&self) -> bool {
        self.state.lock().unwrap().bulk.is_some()
    }

    pub fn begin_read(&self) -> ReadToken {
        let st = self.state.lock().unwrap();
        ReadToken { invalidations: st.invalidations, patch_seq: st.patch_seq }
    }

    /// Stores a blob read since `token`, with the changes that arrived during
    /// the read applied. Refused if the cache was invalidated meanwhile, if
    /// the patch log no longer reaches back to the read, or if a patch does
    /// not fit (the layout changed).
    pub fn set_bulk(&self, bulk: &[u8], token: ReadToken) -> bool {
        let mut st = self.state.lock().unwrap();
        if bulk.is_empty() || token.invalidations != st.invalidations {
            return false;
        }
        let since: Vec<&Patch> = st.patches.iter().filter(|p| p.seq > token.patch_seq).collect();
        if st.patch_seq > token.patch_seq && since.first().is_none_or(|p| p.seq != token.patch_seq + 1) {
            return false;
        }
        let mut blob = bulk.to_vec();
        for p in since {
            if p.offset + p.value.len() > blob.len() {
                return false;
            }
            blob[p.offset..p.offset + p.value.len()].copy_from_slice(&p.value);
        }
        st.bulk = Some(blob);
        st.updated_at = self.clock.wall();
        st.updated_mono = Some(self.clock.now());
        st.generation += 1;
        true
    }

    /// Stores a blob only if nothing changed since `generation` was read
    /// (the macOS `setBulk(ifEpoch:)`).
    pub fn set_bulk_if_generation(&self, bulk: &[u8], generation: u64) -> bool {
        let mut st = self.state.lock().unwrap();
        if bulk.is_empty() || st.generation != generation {
            return false;
        }
        st.bulk = Some(bulk.to_vec());
        st.updated_at = self.clock.wall();
        st.updated_mono = Some(self.clock.now());
        st.generation += 1;
        true
    }

    pub fn set_status(&self, status: Option<&[u8]>) {
        self.state.lock().unwrap().status = status.map(<[u8]>::to_vec);
    }

    /// Forgets the blob; the next snapshot reads it again.
    pub fn invalidate(&self) {
        let mut st = self.state.lock().unwrap();
        st.generation += 1;
        Self::invalidate_locked(&mut st);
    }

    fn invalidate_locked(st: &mut State) {
        st.bulk = None;
        st.updated_at = SystemTime::UNIX_EPOCH;
        st.updated_mono = None;
        st.invalidations += 1;
        st.patches.clear();
    }

    /// Applies one v2 `PARAM_CHANGED` packet; true when the blob changed.
    /// A packet that cannot be applied (truncated, or out of the blob's
    /// range) invalidates. Logged even with no blob, so a read in flight
    /// replays it.
    pub fn apply_param_change(&self, packet: &[u8]) -> bool {
        if packet.len() < 2 || packet[0] != NOTIFY_VERSION || packet[1] != EVENT_PARAM_CHANGED {
            return false;
        }
        let mut st = self.state.lock().unwrap();
        st.generation += 1;
        if packet.len() < PARAM_HEADER_LEN {
            Self::invalidate_locked(&mut st);
            return false;
        }
        let offset = u16::from_le_bytes([packet[4], packet[5]]) as usize;
        let size = u16::from_le_bytes([packet[6], packet[7]]) as usize;
        if size == 0 {
            return false;
        }
        if packet.len() < PARAM_HEADER_LEN + size {
            Self::invalidate_locked(&mut st);
            return false;
        }
        let value = packet[PARAM_HEADER_LEN..PARAM_HEADER_LEN + size].to_vec();
        st.patch_seq += 1;
        let seq = st.patch_seq;
        st.patches.push(Patch { seq, offset, value: value.clone() });
        if st.patches.len() > PATCH_LOG_LIMIT {
            st.patches.remove(0);
        }
        let Some(bulk) = st.bulk.as_mut() else { return false };
        if offset + size > bulk.len() {
            Self::invalidate_locked(&mut st);
            return false;
        }
        bulk[offset..offset + size].copy_from_slice(&value);
        st.updated_at = self.clock.wall();
        st.updated_mono = Some(self.clock.now());
        true
    }

    pub fn snapshot(&self) -> Option<DeviceSnapshot> {
        let st = self.state.lock().unwrap();
        let bulk = st.bulk.clone()?;
        let age = st.updated_mono.map(|t| self.clock.now().saturating_duration_since(t)).unwrap_or_default();
        Some(DeviceSnapshot { wire_version: bulk[0], bulk, status: st.status.clone(), updated_at: st.updated_at, age })
    }
}

/// A v2 `PARAM_CHANGED` packet (tests and the fake device).
#[cfg(test)]
pub fn param_changed(seq: u8, offset: u16, value: &[u8], source: u8) -> Vec<u8> {
    let mut p = vec![0u8; PARAM_HEADER_LEN];
    p[0] = NOTIFY_VERSION;
    p[1] = EVENT_PARAM_CHANGED;
    p[3] = seq;
    p[4..6].copy_from_slice(&offset.to_le_bytes());
    p[6..8].copy_from_slice(&(value.len() as u16).to_le_bytes());
    p[8] = source;
    p.extend_from_slice(value);
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::hub::clock::ManualClock;

    fn cache() -> (Arc<ManualClock>, SnapshotCache) {
        let c = Arc::new(ManualClock::new());
        (c.clone(), SnapshotCache::new(c))
    }

    fn blob() -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[0] = 32;
        b
    }

    #[test]
    fn empty_until_set() {
        let (_c, s) = cache();
        assert!(s.snapshot().is_none());
        assert!(!s.set_bulk(&[], s.begin_read()));
        assert!(s.set_bulk(&blob(), s.begin_read()));
        let snap = s.snapshot().unwrap();
        assert_eq!(snap.wire_version, 32);
        assert_eq!(snap.bulk.len(), 64);
        assert_eq!(snap.status, None);
    }

    #[test]
    fn param_changes_patch_the_blob_and_age_resets() {
        let (c, s) = cache();
        s.set_bulk(&blob(), s.begin_read());
        c.advance(Duration::from_secs(3));
        assert_eq!(s.snapshot().unwrap().age, Duration::from_secs(3));
        assert!(s.apply_param_change(&param_changed(1, 20, &[1, 2, 3, 4], 0)));
        let snap = s.snapshot().unwrap();
        assert_eq!(&snap.bulk[20..24], &[1, 2, 3, 4]);
        assert_eq!(snap.age, Duration::ZERO);
    }

    #[test]
    fn bad_packets_invalidate_and_others_are_ignored() {
        let (_c, s) = cache();
        s.set_bulk(&blob(), s.begin_read());
        assert!(!s.apply_param_change(&[0x02, 0x03, 0, 0]), "not a param change");
        assert!(s.has_bulk());
        assert!(!s.apply_param_change(&param_changed(1, 0, &[], 0)), "size 0 is ignored");
        assert!(s.has_bulk());
        assert!(!s.apply_param_change(&param_changed(1, 62, &[1, 2, 3, 4], 0)), "out of range");
        assert!(!s.has_bulk());
        s.set_bulk(&blob(), s.begin_read());
        let mut truncated = param_changed(1, 0, &[1, 2, 3, 4], 0);
        truncated.truncate(14);
        assert!(!s.apply_param_change(&truncated));
        assert!(!s.has_bulk());
        s.set_bulk(&blob(), s.begin_read());
        assert!(!s.apply_param_change(&[0x02, 0x02, 0, 0, 0]));
        assert!(!s.has_bulk());
    }

    /// Windows SnapshotCacheTests: a change during a read is replayed onto it.
    #[test]
    fn a_change_during_a_read_is_replayed() {
        let (_c, s) = cache();
        let token = s.begin_read();
        s.apply_param_change(&param_changed(1, 8, &[9, 9], 0));
        assert!(s.set_bulk(&blob(), token));
        assert_eq!(&s.snapshot().unwrap().bulk[8..10], &[9, 9]);
    }

    #[test]
    fn an_invalidation_during_a_read_refuses_it() {
        let (_c, s) = cache();
        let token = s.begin_read();
        s.invalidate();
        assert!(!s.set_bulk(&blob(), token));
        assert!(s.snapshot().is_none());
    }

    #[test]
    fn a_patch_log_that_no_longer_reaches_the_read_refuses_it() {
        let (_c, s) = cache();
        let token = s.begin_read();
        for i in 0..(PATCH_LOG_LIMIT + 1) {
            s.apply_param_change(&param_changed(i as u8, 8, &[1], 0));
        }
        assert!(!s.set_bulk(&blob(), token));
    }

    #[test]
    fn a_patch_that_does_not_fit_the_read_refuses_it() {
        let (_c, s) = cache();
        let token = s.begin_read();
        s.apply_param_change(&param_changed(1, 100, &[1], 0));
        assert!(!s.set_bulk(&blob(), token));
    }

    #[test]
    fn generation_gates_the_mac_style_set() {
        let (_c, s) = cache();
        let g = s.generation();
        s.apply_param_change(&param_changed(1, 8, &[1], 0));
        assert!(!s.set_bulk_if_generation(&blob(), g));
        let g = s.generation();
        assert!(s.set_bulk_if_generation(&blob(), g));
        s.set_status(Some(&[1, 2]));
        assert_eq!(s.snapshot().unwrap().status, Some(vec![1, 2]));
    }
}
