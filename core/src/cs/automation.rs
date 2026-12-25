//! Control Surfaces automations. Automation n is macro n plus trigger n: the
//! macro holds the steps, and the trigger here says what starts them and what
//! has to be true (macOS `Automations.swift`; firmware `automations_spec.md`).

use serde_json::{json, Value};

use super::{i16_at, jn, u16_at, CsIo, Macro, CS_MAX_MACROS, ST_BUSY, ST_NO_ANSWER, ST_PENDING, ST_USB_ONLY};
use crate::registry::vc;
use crate::transport::{Result, VcStatus};

pub const MAX_EVENTS: usize = 3;
pub const MAX_CONDITIONS: usize = 3;
pub const TRIGGER_LEN: usize = 54;
pub const STATUS_LEN: usize = 24;

pub const FLAG_ENABLED: u8 = 0x01;

/// A manual cancel, or a run that is over.
const NONE_RUNNING: u8 = 0xFF;
/// The result tag of a trigger SET.
const TAG: u8 = 0x70;

/// One comparison of a function with a value: 8 bytes, all zero when empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Term {
    pub noun: u8,
    /// 0 none, 1 equal, 2 not equal, 3 at least, 4 below
    pub op: u8,
    pub flags: u8,
    pub index: u8,
    pub targets: u16,
    pub value: i16,
}

impl Term {
    pub(crate) fn parse(b: &[u8]) -> Self {
        Self { noun: b[0], op: b[1], flags: b[2], index: b[3], targets: u16_at(b, 4), value: i16_at(b, 6) }
    }
    fn encode(&self) -> [u8; 8] {
        let (t, v) = (self.targets.to_le_bytes(), self.value.to_le_bytes());
        [self.noun, self.op, self.flags, self.index, t[0], t[1], v[0], v[1]]
    }
    fn json(&self) -> Value {
        json!({ "noun": self.noun, "op": self.op, "flags": self.flags, "index": self.index,
                "targets": self.targets, "value": self.value })
    }
    fn from_json(v: &Value) -> Self {
        Self { noun: jn(v, "noun") as u8, op: jn(v, "op") as u8, flags: jn(v, "flags") as u8,
               index: jn(v, "index") as u8, targets: jn(v, "targets") as u16, value: jn(v, "value") as i16 }
    }
}

/// What starts an automation and what it requires: 54 bytes. All zero means
/// it only runs by hand.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Trigger {
    pub flags: u8,
    /// 10 ms units
    pub hold_off: u16,
    /// 10 ms units; 0 is the device's default of 2 s
    pub release: u16,
    pub events: [Term; MAX_EVENTS],
    pub conditions: [Term; MAX_CONDITIONS],
}

impl Trigger {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < TRIGGER_LEN {
            return None;
        }
        let term = |i: usize| Term::parse(&b[6 + 8 * i..]);
        Some(Self { flags: b[0], hold_off: u16_at(b, 2), release: u16_at(b, 4),
                    events: std::array::from_fn(term), conditions: std::array::from_fn(|i| term(MAX_EVENTS + i)) })
    }
    pub fn encode(&self) -> [u8; TRIGGER_LEN] {
        let mut b = [0u8; TRIGGER_LEN];
        b[0] = self.flags;
        b[2..4].copy_from_slice(&self.hold_off.to_le_bytes());
        b[4..6].copy_from_slice(&self.release.to_le_bytes());
        for (i, t) in self.events.iter().chain(&self.conditions).enumerate() {
            b[6 + 8 * i..14 + 8 * i].copy_from_slice(&t.encode());
        }
        b
    }
    pub fn is_enabled(&self) -> bool {
        self.flags & FLAG_ENABLED != 0
    }
    /// The GUI's lists hold the terms in use, without the empty ones.
    pub(crate) fn json(&self) -> Value {
        let list = |t: &[Term]| t.iter().filter(|t| t.op != 0).map(Term::json).collect::<Vec<_>>();
        json!({ "flags": self.flags, "holdOff": self.hold_off, "release": self.release,
                "events": list(&self.events), "conditions": list(&self.conditions) })
    }
    fn from_json(v: &Value) -> Self {
        let terms = |k: &str| {
            let list = v.get(k).and_then(Value::as_array);
            std::array::from_fn(|i| list.and_then(|l| l.get(i)).map(Term::from_json).unwrap_or_default())
        };
        Self { flags: jn(v, "flags") as u8, hold_off: jn(v, "holdOff") as u16, release: jn(v, "release") as u16,
               events: terms("events"), conditions: terms("conditions") }
    }
}

/// The automations' live state for the GUI, from CS.AUTO_STATUS and
/// CS.EXT_STATUS. A device that has not answered reads as armed and idle.
pub(crate) fn live_json(auto: &[u8], ext: &[u8]) -> Value {
    let a = |o: usize| auto.get(o).copied().unwrap_or(0);
    let e = |o: usize| ext.get(o).copied().unwrap_or(0);
    json!({
        "armed": auto.len() < STATUS_LEN || a(2) & 1 != 0,
        "running": if ext.len() > 2 { e(2) } else { NONE_RUNNING },
        "step": e(3),
        "pending": a(4),
        "tripped": a(5),
        "macroStatus": (0..CS_MAX_MACROS).map(|i| e(4 + i)).collect::<Vec<_>>(),
        "triggerStatus": (0..CS_MAX_MACROS).map(|i| a(8 + i)).collect::<Vec<_>>(),
        "runs": (0..CS_MAX_MACROS).map(|i| a(16 + i)).collect::<Vec<_>>(),
    })
}

impl super::CsState {
    /// The switch for automations that start by themselves, as last read; None
    /// where the firmware has none.
    pub(crate) fn armed(&self) -> Option<bool> {
        (!self.triggers.is_empty() && self.auto_status.len() >= STATUS_LEN).then(|| self.auto_status[2] & 1 != 0)
    }
}

impl CsIo<'_> {
    /// The arm switch, queue, breaker trips and run counts, and what runs now.
    pub(crate) fn cs_read_auto_status(&mut self) {
        if self.cs.max_macros == 0 {
            return;
        }
        if let Ok(e) = self.cs_get(&vc::CS::EXT_STATUS, 0) {
            self.cs.ext = e;
        }
        if let Ok(s) = self.cs_get(&vc::CS::AUTO_STATUS, 0) {
            if s.len() >= STATUS_LEN {
                self.cs.auto_status = s;
            }
        }
    }

    /// Read one stored trigger; None when the device did not answer.
    pub(super) fn cs_read_trigger(&mut self, idx: usize) -> Option<Trigger> {
        let t = self.cs_get(&vc::CS::AUTO_TRIGGER, idx as u16).ok().and_then(|b| Trigger::parse(&b))?;
        if let Some(slot) = self.cs.triggers.get_mut(idx) {
            *slot = t.clone();
        }
        Some(t)
    }

    pub(super) fn cs_write_trigger(&mut self, idx: usize, t: &Trigger) -> u8 {
        let st = self.cs_set(&vc::CS::AUTO_TRIGGER, idx as u16, &t.encode(), TAG | idx as u8).unwrap_or(ST_NO_ANSWER);
        self.cs_read_trigger(idx);
        st
    }

    /// Whether automations may start by themselves; on also restarts those the
    /// run limit stopped.
    pub(crate) fn cs_set_armed(&mut self, on: bool) -> bool {
        let st = self.dev.set(&vc::CS::AUTO_ARM, 0, &[if on { 2 } else { 0 }], true);
        self.cs_read_auto_status();
        st == VcStatus::Ok
    }

    /// The sequencer reads the live steps, so a run of this macro would go on
    /// into the new ones.
    pub(super) fn cs_stop_run(&mut self, idx: usize) {
        let running = self.cs_get(&vc::CS::EXT_STATUS, 0).ok().and_then(|e| e.get(2).copied());
        if running == Some(idx as u8) {
            let _ = self.cs_action(&vc::CS::MACRO_CANCEL, 0);
        }
    }

    /// Apply a whole automation. Steps go over one at a time, so its events
    /// are switched off first: an event must never start steps that are half
    /// written. A refused edit puts the old automation back (macOS
    /// `setCsAutomation`). Returns the device's status.
    fn cs_write_automation(&mut self, idx: usize, mac: &Macro, trigger: &Trigger) -> u8 {
        let live = self.cs.macros.get(idx).cloned().unwrap_or_default();
        if *mac == live {
            return self.cs_write_trigger(idx, trigger);
        }
        // Another controller may have changed the trigger since it was last read
        let Some(old) = self.cs_read_trigger(idx) else { return ST_NO_ANSWER };
        if old.is_enabled() {
            let mut paused = old.clone();
            paused.flags &= !FLAG_ENABLED;
            let mut st = self.cs_write_trigger(idx, &paused);
            // A trigger that stopped validating is refused in any form but the empty one
            if ![0, ST_BUSY, ST_PENDING, ST_USB_ONLY, ST_NO_ANSWER].contains(&st) {
                st = self.cs_write_trigger(idx, &Trigger::default());
            }
            if st != 0 {
                return st;
            }
        }
        let mut st = self.cs_write_macro(idx, mac);
        if st == 0 && (*trigger != old || old.is_enabled()) {
            st = self.cs_write_trigger(idx, trigger);
        }
        // The old events come back only over the old steps
        if st != 0 && self.cs_write_macro(idx, &live) == 0 && old != Trigger::default() {
            self.cs_write_trigger(idx, &old);
        }
        st
    }

    /// The automation operations: `automation` {index, macro, trigger},
    /// `autoArm` {mode: 0 off, 2 on and clear the breaker}, `autoStatus`.
    pub(super) fn apply_automation(&mut self, op: &Value) -> Result<Value> {
        let null = Value::Null;
        Ok(match op.get("op").and_then(Value::as_str).unwrap_or("") {
            "automation" => {
                let idx = jn(op, "index").clamp(0, CS_MAX_MACROS as i64 - 1) as usize;
                let mac = Macro::from_json(op.get("macro").unwrap_or(&null));
                let trigger = Trigger::from_json(op.get("trigger").unwrap_or(&null));
                let st = self.cs_write_automation(idx, &mac, &trigger);
                self.cs_read_status();
                json!({ "ok": st == 0, "status": st })
            }
            "autoArm" => {
                json!({ "ok": self.cs_set_armed(jn(op, "mode") != 0) })
            }
            _ => {
                self.cs_read_auto_status();
                json!({ "ok": true })
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cs::MacroStep;
    use crate::transport::mock::MockTransport;
    use crate::transport::Dir;
    use crate::DspiCore;
    use std::sync::{Arc, Mutex};

    const ST_INVALID_STEP: u8 = 0x21;
    const ST_INVALID_AUX: u8 = 0x26;
    const ST_INVALID_TRIGGER: u8 = 0x27;

    fn dts() -> Term {
        Term { noun: 107, op: 1, value: 2, ..Term::default() }
    }
    fn quiet() -> Term {
        Term { noun: 28, op: 4, flags: 0x80, index: 0, targets: 0x0201, value: -45 * 256 }
    }

    // ── Wire (macOS AutomationsTests) ──

    #[test]
    fn term_bytes() {
        assert_eq!(quiet().encode(), [28, 4, 0x80, 0, 0x01, 0x02, 0x00, 0xD3]);
        assert_eq!(Term::parse(&quiet().encode()), quiet());
        assert_eq!(Term::default().encode(), [0; 8]);
        assert_eq!(Term::from_json(&quiet().json()), quiet());
    }

    #[test]
    fn trigger_layout() {
        let mut t = Trigger { flags: 0x0D, hold_off: 0x0102, release: 0x0304, ..Default::default() };
        t.events[0] = dts();
        t.events[2] = quiet();
        t.conditions[1] = quiet();
        let d = t.encode();
        assert_eq!(d[..6], [0x0D, 0, 0x02, 0x01, 0x04, 0x03]);
        assert_eq!(d[6..14], dts().encode());
        assert_eq!(d[22..30], quiet().encode());
        assert_eq!(d[38..46], quiet().encode());
        assert_eq!(Trigger::parse(&d), Some(t));
        assert_eq!(Trigger::parse(&d[..53]), None);
        assert_eq!(Trigger::default().encode(), [0; 54]);
    }

    /// The GUI's lists carry no empty terms, and come back from the front.
    #[test]
    fn trigger_json_closes_gaps() {
        let t = Trigger { flags: 5, hold_off: 50, release: 0, events: [dts(), quiet(), Term::default()], ..Default::default() };
        assert_eq!(t.json()["events"].as_array().unwrap().len(), 2);
        assert_eq!(Trigger::from_json(&t.json()), t);
        let gap = Trigger { events: [Term::default(), quiet(), Term::default()], ..Default::default() };
        assert_eq!(Trigger::from_json(&gap.json()).events[0], quiet());
    }

    #[test]
    fn status_decode() {
        let mut d = vec![3, 3, 0x01, 0xFF, 0x02, 0x81, 4, 1, 0, 0x27, 0, 0, 0, 0, 0, 0];
        d.extend_from_slice(&[5, 0, 0, 0, 0, 0, 0, 255]);
        let s = live_json(&d, &[8, 8, 2, 5, 0, 0x21, 0, 0, 0, 0, 0, 0]);
        assert_eq!((s["armed"].clone(), s["pending"].clone(), s["tripped"].clone()), (json!(true), json!(2), json!(0x81)));
        assert_eq!((s["triggerStatus"][1].clone(), s["macroStatus"][1].clone()), (json!(0x27), json!(0x21)));
        assert_eq!((s["runs"][0].clone(), s["runs"][7].clone()), (json!(5), json!(255)));
        assert_eq!((s["running"].clone(), s["step"].clone()), (json!(2), json!(5)));
        d[2] = 0x02;
        assert_eq!(live_json(&d, &[])["armed"], false);
        assert_eq!(live_json(&[], &[])["armed"], true, "no answer is not a pause");
        assert_eq!(live_json(&[], &[])["running"], 0xFF);
    }

    // ── Applying ──

    /// A device's macro 0 and trigger 0, with scripted refusals.
    #[derive(Default)]
    struct Fake {
        mac: Vec<u8>,
        trigger: Vec<u8>,
        first_step: Vec<u8>,
        last: (u8, u8),
        armed: u8,
        running: u8,
        log: Vec<&'static str>,
        /// The answer to every first step, to a changed one, to any trigger
        /// that is not empty, and to one with its events on
        step_result: u8,
        new_step_result: u8,
        trigger_refusal: u8,
        enabled_refusal: u8,
        /// Refused at the command itself, as off USB
        blocks_new_steps: bool,
        blocks_enabled: bool,
        /// No trigger reads
        mute: bool,
    }

    struct Bench {
        core: DspiCore,
        dev: Arc<Mutex<Fake>>,
        mac: Macro,
        trigger: Trigger,
    }

    fn bench() -> Bench {
        let mac = Macro { name: "Movie".into(), steps: vec![MacroStep { noun: 6, action: 5, value: 3, ..Default::default() }] };
        let mut trigger = Trigger { flags: 5, hold_off: 50, ..Default::default() };
        trigger.events[0] = dts();
        let mut raw = vec![0u8; 132];
        raw[..5].copy_from_slice(b"Movie");
        raw[32] = 1;
        raw[36..48].copy_from_slice(&mac.steps[0].encode());
        let dev = Arc::new(Mutex::new(Fake {
            first_step: raw[36..48].to_vec(), mac: raw, trigger: trigger.encode().to_vec(), last: (0, 0xFF), armed: 1,
            running: 0xFF, ..Default::default()
        }));
        let f = Arc::clone(&dev);
        let t = MockTransport::new(move |r| {
            let mut f = f.lock().unwrap();
            let id = r.id();
            if r.dir == Dir::Set {
                let on = |f: &mut Fake, s| f.log.push(s);
                if id == vc::CS::MACRO_STEP.id {
                    let s = (r.w_value >> 8) as usize;
                    if s == 0 { on(&mut f, "steps"); }
                    let new = s == 0 && r.payload != f.first_step;
                    if new && f.blocks_new_steps { return Err(VcStatus::VcBlocked); }
                    let st = if s != 0 { 0 } else if new && f.new_step_result != 0 { f.new_step_result } else { f.step_result };
                    if st == 0 { f.mac[36 + 12 * s..48 + 12 * s].copy_from_slice(&r.payload); }
                    f.last = (st, 0x60);
                } else if id == vc::CS::MACRO_HEADER.id {
                    f.mac[..36].copy_from_slice(&r.payload);
                    f.last = (0, 0x60);
                } else if id == vc::CS::AUTO_TRIGGER.id {
                    let enabled = r.payload[0] & FLAG_ENABLED != 0;
                    let empty = r.payload.iter().all(|&b| b == 0);
                    on(&mut f, if empty { "clear" } else if enabled { "on" } else { "paused" });
                    if enabled && f.blocks_enabled { return Err(VcStatus::VcBlocked); }
                    let st = if f.trigger_refusal != 0 && !empty { f.trigger_refusal } else if enabled { f.enabled_refusal } else { 0 };
                    if st == 0 { f.trigger = r.payload.to_vec(); }
                    f.last = (st, 0x70);
                } else if id == vc::CS::AUTO_ARM.id {
                    on(&mut f, if r.payload[0] != 0 { "arm" } else { "disarm" });
                    f.armed = (r.payload[0] != 0) as u8;
                } else if id == vc::CS::MACRO_CANCEL.id {
                    on(&mut f, "cancel");
                    f.running = 0xFF;
                }
                return Ok(vec![]);
            }
            Ok(match id {
                id if id == vc::CS::MACRO.id => f.mac.clone(),
                id if id == vc::CS::AUTO_TRIGGER.id => {
                    if f.mute { return Err(VcStatus::Timeout); }
                    f.trigger.clone()
                }
                id if id == vc::CS::AUTO_STATUS.id => { let mut s = vec![0; 24]; s[2] = f.armed; s }
                id if id == vc::CS::EXT_STATUS.id => vec![8, 8, f.running, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                id if id == vc::CS::STATUS.id => { let mut s = vec![0; r.w_length as usize]; s[0] = f.last.0; s[1] = f.last.1; s }
                _ => vec![0; r.w_length as usize],
            })
        });
        let mut core = DspiCore::new();
        core.device_manager.attach_for_test(t);
        core.cs.max_macros = 8;
        core.cs.max_steps = 8;
        core.cs.macros = vec![Macro::default(); 8];
        core.cs.triggers = vec![Trigger::default(); 8];
        core.cs.macros[0] = mac.clone();
        core.cs.triggers[0] = trigger.clone();
        Bench { core, dev, mac, trigger }
    }

    impl Bench {
        fn apply(&mut self, m: &Macro, t: &Trigger) -> u8 {
            let r = self.core.cs_apply(&json!({ "op": "automation", "index": 0, "macro": m.json(), "trigger": t.json() })).unwrap();
            assert_eq!(r["ok"], r["status"] == 0);
            r["status"].as_u64().unwrap() as u8
        }
        fn edited(&self) -> Macro {
            let mut m = self.mac.clone();
            m.steps[0].value = 5;
            m
        }
        fn log(&self) -> Vec<&'static str> {
            self.dev.lock().unwrap().log.clone()
        }
        fn on_device(&self) -> (Macro, Trigger) {
            let f = self.dev.lock().unwrap();
            (Macro::parse(&f.mac).unwrap(), Trigger::parse(&f.trigger).unwrap())
        }
    }

    #[test]
    fn a_trigger_edit_alone_is_one_write() {
        let mut b = bench();
        let t = Trigger { hold_off: 100, ..b.trigger.clone() };
        let m = b.mac.clone();
        assert_eq!(b.apply(&m, &t), 0);
        assert_eq!(b.log(), ["on"]);
        assert_eq!(b.core.cs.triggers[0], t);
    }

    /// Events are off while the steps change, and back on after them even
    /// when unchanged.
    #[test]
    fn steps_change_with_the_events_off() {
        let mut b = bench();
        let (m, t) = (b.edited(), b.trigger.clone());
        assert_eq!(b.apply(&m, &t), 0);
        assert_eq!(b.log(), ["paused", "steps", "on"]);
        assert_eq!((b.core.cs.macros[0].clone(), b.core.cs.triggers[0].clone()), (m, t));
    }

    #[test]
    fn a_run_of_it_is_stopped_before_its_steps_change() {
        let mut b = bench();
        b.dev.lock().unwrap().running = 0;
        let (m, t) = (b.edited(), b.trigger.clone());
        assert_eq!(b.apply(&m, &t), 0);
        assert_eq!(b.log(), ["paused", "cancel", "steps", "on"]);
        // Another automation's run is left alone
        let mut b = bench();
        b.dev.lock().unwrap().running = 3;
        assert_eq!(b.apply(&m, &t), 0);
        assert!(!b.log().contains(&"cancel"));
    }

    #[test]
    fn refused_steps_leave_the_events_off() {
        let mut b = bench();
        b.dev.lock().unwrap().step_result = ST_INVALID_STEP;
        let (m, t) = (b.edited(), b.trigger.clone());
        assert_eq!(b.apply(&m, &t), ST_INVALID_STEP);
        assert_eq!(b.log(), ["paused", "steps", "steps"], "the old steps were refused too");
        assert!(!b.core.cs.triggers[0].is_enabled());
        assert_eq!(b.core.cs.triggers[0].events, t.events);
    }

    #[test]
    fn a_refused_edit_puts_the_old_automation_back() {
        for blocked in [false, true] {
            let mut b = bench();
            {
                let mut f = b.dev.lock().unwrap();
                f.new_step_result = ST_INVALID_AUX;
                f.blocks_new_steps = blocked;
            }
            let (m, t) = (b.edited(), b.trigger.clone());
            assert_eq!(b.apply(&m, &t), if blocked { ST_USB_ONLY } else { ST_INVALID_AUX });
            assert_eq!(b.on_device(), (b.mac.clone(), t));
        }
    }

    /// A refused trigger after accepted steps: the steps go back as well.
    #[test]
    fn a_refused_trigger_puts_the_old_steps_back() {
        let mut b = bench();
        b.dev.lock().unwrap().enabled_refusal = ST_INVALID_TRIGGER;
        let (m, t) = (b.edited(), b.trigger.clone());
        assert_eq!(b.apply(&m, &t), ST_INVALID_TRIGGER);
        let (mac, trigger) = b.on_device();
        assert_eq!(mac, b.mac);
        assert!(!trigger.is_enabled(), "refused again, so it stays paused");
    }

    /// Undo of an edited automation: nothing starts by itself meanwhile, and
    /// the switch goes back to where it was.
    #[test]
    fn undo_puts_an_automation_back_with_runs_paused() {
        use crate::cs::config::ControlsConfig;
        let mut b = bench();
        b.core.cs.supported = true;
        b.core.cs.names = vec![String::new(); crate::cs::CS_MAX_BINDINGS];
        b.core.cs_apply(&json!({ "op": "autoStatus" })).unwrap();
        let old = ControlsConfig::from_state(&b.core.cs).unwrap();
        assert_eq!((old.armed, old.triggers.len()), (Some(true), 8));
        let undo = |b: &mut Bench, armed| {
            let target = ControlsConfig { armed: Some(armed), ..old.clone() };
            let live = ControlsConfig::from_state(&b.core.cs).unwrap();
            b.dev.lock().unwrap().log.clear();
            let dev = b.core.device_manager.device().unwrap();
            CsIo { dev: &dev, cs: &mut b.core.cs }.write_controls(&target, &live, || true)
        };
        let (m, t) = (b.edited(), Trigger { hold_off: 7, ..b.trigger.clone() });
        assert_eq!(b.apply(&m, &t), 0);
        assert!(undo(&mut b, true).is_empty());
        assert_eq!(b.log(), ["disarm", "steps", "on", "arm"]);
        assert_eq!(b.on_device(), (b.mac.clone(), b.trigger.clone()));
        // Nothing differs: nothing is written. The switch alone is one write
        assert!(undo(&mut b, true).is_empty() && b.log().is_empty());
        assert!(undo(&mut b, false).is_empty());
        assert_eq!(b.log(), ["disarm"]);

        // Refused steps leave no events that would start them
        assert_eq!(b.apply(&m, &t), 0);
        b.dev.lock().unwrap().step_result = ST_INVALID_STEP;
        let lines = undo(&mut b, false).iter().map(|r| r.with_reason()).collect::<Vec<_>>();
        assert_eq!(lines, [
            "Automation 1 was refused (an action of the automation is not valid)",
            "Triggers and conditions of automation 1 were left out (its actions were refused)",
        ]);
        assert_eq!(b.core.cs.triggers[0], Trigger::default());
    }

    #[test]
    fn nothing_is_written_when_the_old_trigger_cannot_be_read() {
        let mut b = bench();
        b.dev.lock().unwrap().mute = true;
        let (m, t) = (b.edited(), b.trigger.clone());
        assert_eq!(b.apply(&m, &t), ST_NO_ANSWER);
        assert!(b.log().is_empty());
    }

    #[test]
    fn removing_clears_both_halves() {
        let mut b = bench();
        assert_eq!(b.apply(&Macro::default(), &Trigger::default()), 0);
        assert_eq!(b.log(), ["paused", "steps", "clear"]);
        assert_eq!(b.on_device(), (Macro::default(), Trigger::default()));
    }

    /// One that stopped validating cannot be paused, and must still be removable.
    #[test]
    fn a_trigger_the_device_no_longer_accepts_can_be_removed() {
        for refusal in [ST_INVALID_TRIGGER, 0x17, ST_INVALID_AUX, 0x14] {
            let mut b = bench();
            b.dev.lock().unwrap().trigger_refusal = refusal;
            assert_eq!(b.apply(&Macro::default(), &Trigger::default()), 0);
            assert_eq!(b.on_device(), (Macro::default(), Trigger::default()));
        }
    }

    /// The device's last result is still the pause's success, which must not
    /// be read as this one's.
    #[test]
    fn a_refused_command_is_not_read_as_the_last_success() {
        let mut b = bench();
        let (m, t) = (b.mac.clone(), b.trigger.clone());
        assert_eq!(b.apply(&m, &Trigger::default()), 0);
        b.dev.lock().unwrap().blocks_enabled = true;
        assert_eq!(b.apply(&m, &t), ST_USB_ONLY);
    }

    #[test]
    fn arming_reads_back() {
        let mut b = bench();
        for (mode, armed) in [(0, false), (2, true)] {
            assert_eq!(b.core.cs_apply(&json!({ "op": "autoArm", "mode": mode })).unwrap()["ok"], true);
            assert_eq!(live_json(&b.core.cs.auto_status, &b.core.cs.ext)["armed"], armed);
        }
    }
}
