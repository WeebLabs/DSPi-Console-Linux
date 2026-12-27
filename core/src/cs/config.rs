//! Everything the Control Surfaces pages edit as one value, and the writer
//! that puts such a value on the device (macOS `ControlsConfig.swift`): what
//! Undo goes back to.

use std::collections::HashSet;

use serde_json::{json, Value};

use super::automation::Trigger;
use crate::backup::cs_plan::PAGE_ACTIVE;
use super::{ty, Binding, CsIo, CsState, DisplayConfig, DisplayPage, IrCommand, Macro};

/// What other records refer to: an IR receiver, the display, auxiliary outputs.
const CONTAINERS: [u8; 4] = [ty::IR, ty::DISPLAY, ty::AUX_OUT, ty::AUX_PWM];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ControlsConfig {
    pub bindings: Vec<Binding>,
    pub names: Vec<String>,
    pub ir: Vec<IrCommand>,
    pub macros: Vec<Macro>,
    /// One per macro; empty where the firmware has no automations.
    pub triggers: Vec<Trigger>,
    /// The switch for automations that start by themselves; None leaves it alone.
    pub armed: Option<bool>,
    /// None where the firmware has no display type.
    pub display: Option<DisplayConfig>,
    pub pages: Vec<DisplayPage>,
}

impl ControlsConfig {
    /// The controls as last read from the device; None before that.
    pub fn from_state(cs: &CsState) -> Option<Self> {
        if !cs.supported {
            return None;
        }
        let slots = cs.max_bindings as usize;
        let display = cs.types.len() > ty::DISPLAY as usize;
        Some(Self {
            bindings: cs.bindings[..slots].to_vec(),
            names: cs.names.iter().take(slots).cloned().collect(),
            ir: cs.ir[..cs.max_ir as usize].to_vec(),
            macros: cs.macros.clone(),
            triggers: cs.triggers.clone(),
            armed: cs.armed(),
            display: display.then_some(cs.display),
            pages: if display { cs.pages[..(cs.display_limits.0 as usize).min(cs.pages.len())].to_vec() } else { vec![] },
        })
    }
}

type Ops = Vec<(String, Value)>;

/// Something the writer left out or the device did not take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    /// "Control surface slot 3 was refused", or a whole sentence of its own.
    pub text: String,
    /// The device's status, where it gave one (`status_text`).
    pub status: Option<u8>,
}

impl Refusal {
    /// The line with the device's reason, as a restore lists it.
    pub fn with_reason(&self) -> String {
        match self.status {
            Some(st) => format!("{} ({})", self.text, status_text(st)),
            None => self.text.clone(),
        }
    }
}

/// A CS_STATUS_* in words (macOS `csStatusText`).
pub(crate) fn status_text(st: u8) -> String {
    match st {
        0x01 => "a pin is not valid here",
        0x02 => "a pin is already in use",
        0x11 => "component type not supported",
        0x12 => "function not supported",
        0x13 => "action not allowed",
        0x14 => "a value is out of range",
        0x17 => "a channel is not valid here",
        super::ST_BUSY => "the device stayed busy",
        super::ST_INVALID_MACRO => "automation not valid",
        0x21 => "an action of the automation is not valid",
        0x25 => "display page not valid",
        0x26 => "an auxiliary output is not valid here",
        0x27 => "a trigger or condition is not valid here",
        super::ST_USB_ONLY => "one of its actions can only be set up over USB",
        super::ST_NO_ANSWER => "no answer from the device",
        _ => return format!("status 0x{st:02X}"),
    }
    .into()
}

/// The pages the firmware fills in (`disp_seed_pages`).
const SEEDED_PAGES: usize = 4;

/// The operations that turn `live` into `target`, each with what it is called
/// in a message: those before the automations are written, and those after. A
/// slot gives up its pins before another one asks for them; containers go
/// first and automations next, since other records refer to them.
fn plan(target: &ControlsConfig, live: &ControlsConfig) -> (Ops, Ops) {
    let mut ops: Ops = Vec::new();
    let mut held = live.bindings.clone();
    let binding = |s: usize, b: &Binding| json!({ "op": "binding", "index": s, "binding": b.json() });
    // An edit that keeps type and pins keeps an auxiliary output's state, so it is not cleared.
    for (s, new) in target.bindings.iter().enumerate().take(held.len()) {
        let old = &held[s];
        if old.kind != 0 && (new.kind != old.kind || new.gpio != old.gpio) {
            let none = Binding { gpio: [0, 0xFF], ..Default::default() };
            ops.push((format!("Clearing control surface slot {}", s + 1), binding(s, &none)));
            held[s] = none;
        }
    }
    let write_bindings = |ops: &mut Ops, containers: bool| {
        for (s, b) in target.bindings.iter().enumerate() {
            if b.kind != 0 && CONTAINERS.contains(&b.kind) == containers && held.get(s) != Some(b) {
                ops.push((format!("Control surface slot {}", s + 1), binding(s, b)));
            }
        }
    };
    // A display attached to a device without any pages gets the firmware's own
    // first pages and settings, which `live` does not show
    let seeded = live.pages.iter().all(|p| p.flags & PAGE_ACTIVE == 0)
        && target.bindings.iter().enumerate().any(|(s, b)| b.kind == ty::DISPLAY && held.get(s) != Some(b));
    write_bindings(&mut ops, true);
    let first = std::mem::take(&mut ops);
    write_bindings(&mut ops, false);
    for (s, name) in target.names.iter().enumerate().filter(|(s, n)| live.names.get(*s) != Some(n)) {
        ops.push((format!("Name of control surface slot {}", s + 1), json!({ "op": "name", "index": s, "name": name })));
    }
    for (i, c) in target.ir.iter().enumerate().filter(|(i, c)| live.ir.get(*i) != Some(c)) {
        ops.push((format!("IR remote command {}", i + 1), json!({ "op": "ir", "index": i, "command": c.json() })));
    }
    if let Some(d) = target.display.filter(|d| seeded || live.display != Some(*d)) {
        ops.push(("Display settings".into(), json!({ "op": "displayConfig", "config": d.json() })));
    }
    for (p, page) in target.pages.iter().enumerate().filter(|(p, x)| (seeded && *p < SEEDED_PAGES) || live.pages.get(*p) != Some(x)) {
        ops.push((format!("Display page {}", p + 1), json!({ "op": "displayPage", "index": p, "page": page.json() })));
    }
    (first, ops)
}

impl CsIo<'_> {
    /// Write what differs from `live`. Stops when `is_current` says the device
    /// changed: the next one would store the rest. Returns what was refused.
    pub(crate) fn write_controls(&mut self, target: &ControlsConfig, live: &ControlsConfig, is_current: impl Fn() -> bool) -> Vec<Refusal> {
        let mut problems = Vec::new();
        if !is_current() {
            return problems;
        }
        // Nothing may start by itself while its steps and events are replaced
        let pauses = live.armed == Some(true)
            && (target.macros != live.macros || target.triggers != live.triggers || target.bindings != live.bindings);
        if pauses {
            self.cs_set_armed(false);
        }
        let (first, rest) = plan(target, live);
        self.write_ops(first, &is_current, &mut problems);
        self.restore_automations(target, live, &is_current, &mut problems);
        self.write_ops(rest, &is_current, &mut problems);
        let armed_now = if pauses { Some(false) } else { live.armed };
        if let Some(armed) = target.armed.or(live.armed).filter(|a| Some(*a) != armed_now && is_current()) {
            if !self.cs_set_armed(armed) {
                let left = if armed { "off" } else { "on" };
                problems.push(Refusal { text: format!("Automatic Runs was left {left} (the device refused the change)"), status: None });
            }
        }
        problems
    }

    /// One operation; Err is the device's status.
    fn apply_op(&mut self, op: &Value) -> Result<(), u8> {
        match self.apply(op) {
            Ok(r) if r["ok"] == true => Ok(()),
            Ok(r) => Err(r["status"].as_u64().map_or(super::ST_NO_ANSWER, |s| s as u8)),
            Err(_) => Err(super::ST_NO_ANSWER),
        }
    }

    fn write_ops(&mut self, ops: Ops, is_current: &impl Fn() -> bool, problems: &mut Vec<Refusal>) {
        let mut seen = HashSet::new();
        for (what, op) in ops {
            if !is_current() {
                break;
            }
            if let Err(st) = self.apply_op(&op) {
                if seen.insert(what.clone()) {
                    problems.push(Refusal { text: format!("{what} was refused"), status: Some(st) });
                }
            }
        }
    }

    /// The steps first, then what starts them: an automation whose steps or
    /// events were refused keeps no events (macOS `restoreCsAutomations`).
    fn restore_automations(&mut self, target: &ControlsConfig, live: &ControlsConfig, is_current: &impl Fn() -> bool,
                           problems: &mut Vec<Refusal>) {
        let what = if target.triggers.is_empty() { "Macro" } else { "Automation" };
        let mut refused = HashSet::new();
        for (m, new) in target.macros.iter().enumerate().filter(|(m, new)| live.macros.get(*m) != Some(new)) {
            if !is_current() {
                return;
            }
            let steps: Vec<Value> = new.steps.iter().map(super::MacroStep::json).collect();
            let op = json!({ "op": "macro", "index": m, "macro": { "name": new.name, "steps": steps } });
            if let Err(st) = self.apply_op(&op) {
                problems.push(Refusal { text: format!("{what} {} was refused", m + 1), status: Some(st) });
                refused.insert(m);
            }
        }
        for (m, new) in target.triggers.iter().enumerate() {
            if !is_current() {
                return;
            }
            let name = format!("Triggers and conditions of automation {}", m + 1);
            if refused.contains(&m) {
                if *new != Trigger::default() {
                    problems.push(Refusal { text: format!("{name} were left out (its actions were refused)"), status: None });
                }
                self.cs_write_trigger(m, &Trigger::default());
            } else if live.triggers.get(m) != Some(new) {
                let st = self.cs_write_trigger(m, new);
                if st != 0 {
                    problems.push(Refusal { text: format!("{name} were refused"), status: Some(st) });
                    if is_current() {
                        self.cs_write_trigger(m, &Trigger::default());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(kind: u8, pin: u8) -> Binding {
        Binding { kind, gpio: [pin, 0xFF], ..Default::default() }
    }

    fn names(target: &ControlsConfig, live: &ControlsConfig) -> Vec<String> {
        let (first, rest) = plan(target, live);
        first.into_iter().chain(rest).map(|(n, _)| n).collect()
    }

    /// Two buttons swap their pins while a display takes a third one's: every
    /// slot lets go first, the display comes before the buttons.
    #[test]
    fn slots_let_go_of_their_pins_first() {
        let live = ControlsConfig { bindings: vec![slot(1, 2), slot(1, 3), slot(1, 4)], ..Default::default() };
        let target = ControlsConfig { bindings: vec![slot(1, 3), slot(1, 2), slot(ty::DISPLAY, 4)], ..Default::default() };
        assert_eq!(names(&target, &live), [
            "Clearing control surface slot 1", "Clearing control surface slot 2", "Clearing control surface slot 3",
            "Control surface slot 3", "Control surface slot 1", "Control surface slot 2",
        ]);
    }

    /// The firmware fills in its first four pages when a display is attached to
    /// a device without any, so an empty one is written too.
    #[test]
    fn a_new_display_leaves_none_of_the_firmwares_pages() {
        let live = ControlsConfig { bindings: vec![slot(0, 0)], display: Some(DisplayConfig::default()), pages: vec![DisplayPage::default(); 6], ..Default::default() };
        let mut target = ControlsConfig { bindings: vec![slot(ty::DISPLAY, 4)], ..live.clone() };
        target.pages[0].flags = PAGE_ACTIVE;
        assert_eq!(names(&target, &live), [
            "Control surface slot 1", "Display settings", "Display page 1", "Display page 2", "Display page 3", "Display page 4",
        ]);
        // With a page there already, none are filled in
        let mut paged = live.clone();
        paged.pages[0].flags = PAGE_ACTIVE;
        assert_eq!(names(&target, &paged), ["Control surface slot 1"]);
    }

    /// Same type and pins: written over, so an auxiliary output keeps its state.
    #[test]
    fn only_what_differs_is_written() {
        let aux = Binding { off_delay: 5, ..slot(ty::AUX_OUT, 7) };
        let live = ControlsConfig {
            bindings: vec![slot(ty::AUX_OUT, 7), slot(1, 2)],
            names: vec!["Fan".into(), String::new()],
            ir: vec![IrCommand::default(); 2],
            macros: vec![Macro::default(); 2],
            display: Some(DisplayConfig::default()),
            pages: vec![DisplayPage::default(); 2],
            ..Default::default()
        };
        assert!(names(&live, &live).is_empty());
        let mut target = live.clone();
        target.bindings[0] = aux;
        target.bindings[1] = Binding::default();
        target.names[1] = "Key".into();
        target.ir[1].code = 9;
        target.display = Some(DisplayConfig { brightness: 3, ..Default::default() });
        target.pages[1].noun = 4;
        assert_eq!(names(&target, &live), [
            "Clearing control surface slot 2", "Control surface slot 1", "Name of control surface slot 2",
            "IR remote command 2", "Display settings", "Display page 2",
        ]);
    }
}
