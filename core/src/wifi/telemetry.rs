//! The telemetry push subscription that serves display reads over Wi-Fi
//! (macOS `WiFiTelemetry.swift`, Windows `WifiTelemetry.cs`).
//!
//! Display reads (meters, analyser bands, limiter and sub-harmonic meters,
//! upmix, system and signal-generator status) say what they want by asking;
//! the subscription follows that demand. While it is live, the device pushes
//! those sections every 60 ms and the reads are answered from the cache,
//! with no round trip. Anything else, or a stale cache, goes to the
//! disposable lane as before.
//!
//! The state machine is sans-IO: [`Telemetry::evaluate`] says which request
//! to make next and the `on_*` methods take the answers, so the tests drive
//! it in virtual time. [`super::transport`] runs it on a 250 ms tick.

use std::collections::HashMap;
use std::time::Duration;

use super::engine::Tuning;
use super::wire::{TelemetryPacket, TelemetrySection};
use crate::registry::vc;
use crate::transport::VcStatus;

/// Section ids and the GET each one carries (`CW_TS_*`).
pub(crate) const SECTIONS: [(u8, u16); 8] = [
    (1, 0x0910), // MEAS.LEVELS
    (2, 0x0923), // MEAS.RTA_BANDS, one per channel, wValue = channel
    (3, 0x0925), // MEAS.RTA_STATUS
    (4, 0x0718), // DYN.LIMITER_METERS
    (5, 0x082F), // FX.SUBHARM_METER
    (6, 0x0881), // FX.UPMIX_STATUS
    (7, 0x0140), // SYS.SYSTEM_STATUS
    (8, 0x0941), // MEAS.SIGGEN_STATUS
];
/// Sections sent every slow_div-th refresh.
pub(crate) const SLOW: u16 = 1 << 3 | 1 << 7 | 1 << 8;
const RTA_BANDS: u8 = 2;
const RTA_STATUS: u8 = 3;

pub fn section_of(id: u16) -> Option<u8> {
    SECTIONS.iter().find(|(_, c)| *c == id).map(|(s, _)| *s)
}

pub fn command_of(section: u8) -> Option<u16> {
    SECTIONS.iter().find(|(s, _)| *s == section).map(|(_, c)| *c)
}

/// One subscription (RADIO.TELEMETRY SET).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subscription {
    pub interval_ms: u16,
    pub mask: u16,
    pub rta_mask: u16,
    pub slow_mask: u16,
    pub slow_div: u8,
}

impl Subscription {
    pub fn encode(&self) -> Vec<u8> {
        let mut p = Vec::with_capacity(10);
        for v in [self.interval_ms, self.mask, self.rta_mask, self.slow_mask] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        p.extend_from_slice(&[self.slow_div, 0]);
        p
    }

    pub fn unsubscribe() -> Vec<u8> {
        vec![0; 10]
    }
}

/// RADIO.TELEMETRY GET, as far as the consumer needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceState {
    pub subscribed: bool,
    pub part_two_owed: bool,
    pub end_reason: u8,
    pub interval_ms: u16,
    pub epoch: u8,
    /// The sequence number of the next push.
    pub next_seq: u16,
}

impl DeviceState {
    pub fn decode(b: &[u8]) -> Option<DeviceState> {
        if b.len() < 14 {
            return None;
        }
        Some(DeviceState {
            subscribed: b[0] & 1 != 0,
            part_two_owed: b[0] & 2 != 0,
            end_reason: b[1],
            interval_ms: u16::from_le_bytes([b[2], b[3]]),
            epoch: b[11],
            next_seq: u16::from_le_bytes([b[12], b[13]]),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    Unknown,
    Supported,
    /// This connection's firmware has no telemetry: polls only.
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Epoch {
    None,
    /// A subscribe is out: pushes from an older subscription are not ours.
    AwaitingReply,
    /// Subscribed but the state read failed: the first push names it.
    AwaitingFirst,
    Known(u8),
}

/// Wrap-aware push sequence check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sequencer {
    next: Option<u16>,
}

impl Sequencer {
    /// True for a push at or after the next expected one (in the half of the
    /// sequence space ahead); false for a duplicate or a late one.
    pub fn accept(&mut self, seq: u16) -> bool {
        match self.next {
            Some(n) if seq.wrapping_sub(n) >= 0x8000 => false,
            _ => {
                self.next = Some(seq.wrapping_add(1));
                true
            }
        }
    }

    /// The device's next seq is behind the last one taken: it started over.
    /// Equal is not: that push may have come between the read and now.
    pub fn restarted(&self, device_next: u16) -> bool {
        self.next.is_some_and(|n| device_next.wrapping_sub(n.wrapping_sub(1)) >= 0x8000)
    }

    pub fn reset(&mut self) {
        self.next = None;
    }
}

/// What to send next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// SYS.PAGE_COMMANDS for the RADIO page: does this build have TELEMETRY?
    ReadSupport,
    Subscribe(Subscription),
    Unsubscribe,
    /// RADIO.TELEMETRY GET after a subscribe, for the epoch and sequence.
    ReadState,
}

impl Step {
    /// The request: (command id, wValue, SET payload or None for a GET, GET length).
    pub fn request(&self) -> (u16, u16, Option<Vec<u8>>, u16) {
        match self {
            Step::ReadSupport => (vc::SYS::PAGE_COMMANDS.id, vc::RADIO::TELEMETRY.page() as u16, None, 64),
            Step::Subscribe(s) => (vc::RADIO::TELEMETRY.id, 0, Some(s.encode()), 0),
            Step::Unsubscribe => (vc::RADIO::TELEMETRY.id, 0, Some(Subscription::unsubscribe()), 0),
            Step::ReadState => (vc::RADIO::TELEMETRY.id, 0, None, 24),
        }
    }
}

#[derive(Debug, Clone)]
struct Demand {
    last: Duration,
    window: Duration,
}

#[derive(Debug, Clone)]
struct Entry {
    data: Vec<u8>,
    at: Duration,
    slow: bool,
}

/// Counters for the status JSON and the tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TelemetryStats {
    pub pushes: u32,
    pub other_epoch: u32,
    pub out_of_order: u32,
    pub served: u32,
    pub subscribes: u32,
    pub stalls: u32,
}

pub struct Telemetry {
    tuning: Tuning,
    generation: u64,
    support: Support,
    demand: HashMap<(u16, u16), Demand>,
    cache: HashMap<(u16, u16), Entry>,
    active: Option<Subscription>,
    epoch: Epoch,
    seq: Sequencer,
    state_due: bool,
    busy: bool,
    last_push: Option<Duration>,
    subscribed_at: Option<Duration>,
    last_set: Option<Duration>,
    retry_at: Option<Duration>,
    backoff: usize,
    /// Part 0 of the refresh in progress: its seq and sections.
    part0: Option<(u16, Vec<u8>)>,
    pub stats: TelemetryStats,
}

impl Telemetry {
    pub fn new(tuning: Tuning) -> Telemetry {
        Telemetry {
            tuning,
            generation: 0,
            support: Support::Unknown,
            demand: HashMap::new(),
            cache: HashMap::new(),
            active: None,
            epoch: Epoch::None,
            seq: Sequencer::default(),
            state_due: false,
            busy: false,
            last_push: None,
            subscribed_at: None,
            last_set: None,
            retry_at: None,
            backoff: 0,
            part0: None,
            stats: TelemetryStats::default(),
        }
    }

    pub fn support(&self) -> Support {
        self.support
    }

    pub fn active(&self) -> Option<Subscription> {
        self.active
    }

    /// Subscribed, and a push heard lately (BLE pushes slower, so waits longer).
    pub fn is_live(&self, now: Duration) -> bool {
        self.active.is_some()
            && matches!(self.epoch, Epoch::Known(_))
            && self.last_push.is_some_and(|t| now.saturating_sub(t) < self.tuning.telemetry_stall_after)
    }

    /// A display read of `id`/`w_value` was asked for. False when telemetry
    /// does not carry it.
    pub fn note_demand(&mut self, now: Duration, id: u16, w_value: u16) -> bool {
        let Some(section) = section_of(id) else { return false };
        if section == RTA_BANDS && w_value >= 16 {
            return false;
        }
        let key = (id, if section == RTA_BANDS { w_value } else { 0 });
        let d = self.demand.entry(key).or_insert(Demand { last: now, window: Duration::from_secs(1) });
        let period = now.saturating_sub(d.last);
        if !period.is_zero() {
            d.window = (period * 3).clamp(Duration::from_secs(1), Duration::from_secs(10));
        }
        d.last = now;
        true
    }

    /// The pushed reply to a display read, when the subscription is live and
    /// the entry fresh enough.
    pub fn cached(&mut self, now: Duration, holding: bool, id: u16, w_value: u16) -> Option<Vec<u8>> {
        if !holding || !self.is_live(now) {
            return None;
        }
        let section = section_of(id)?;
        let key = (id, if section == RTA_BANDS { w_value } else { 0 });
        let e = self.cache.get(&key)?;
        let slow = self.tuning.telemetry_interval * self.tuning.telemetry_slow_divider as u32;
        let max_age = self.tuning.telemetry_stall_after + if e.slow { slow } else { Duration::ZERO };
        if now.saturating_sub(e.at) > max_age {
            return None;
        }
        self.stats.served += 1;
        Some(e.data.clone())
    }

    fn forget_subscription(&mut self) {
        self.active = None;
        self.epoch = Epoch::None;
        self.seq.reset();
        self.cache.clear();
        self.state_due = false;
        self.last_push = None;
        self.subscribed_at = None;
        self.last_set = None;
        self.part0 = None;
    }

    /// A HELLO claimed control afresh: the device ended any subscription.
    pub fn on_claim(&mut self) {
        self.forget_subscription();
        self.retry_at = None;
        self.backoff = 0;
    }

    fn wanted(&self) -> Option<Subscription> {
        let (mut mask, mut rta) = (0u16, 0u16);
        for (id, wv) in self.demand.keys() {
            if let Some(s) = section_of(*id) {
                mask |= 1 << s;
                if s == RTA_BANDS {
                    rta |= 1 << wv;
                }
            }
        }
        if mask == 0 {
            return None;
        }
        let slow_mask = mask & SLOW;
        Some(Subscription {
            interval_ms: self.tuning.telemetry_interval.as_millis() as u16,
            mask,
            rta_mask: rta,
            slow_mask,
            slow_div: if slow_mask != 0 { self.tuning.telemetry_slow_divider } else { 1 },
        })
    }

    fn back_off(&mut self, now: Duration) {
        let b = &self.tuning.telemetry_backoff;
        let wait = b.get(self.backoff).or(b.last()).copied().unwrap_or(Duration::from_secs(1));
        self.retry_at = Some(now + wait);
        self.backoff = (self.backoff + 1).min(b.len().saturating_sub(1));
    }

    /// The next request to make, if any. The caller makes it and passes the
    /// outcome to [`Telemetry::on_result`]; nothing more is asked meanwhile.
    pub fn evaluate(&mut self, now: Duration, holding: bool, generation: u64) -> Option<Step> {
        if generation != self.generation {
            // A new connection: nothing about the last one holds (what the
            // display asks for does).
            let demand = std::mem::take(&mut self.demand);
            *self = Telemetry::new(self.tuning.clone());
            self.demand = demand;
            self.generation = generation;
        }
        if !self.tuning.telemetry_enabled {
            return None;
        }
        self.demand.retain(|_, d| now.saturating_sub(d.last) <= d.window);
        if !holding {
            self.forget_subscription();
            return None;
        }
        if self.busy || self.support == Support::Unsupported || self.retry_at.is_some_and(|t| now < t) {
            return None;
        }
        let step = match self.wanted() {
            None => self.active.is_some().then_some(Step::Unsubscribe),
            Some(_) if self.support == Support::Unknown => Some(Step::ReadSupport),
            Some(_) if self.state_due => Some(Step::ReadState),
            Some(w) if self.active != Some(w) => Some(Step::Subscribe(w)),
            Some(w) => {
                let heard = self.last_push.max(self.subscribed_at).unwrap_or(now);
                if now.saturating_sub(heard) >= self.tuning.telemetry_stall_after {
                    // Subscribed, but nothing comes: try again after a while.
                    self.stats.stalls += 1;
                    self.forget_subscription();
                    self.back_off(now);
                    None
                } else if self.last_set.is_some_and(|t| now.saturating_sub(t) >= self.tuning.telemetry_keepalive) {
                    Some(Step::Subscribe(w))
                } else {
                    None
                }
            }
        };
        if let Some(Step::Subscribe(_)) = step {
            if !matches!(self.epoch, Epoch::Known(_)) || self.active.is_none() {
                self.epoch = Epoch::AwaitingReply;
            }
            self.stats.subscribes += 1;
        }
        self.busy = step.is_some();
        step
    }

    /// The outcome of `step`: the raw status byte and payload, or why none came.
    pub fn on_result(&mut self, now: Duration, step: &Step, outcome: Result<(VcStatus, Vec<u8>), VcStatus>) {
        self.busy = false;
        let status = match &outcome {
            Ok((s, _)) => *s,
            Err(s) => *s,
        };
        let refused_for_good = matches!(
            status,
            VcStatus::VcUnknown | VcStatus::VcDirection | VcStatus::VcAddress | VcStatus::VcBlocked | VcStatus::Unsupported
        );
        match step {
            Step::ReadSupport => match outcome {
                Ok((VcStatus::Ok, map)) if map.len() >= 64 => {
                    let n = vc::RADIO::TELEMETRY.number() as usize;
                    let set = map[32 + (n >> 3)] & (1 << (n & 7)) != 0;
                    self.support = if set { Support::Supported } else { Support::Unsupported };
                }
                _ if matches!(status, VcStatus::VcAddress | VcStatus::VcUnknown) => self.support = Support::Unsupported,
                _ => self.back_off(now),
            },
            Step::Subscribe(s) => match status {
                VcStatus::Ok => {
                    let fresh = self.active.is_none();
                    self.active = Some(*s);
                    self.last_set = Some(now);
                    if fresh {
                        self.subscribed_at = Some(now);
                    }
                    self.state_due = true;
                }
                _ if refused_for_good => {
                    self.support = Support::Unsupported;
                    self.forget_subscription();
                }
                _ => {
                    // Lost or refused for now: nothing is known to be on the device.
                    self.forget_subscription();
                    self.back_off(now);
                }
            },
            Step::Unsubscribe => {
                if status == VcStatus::Ok {
                    self.forget_subscription();
                } else if refused_for_good {
                    self.support = Support::Unsupported;
                    self.forget_subscription();
                } else {
                    self.back_off(now);
                }
            }
            Step::ReadState => {
                self.state_due = false;
                match outcome {
                    Ok((VcStatus::Ok, bytes)) => match DeviceState::decode(&bytes) {
                        Some(st) if !st.subscribed => self.forget_subscription(),
                        Some(st) => {
                            let same = self.epoch == Epoch::Known(st.epoch);
                            if !same || self.seq.restarted(st.next_seq) {
                                self.epoch = Epoch::Known(st.epoch);
                                self.seq.reset();
                                self.cache.clear();
                                self.part0 = None;
                            }
                        }
                        None => self.epoch = Epoch::AwaitingFirst,
                    },
                    _ => {
                        if self.epoch != Epoch::None {
                            self.epoch = Epoch::AwaitingFirst;
                        }
                    }
                }
            }
        }
    }

    /// A telemetry datagram (already checked: holding, no access problem).
    pub fn on_push(&mut self, now: Duration, p: &TelemetryPacket) {
        match self.epoch {
            Epoch::Known(e) if e == p.epoch => {}
            Epoch::AwaitingFirst if self.active.is_some() => {
                self.epoch = Epoch::Known(p.epoch);
                self.seq.reset();
            }
            _ => {
                self.stats.other_epoch += 1;
                return;
            }
        }
        if !self.seq.accept(p.seq) {
            self.stats.out_of_order += 1;
            return;
        }
        self.stats.pushes += 1;
        self.last_push = Some(now);
        self.backoff = 0;
        self.retry_at = None;
        let ids: Vec<u8> = p.sections.iter().map(|s| s.id).collect();
        let complete = if p.part == 0 {
            self.part0 = Some((p.seq, ids.clone()));
            p.part_count <= 1
        } else {
            // Part 1 belongs to the refresh whose part 0 came just before.
            match self.part0.take() {
                Some((s, mut first)) if s == p.seq.wrapping_sub(1) => {
                    first.extend(ids.iter());
                    self.part0 = Some((p.seq, first));
                    true
                }
                _ => {
                    self.store(now, &p.sections);
                    return;
                }
            }
        };
        self.store(now, &p.sections);
        if complete {
            if let Some((_, all)) = self.part0.take() {
                // An idle analyser: status, no bands. The old bands are stale.
                if all.contains(&RTA_STATUS) && !all.contains(&RTA_BANDS) {
                    self.cache.retain(|(id, _), _| *id != vc::MEAS::RTA_BANDS.id);
                }
            }
        }
    }

    fn store(&mut self, now: Duration, sections: &[TelemetrySection]) {
        for s in sections {
            let Some(id) = command_of(s.id) else { continue };
            let wv = if s.id == RTA_BANDS { s.payload.get(1).copied().unwrap_or(0) as u16 } else { 0 };
            self.cache.insert((id, wv), Entry { data: s.payload.clone(), at: now, slow: SLOW & (1 << s.id) != 0 });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn levels() -> u16 {
        vc::MEAS::LEVELS.id
    }

    fn push(seq: u16, epoch: u8, sections: &[(u8, Vec<u8>)]) -> TelemetryPacket {
        TelemetryPacket {
            seq,
            device_time_us: 0,
            part: 0,
            part_count: 1,
            epoch,
            sections: sections.iter().map(|(id, p)| TelemetrySection { id: *id, payload: p.clone() }).collect(),
        }
    }

    fn state(epoch: u8, next: u16) -> Vec<u8> {
        let mut b = vec![0u8; 24];
        b[0] = 1;
        b[2] = 60;
        b[11] = epoch;
        b[12..14].copy_from_slice(&next.to_le_bytes());
        b
    }

    fn supported_map() -> Vec<u8> {
        let mut m = vec![0u8; 64];
        let n = vc::RADIO::TELEMETRY.number() as usize;
        m[32 + (n >> 3)] |= 1 << (n & 7);
        m
    }

    /// Demand LEVELS, learn support, subscribe, read state (epoch 5).
    fn live(t: &mut Telemetry, now: Duration) {
        t.note_demand(now, levels(), 0);
        assert_eq!(t.evaluate(now, true, 1), Some(Step::ReadSupport));
        t.on_result(now, &Step::ReadSupport, Ok((VcStatus::Ok, supported_map())));
        let s = t.evaluate(now, true, 1).unwrap();
        assert!(matches!(s, Step::Subscribe(Subscription { mask: 0b10, interval_ms: 60, .. })));
        t.on_result(now, &s, Ok((VcStatus::Ok, vec![])));
        assert_eq!(t.evaluate(now, true, 1), Some(Step::ReadState));
        t.on_result(now, &Step::ReadState, Ok((VcStatus::Ok, state(5, 0))));
    }

    #[test]
    fn subscribes_to_what_is_asked_for_and_serves_from_the_cache() {
        let mut t = Telemetry::new(Tuning::default());
        live(&mut t, ms(0));
        assert!(t.cached(ms(10), true, levels(), 0).is_none(), "nothing pushed yet");
        t.on_push(ms(60), &push(0, 5, &[(1, vec![9; 41])]));
        assert_eq!(t.cached(ms(70), true, levels(), 0), Some(vec![9; 41]));
        assert!(t.cached(ms(70), false, levels(), 0).is_none(), "only while holding");
        assert!(t.cached(ms(1200), true, levels(), 0).is_none(), "not live after a second without pushes");
    }

    #[test]
    fn subscription_layout() {
        let s = Subscription { interval_ms: 60, mask: 0x86, rta_mask: 3, slow_mask: 0x80, slow_div: 4 };
        assert_eq!(s.encode(), vec![60, 0, 0x86, 0, 3, 0, 0x80, 0, 4, 0]);
    }

    #[test]
    fn slow_sections_get_the_divider() {
        let mut t = Telemetry::new(Tuning::default());
        t.note_demand(ms(0), vc::SYS::SYSTEM_STATUS.id, 0);
        t.note_demand(ms(0), vc::MEAS::RTA_BANDS.id, 2);
        t.evaluate(ms(0), true, 1);
        t.on_result(ms(0), &Step::ReadSupport, Ok((VcStatus::Ok, supported_map())));
        let Some(Step::Subscribe(s)) = t.evaluate(ms(0), true, 1) else { panic!() };
        assert_eq!(s, Subscription { interval_ms: 60, mask: 1 << 7 | 1 << 2, rta_mask: 1 << 2, slow_mask: 1 << 7, slow_div: 4 });
    }

    #[test]
    fn no_telemetry_on_this_build_means_polls_only() {
        let mut t = Telemetry::new(Tuning::default());
        t.note_demand(ms(0), levels(), 0);
        t.evaluate(ms(0), true, 1);
        t.on_result(ms(0), &Step::ReadSupport, Ok((VcStatus::Ok, vec![0; 64])));
        assert_eq!(t.support(), Support::Unsupported);
        assert_eq!(t.evaluate(ms(300), true, 1), None);
        let mut t = Telemetry::new(Tuning::default());
        t.note_demand(ms(0), levels(), 0);
        t.evaluate(ms(0), true, 1);
        t.on_result(ms(0), &Step::ReadSupport, Err(VcStatus::VcAddress));
        assert_eq!(t.support(), Support::Unsupported);
    }

    #[test]
    fn refused_subscribe_is_unsupported_for_the_connection() {
        let mut t = Telemetry::new(Tuning::default());
        t.note_demand(ms(0), levels(), 0);
        t.evaluate(ms(0), true, 1);
        t.on_result(ms(0), &Step::ReadSupport, Ok((VcStatus::Ok, supported_map())));
        let s = t.evaluate(ms(0), true, 1).unwrap();
        t.on_result(ms(0), &s, Ok((VcStatus::VcBlocked, vec![])));
        assert_eq!(t.support(), Support::Unsupported);
        assert_eq!(t.evaluate(ms(10), true, 1), None);
        // A new connection asks again.
        t.note_demand(ms(20), levels(), 0);
        assert_eq!(t.evaluate(ms(20), true, 2), Some(Step::ReadSupport));
    }

    #[test]
    fn a_lost_subscribe_backs_off() {
        let mut t = Telemetry::new(Tuning::default());
        t.note_demand(ms(0), levels(), 0);
        t.evaluate(ms(0), true, 1);
        t.on_result(ms(0), &Step::ReadSupport, Ok((VcStatus::Ok, supported_map())));
        let s = t.evaluate(ms(0), true, 1).unwrap();
        t.on_result(ms(0), &s, Err(VcStatus::Timeout));
        assert_eq!(t.active(), None);
        t.note_demand(ms(400), levels(), 0);
        assert_eq!(t.evaluate(ms(400), true, 1), None, "inside the 0.5 s back-off");
        t.note_demand(ms(600), levels(), 0);
        assert!(matches!(t.evaluate(ms(600), true, 1), Some(Step::Subscribe(_))));
    }

    #[test]
    fn a_stalled_subscription_backs_off_progressively() {
        let mut t = Telemetry::new(Tuning::default());
        live(&mut t, ms(0));
        let mut now = ms(0);
        let mut waits = Vec::new();
        for _ in 0..4 {
            // Keep asking; nothing is pushed.
            let start = now;
            loop {
                now += ms(250);
                t.note_demand(now, levels(), 0);
                match t.evaluate(now, true, 1) {
                    Some(Step::Subscribe(s)) => {
                        t.on_result(now, &Step::Subscribe(s), Ok((VcStatus::Ok, vec![])));
                        let st = t.evaluate(now, true, 1).unwrap();
                        t.on_result(now, &st, Ok((VcStatus::Ok, state(5, 0))));
                        waits.push(now - start);
                        break;
                    }
                    _ => assert!(now < ms(200_000)),
                }
            }
        }
        assert!(t.stats.stalls >= 3);
        assert!(waits.windows(2).all(|w| w[1] >= w[0]), "{waits:?}");
    }

    #[test]
    fn keepalive_set_every_three_seconds_while_pushes_flow() {
        let mut t = Telemetry::new(Tuning::default());
        live(&mut t, ms(0));
        let mut sets = 0;
        let mut seq = 0;
        for i in 1..=40u64 {
            let now = ms(i * 250);
            t.note_demand(now, levels(), 0);
            t.on_push(now, &push(seq, 5, &[(1, vec![1])]));
            seq += 1;
            if let Some(s) = t.evaluate(now, true, 1) {
                assert!(matches!(s, Step::Subscribe(_)), "{s:?}");
                sets += 1;
                t.on_result(now, &s, Ok((VcStatus::Ok, vec![])));
                let st = t.evaluate(now, true, 1).unwrap();
                t.on_result(now, &st, Ok((VcStatus::Ok, state(5, seq))));
            }
        }
        assert_eq!(sets, 3, "at 3, 6 and 9 s");
        assert!(t.is_live(ms(10_000)));
    }

    #[test]
    fn demand_ends_and_the_subscription_with_it() {
        let mut t = Telemetry::new(Tuning::default());
        live(&mut t, ms(0));
        t.on_push(ms(50), &push(0, 5, &[(1, vec![1])]));
        // No more asks: the window (1 s for a single ask) runs out.
        assert_eq!(t.evaluate(ms(1500), true, 1), Some(Step::Unsubscribe));
        t.on_result(ms(1500), &Step::Unsubscribe, Ok((VcStatus::Ok, vec![])));
        assert_eq!(t.active(), None);
    }

    #[test]
    fn demand_window_follows_the_ask_period() {
        let mut t = Telemetry::new(Tuning::default());
        t.note_demand(ms(0), levels(), 0);
        t.note_demand(ms(2000), levels(), 0);
        // Asked every 2 s: kept for 6 s.
        assert!(t.evaluate(ms(7500), true, 1).is_some());
        t.on_result(ms(7500), &Step::ReadSupport, Ok((VcStatus::Ok, supported_map())));
        assert_eq!(t.evaluate(ms(8100), true, 1), None, "gone after 6 s");
    }

    #[test]
    fn pushes_from_another_epoch_or_out_of_order_are_ignored() {
        let mut t = Telemetry::new(Tuning::default());
        live(&mut t, ms(0));
        t.on_push(ms(10), &push(0, 4, &[(1, vec![4])]));
        assert_eq!(t.stats.other_epoch, 1);
        t.on_push(ms(20), &push(5, 5, &[(1, vec![5])]));
        t.on_push(ms(30), &push(4, 5, &[(1, vec![4])]));
        t.on_push(ms(40), &push(5, 5, &[(1, vec![4])]));
        assert_eq!(t.stats.out_of_order, 2);
        assert_eq!(t.cached(ms(50), true, levels(), 0), Some(vec![5]));
    }

    #[test]
    fn sequencer_wraps() {
        let mut s = Sequencer::default();
        assert!(s.accept(0xFFFE));
        assert!(s.accept(0xFFFF));
        assert!(s.accept(0));
        assert!(!s.accept(0xFFFF));
        assert!(s.restarted(0x0001 + 0x9000));
        assert!(!s.restarted(1));
        assert!(!s.restarted(0), "push 0 came after the read that named it next");
        assert!(s.restarted(0xFFFF));
    }

    /// Bluetooth pushes every 250 ms and may pause over a second.
    #[test]
    fn a_push_stays_good_for_the_links_own_stall_time() {
        let mut t = Telemetry::new(Tuning { telemetry_interval: ms(60), ..crate::ble::tuning() });
        live(&mut t, ms(0));
        t.on_push(ms(10), &push(0, 5, &[(1, vec![1])]));
        assert_eq!(t.cached(ms(1400), true, levels(), 0), Some(vec![1]));
        assert_eq!(t.cached(ms(1600), true, levels(), 0), None);
    }

    #[test]
    fn a_lost_unsubscribe_waits_before_the_next() {
        let mut t = Telemetry::new(Tuning::default());
        live(&mut t, ms(0));
        t.on_push(ms(50), &push(0, 5, &[(1, vec![1])]));
        assert_eq!(t.evaluate(ms(1500), true, 1), Some(Step::Unsubscribe));
        t.on_result(ms(1500), &Step::Unsubscribe, Err(VcStatus::Timeout));
        assert_eq!(t.evaluate(ms(1750), true, 1), None);
        assert_eq!(t.evaluate(ms(2000), true, 1), Some(Step::Unsubscribe));
        t.on_result(ms(2000), &Step::Unsubscribe, Ok((VcStatus::VcUnknown, vec![])));
        assert_eq!((t.active(), t.support()), (None, Support::Unsupported));
    }

    #[test]
    fn restarted_device_resets_the_sequencer() {
        let mut t = Telemetry::new(Tuning::default());
        live(&mut t, ms(0));
        t.on_push(ms(10), &push(900, 5, &[(1, vec![1])]));
        // Keepalive later finds the device's counter far behind (it restarted).
        let s = Step::Subscribe(t.active().unwrap());
        t.on_result(ms(20), &s, Ok((VcStatus::Ok, vec![])));
        let st = t.evaluate(ms(20), true, 1).unwrap();
        t.on_result(ms(20), &st, Ok((VcStatus::Ok, state(5, 3))));
        t.on_push(ms(30), &push(3, 5, &[(1, vec![3])]));
        assert_eq!(t.cached(ms(40), true, levels(), 0), Some(vec![3]));
    }

    #[test]
    fn idle_analyser_clears_old_bands_and_part_two_joins_its_refresh() {
        let mut t = Telemetry::new(Tuning::default());
        t.note_demand(ms(0), vc::MEAS::RTA_BANDS.id, 1);
        t.note_demand(ms(0), vc::MEAS::RTA_STATUS.id, 0);
        t.evaluate(ms(0), true, 1);
        t.on_result(ms(0), &Step::ReadSupport, Ok((VcStatus::Ok, supported_map())));
        let s = t.evaluate(ms(0), true, 1).unwrap();
        t.on_result(ms(0), &s, Ok((VcStatus::Ok, vec![])));
        let st = t.evaluate(ms(0), true, 1).unwrap();
        t.on_result(ms(0), &st, Ok((VcStatus::Ok, state(2, 0))));
        let mut p0 = push(0, 2, &[(3, vec![1])]);
        p0.part_count = 2;
        let mut p1 = push(1, 2, &[(2, vec![0, 1, 7, 7])]);
        p1.part = 1;
        p1.part_count = 2;
        t.on_push(ms(60), &p0);
        t.on_push(ms(61), &p1);
        assert_eq!(t.cached(ms(70), true, vc::MEAS::RTA_BANDS.id, 1), Some(vec![0, 1, 7, 7]));
        // The analyser stops: status only.
        t.on_push(ms(120), &push(2, 2, &[(3, vec![0])]));
        assert!(t.cached(ms(130), true, vc::MEAS::RTA_BANDS.id, 1).is_none());
    }

    #[test]
    fn claim_forgets_the_subscription() {
        let mut t = Telemetry::new(Tuning::default());
        live(&mut t, ms(0));
        t.on_claim();
        assert_eq!(t.active(), None);
        t.note_demand(ms(10), levels(), 0);
        assert!(matches!(t.evaluate(ms(10), true, 1), Some(Step::Subscribe(_))));
    }

    #[test]
    fn not_holding_forgets_and_asks_nothing() {
        let mut t = Telemetry::new(Tuning::default());
        live(&mut t, ms(0));
        t.note_demand(ms(10), levels(), 0);
        assert_eq!(t.evaluate(ms(10), false, 1), None);
        assert_eq!(t.active(), None);
    }

    #[test]
    fn only_display_commands_are_telemetry() {
        let mut t = Telemetry::new(Tuning::default());
        assert!(!t.note_demand(ms(0), vc::SYS::SERIAL.id, 0));
        assert!(t.note_demand(ms(0), vc::DYN::LIMITER_METERS.id, 0));
        assert!(!t.note_demand(ms(0), vc::MEAS::RTA_BANDS.id, 16));
    }
}
