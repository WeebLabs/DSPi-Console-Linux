//! Control surface records of a backup, and what of them a device can take
//! (macOS `ControlSurfaceSavedRecords.swift`, `CsRestorePlan`). Pure: the
//! engine writes the result with `CsIo::write_controls`, as Undo does.
//!
//! Records from before `CHANNEL_MASK_CAPS` have the same lengths as today's but
//! another layout, and name one channel or a channel group, so the file's
//! `capsVersion` alone decides how they are read.

use super::document::{unhex, ControlSurfacesBlock};
use crate::cs::automation::{Term, Trigger};
use crate::cs::catalog::{is_watchable, noun, KIND_CONTINUOUS, KIND_ENUM, PAGE_LABELS};
use crate::cs::config::ControlsConfig;
use crate::cs::{target, ty, Binding, AUTOMATION_CAPS, CsState, DisplayConfig, DisplayPage, IrCommand, Macro, MacroStep, NounDesc, CS_MAX_STEPS};

pub const CHANNEL_MASK_CAPS: i64 = crate::cs::CHANNEL_MASK_CAPS as i64;

const FLAG_MATCH_ABS: u8 = 0x40;
const FLAG_REQUIRE_ALL: u8 = 0x80;
pub(crate) const PAGE_ACTIVE: u8 = 0x01;
/// In an old record's flags: `target` is a group. In an old page's: 0x02.
const OLD_GROUP: u8 = 0x20;
const OLD_PAGE_GROUP: u8 = 0x02;
/// What fits a page label besides its NUL.
const PAGE_LABEL_MAX: usize = 18;
const NAME_MAX: usize = 31;

/// As much of `s` as fits in `max` bytes, whole characters only.
pub fn fit_text(s: &str, max: usize) -> &str {
    let mut n = s.len().min(max);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// A name as the device will hold it.
pub fn fit_name(name: &str) -> String {
    fit_text(name, NAME_MAX).to_string()
}

// ── Reading the file's records ──────────────────────────────────────

/// One record with its channels in the saving device's numbering. The mask is
/// wider than the wire's: an old record can name channel 17.
#[derive(Clone, Debug, Default, PartialEq)]
struct Saved<T> {
    record: T,
    targets: u32,
    /// An old record whose group was empty or did not suit its function.
    lost_group: bool,
}

impl<T> Saved<T> {
    fn new(record: T, targets: u16) -> Self {
        Saved { record, targets: targets as u32, lost_group: false }
    }
}

#[derive(Clone, Debug, Default)]
struct SavedMacro {
    name: String,
    /// As many as the macro runs.
    steps: Vec<Saved<MacroStep>>,
}

#[derive(Default)]
struct Records {
    bindings: Vec<Saved<Binding>>,
    ir: Vec<Saved<IrCommand>>,
    macros: Vec<SavedMacro>,
    triggers: Vec<Trigger>,
    pages: Vec<Saved<DisplayPage>>,
}

/// False for a file from an unreleased build that wrote caps 27 with the old
/// layouts. Its group list gives it away; reading on would misread it.
pub fn is_readable(b: &ControlSurfacesBlock) -> bool {
    b.caps_version < CHANNEL_MASK_CAPS || b.groups.as_ref().is_none_or(Vec::is_empty)
}

fn parse<T: Default>(hex: &str, parse: impl Fn(&[u8]) -> Option<T>) -> T {
    unhex(hex).and_then(|b| parse(&b)).unwrap_or_default()
}

fn records(b: &ControlSurfacesBlock, nouns: &[NounDesc]) -> Records {
    if b.caps_version < CHANNEL_MASK_CAPS {
        return OldRecords::new(b, nouns).read(b);
    }
    Records {
        bindings: b.bindings.iter().map(|h| parse(h, Binding::parse)).map(|r| Saved::new(r, r.targets)).collect(),
        ir: b.ir_commands.iter().map(|h| parse(h, IrCommand::parse)).map(|r| Saved::new(r, r.targets)).collect(),
        macros: b.macros.iter().map(|h| parse(h, Macro::parse))
            .map(|m| SavedMacro { name: m.name, steps: m.steps.into_iter().map(|s| Saved::new(s, s.targets)).collect() })
            .collect(),
        triggers: b.automations.iter().map(|h| parse(h, Trigger::parse)).collect(),
        pages: b.display_pages.iter().map(|h| parse(h, DisplayPage::parse))
            .map(|r| { let t = r.targets; Saved::new(r, t) }).collect(),
    }
}

/// A 40-byte channel group, its mask in the numbering of `kind`.
struct Group {
    kind: u8,
    mask: u32,
    name: String,
}

/// The layouts used before `CHANNEL_MASK_CAPS`, read as the firmware's own
/// flash migration reads them.
struct OldRecords<'a> {
    groups: Vec<Option<Group>>,
    nouns: &'a [NounDesc],
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn i16_at(b: &[u8], o: usize) -> i16 {
    u16_at(b, o) as i16
}
fn text_at(b: &[u8]) -> String {
    String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]).into_owned()
}

impl<'a> OldRecords<'a> {
    fn new(b: &ControlSurfacesBlock, nouns: &'a [NounDesc]) -> Self {
        let group = |h: &String| {
            let d = unhex(h).filter(|d| d.len() >= 40 && d[1..4] == [0, 0, 0])?;
            Some(Group { kind: d[0], mask: u32::from_le_bytes([d[4], d[5], d[6], d[7]]), name: text_at(&d[8..40]) })
        };
        OldRecords { groups: b.groups.iter().flatten().map(group).collect(), nouns }
    }

    fn read(&self, b: &ControlSurfacesBlock) -> Records {
        let bytes = |h: &String, len: usize| unhex(h).filter(|d| d.len() >= len);
        Records {
            bindings: b.bindings.iter().map(|h| bytes(h, 24).map(|d| self.binding(&d)).unwrap_or_default()).collect(),
            ir: b.ir_commands.iter().map(|h| bytes(h, 16).map(|d| self.ir(&d)).unwrap_or_default()).collect(),
            macros: b.macros.iter().map(|h| bytes(h, 132).map(|d| self.mac(&d)).unwrap_or_default()).collect(),
            triggers: vec![],
            pages: b.display_pages.iter().map(|h| bytes(h, 4).map(|d| self.page(&d)).unwrap_or_default()).collect(),
        }
    }

    fn wrap<T>(&self, record: T, noun: u8, target: u8, grouped: bool) -> Saved<T> {
        let Some(nd) = self.nouns.get(noun as usize).filter(|n| n.target_kind != target::NONE) else {
            return Saved { record, targets: 0, lost_group: false };
        };
        if !grouped {
            return Saved { record, targets: if target < 32 { 1 << target } else { 0 }, lost_group: false };
        }
        let suits = |g: &&Group| {
            g.mask != 0 && (g.kind == nd.target_kind || (g.kind == target::DSP_CH && nd.target_kind == target::DSP_BAND))
        };
        match self.groups.get(target as usize).and_then(Option::as_ref).filter(suits) {
            Some(g) => Saved { record, targets: g.mask, lost_group: false },
            None => Saved { record, targets: 0, lost_group: true },
        }
    }

    /// event 6, target 7, index 8, brightness 9, values 10-17, delays 18-21, extras 22
    fn binding(&self, d: &[u8]) -> Saved<Binding> {
        let b = Binding {
            kind: d[0], noun: d[1], action: d[2], flags: d[3] & !OLD_GROUP, gpio: [d[4], d[5]], targets: 0, event: d[6],
            index: d[8], base_bright: d[9], value: i16_at(d, 10), step: i16_at(d, 12), range_min: i16_at(d, 14),
            range_max: i16_at(d, 16), on_delay: u16_at(d, 18), off_delay: u16_at(d, 20), extras: d[22],
        };
        // A container leaves noun and target zero, which would otherwise read as channel 1
        if is_container(b.kind) {
            return Saved::new(b, 0);
        }
        self.wrap(b, d[1], d[7], d[3] & OLD_GROUP != 0)
    }

    /// target 3, index 4, protocol 5, value 6, step 8, code 12
    fn ir(&self, d: &[u8]) -> Saved<IrCommand> {
        let c = IrCommand {
            noun: d[0], action: d[1], flags: d[2] & !OLD_GROUP, index: d[4], targets: 0, value: i16_at(d, 6),
            step: i16_at(d, 8), protocol: d[5], code: u32::from_le_bytes([d[12], d[13], d[14], d[15]]),
        };
        self.wrap(c, d[0], d[3], d[2] & OLD_GROUP != 0)
    }

    /// Framed as today; a step's target 3, index 4, value 6, step 8, delay 10
    fn mac(&self, d: &[u8]) -> SavedMacro {
        let step = |i: usize| {
            let s = &d[36 + 12 * i..48 + 12 * i];
            if s.iter().all(|&b| b == 0) {
                return Saved::default();
            }
            let step = MacroStep { noun: s[0], action: s[1], flags: s[2] & !OLD_GROUP, index: s[4], targets: 0,
                                   value: i16_at(s, 6), step: i16_at(s, 8), pre_delay: u16_at(s, 10) };
            self.wrap(step, s[0], s[3], s[2] & OLD_GROUP != 0)
        };
        SavedMacro { name: text_at(&d[..32]), steps: (0..(d[32] as usize).min(CS_MAX_STEPS)).map(step).collect() }
    }

    /// noun, target, index, flags. A page that showed a named group keeps the
    /// title the panel drew for it.
    fn page(&self, d: &[u8]) -> Saved<DisplayPage> {
        let grouped = d[3] & OLD_PAGE_GROUP != 0;
        let mut p = DisplayPage { noun: d[0], index: d[2], targets: 0, flags: d[3] & !OLD_PAGE_GROUP, label: String::new() };
        if let Some(g) = self.groups.get(d[1] as usize).and_then(Option::as_ref).filter(|g| grouped && !g.name.is_empty()) {
            let label = PAGE_LABELS.get(d[0] as usize).copied().unwrap_or("");
            p.label = fit_text(&format!("{} {label}", g.name), PAGE_LABEL_MAX).to_string();
        }
        self.wrap(p, d[0], d[1], grouped)
    }
}

fn is_container(kind: u8) -> bool {
    [ty::IR, ty::DISPLAY, ty::AUX_OUT, ty::AUX_PWM].contains(&kind)
}

// ── What the device takes ───────────────────────────────────────────

/// What the connected firmware accepts.
#[derive(Clone, Debug, Default)]
pub struct CsCaps {
    pub caps_version: u8,
    pub max_bindings: usize,
    pub type_actions: Vec<u16>,
    pub nouns: Vec<NounDesc>,
    pub max_ir: usize,
    pub max_macros: usize,
    pub max_steps: usize,
    pub display_pages: usize,
    pub inputs: usize,
    pub outputs: usize,
}

impl CsCaps {
    pub fn of(cs: &CsState, inputs: usize, outputs: usize) -> Self {
        CsCaps {
            caps_version: cs.caps_version,
            max_bindings: cs.max_bindings as usize,
            type_actions: cs.types.iter().map(|t| t.0).collect(),
            nouns: cs.nouns.clone(),
            max_ir: cs.max_ir as usize,
            max_macros: cs.max_macros as usize,
            max_steps: cs.max_steps as usize,
            display_pages: if cs.types.len() > ty::DISPLAY as usize { (cs.display_limits.0 as usize).min(cs.pages.len()) } else { 0 },
            inputs,
            outputs,
        }
    }
    fn has_type(&self, t: u8) -> bool {
        self.type_actions.len() > t as usize
    }
    fn has_ir(&self) -> bool {
        self.max_ir > 0 && self.has_type(ty::IR)
    }
    pub fn has_automations(&self) -> bool {
        self.max_macros > 0 && self.caps_version >= AUTOMATION_CAPS
    }

    /// Targets this device has for the noun and band, at most the mask's 16.
    fn allows(&self, nd: &NounDesc, n: u8, band: u8, target: usize) -> bool {
        let count = (nd.target_count as usize).min(16);
        let limit = match nd.target_kind {
            target::INPUT_CH => count.min(self.inputs),
            target::OUTPUT_CH => count.min(self.outputs),
            target::AUX => count,
            _ => count.min(self.inputs + self.outputs),
        };
        // PEQ bands fit every channel; crossover bands only outputs, and only
        // for frequency and bypass
        let crossover = (20..20 + crate::types::MAX_XOVER_BANDS as u8).contains(&band) && target >= self.inputs
            && (n == noun::FILTER_FREQ || n == noun::FILTER_BYPASS);
        target < limit && (nd.target_kind != target::DSP_BAND || band < 10 || crossover)
    }

    /// Why a function and action cannot be written here.
    fn noun_problem(&self, n: u8, action: u8) -> Option<&'static str> {
        match self.nouns.get(n as usize) {
            None => Some("its function is not supported by this firmware"),
            Some(nd) if !nd.is_bindable() => Some("its function is not available on this device"),
            Some(nd) if action > 15 || nd.actions & 1 << action == 0 => Some("its action is not supported for that function"),
            _ => None,
        }
    }

    /// Why a whole binding cannot be written here.
    fn binding_problem(&self, b: &Binding) -> Option<&'static str> {
        let Some(actions) = self.type_actions.get(b.kind as usize) else {
            return Some("its component type is not supported by this firmware");
        };
        match b.kind {
            ty::IR => (!self.has_ir()).then_some("this firmware has no IR receiver support"),
            ty::DISPLAY => None,
            ty::AUX_OUT | ty::AUX_PWM => {
                (!self.has_type(ty::AUX_PWM)).then_some("auxiliary outputs are not supported by this firmware")
            }
            _ if b.action > 15 || actions & 1 << b.action == 0 => Some("its action is not supported for that component"),
            _ => self.noun_problem(b.noun, b.action).or_else(|| {
                (b.noun == noun::MACRO && b.value as i64 >= self.max_macros as i64)
                    .then_some("the automation it runs is not available on this device")
            }),
        }
    }

    /// Why an event or condition cannot be written here, its channels aside.
    fn term_problem(&self, t: &Term) -> Option<&'static str> {
        if !is_watchable(t.noun as usize, &self.nouns) {
            return Some("a function it reads is not available on this device");
        }
        let nd = &self.nouns[t.noun as usize];
        let fits = match nd.kind {
            KIND_CONTINUOUS => (nd.min..=nd.max).contains(&t.value),
            KIND_ENUM => t.value >= 0 && t.value < nd.enum_count as i16,
            _ => t.value == 0 || t.value == 1,
        };
        (!fits).then_some("a value it compares with is not available on this device")
    }
}

/// The records to write, fitted to the device, and what was left out.
#[derive(Clone, Debug, Default)]
pub struct CsRestorePlan {
    /// `armed` is left to the engine, which knows whether it paused them.
    pub config: ControlsConfig,
    pub skipped: Vec<String>,
}

fn skip(list: &mut Vec<String>, line: String) {
    if !list.contains(&line) {
        list.push(line);
    }
}

/// Fits channels: from the saving device's numbers to this one's.
struct Fit<'a> {
    caps: &'a CsCaps,
    saved_inputs: usize,
    skipped: Vec<String>,
}

impl Fit<'_> {
    /// The record's channels here, or why none fit. Channels the device lacks,
    /// or that its band does not suit, are dropped and named.
    fn targets<T>(&mut self, s: &Saved<T>, n: u8, band: u8, name: &str) -> Result<u16, String> {
        let nd = &self.caps.nouns[n as usize];
        if nd.target_kind == target::NONE {
            return Ok(0);
        }
        if s.lost_group {
            return Err("its channel group was empty or did not suit the function".into());
        }
        if s.targets == 0 {
            return Err("it has no channels selected".into());
        }
        let (mut kept, mut dropped) = (0u16, Vec::new());
        for t in (0..32usize).filter(|t| s.targets & 1 << t != 0) {
            let (here, text) = match nd.target_kind {
                target::AUX => (Some(t), format!("Aux {}", t + 1)),
                target::INPUT_CH => (Some(t), format!("In {}", t + 1)),
                target::OUTPUT_CH => (Some(t), format!("Out {}", t + 1)),
                _ if t < self.saved_inputs => (Some(t).filter(|t| *t < self.caps.inputs), format!("In {}", t + 1)),
                _ => (Some(t - self.saved_inputs + self.caps.inputs), format!("Out {}", t - self.saved_inputs + 1)),
            };
            match here.filter(|h| self.caps.allows(nd, n, band, *h)) {
                Some(h) => kept |= 1 << h,
                None => dropped.push(text),
            }
        }
        let dropped = dropped.join(", ");
        if kept == 0 {
            return Err(format!("{dropped} not available on this device"));
        }
        if !dropped.is_empty() {
            skip(&mut self.skipped, format!("{name}: {dropped} (not available on this device)"));
        }
        Ok(kept)
    }

    fn skip(&mut self, line: String) {
        skip(&mut self.skipped, line);
    }
}

/// Fit a backup's controls to a device. `saved_inputs` is the input count of
/// the device that made the backup; None means the same as this one.
pub fn build(block: &ControlSurfacesBlock, caps: &CsCaps, saved_inputs: Option<usize>) -> CsRestorePlan {
    if !is_readable(block) || (caps.caps_version as i64) < CHANNEL_MASK_CAPS {
        return CsRestorePlan { skipped: vec!["Control surfaces (not supported by this firmware)".into()], ..Default::default() };
    }
    let saved = records(block, &caps.nouns);
    let mut fit = Fit { caps, saved_inputs: saved_inputs.unwrap_or(caps.inputs), skipped: vec![] };
    let named = |kind: &str, i: usize, name: &str| {
        if name.is_empty() { format!("{kind} {}", i + 1) } else { format!("{kind} {} \"{name}\"", i + 1) }
    };

    let mut bindings = vec![Binding::default(); caps.max_bindings];
    for (slot, s) in saved.bindings.iter().enumerate().filter(|(_, s)| s.record.kind != 0) {
        let label = named("Control surface slot", slot, block.names.get(slot).map_or("", String::as_str));
        if slot >= caps.max_bindings {
            fit.skip(format!("{label} (this device has {} slots)", caps.max_bindings));
            continue;
        }
        let mut b = s.record;
        if let Some(why) = caps.binding_problem(&b) {
            fit.skip(format!("{label} ({why})"));
            continue;
        }
        if b.kind != ty::AUX_OUT && b.kind != ty::AUX_PWM {
            b.extras = 0;
        }
        b.targets = 0;
        if !is_container(b.kind) {
            match fit.targets(s, b.noun, b.index, &label) {
                Ok(t) => b.targets = t,
                Err(why) => {
                    fit.skip(format!("{label} ({why})"));
                    continue;
                }
            }
            // The device takes these with two channels or more
            if b.targets.count_ones() < 2 {
                b.flags &= !(FLAG_MATCH_ABS | FLAG_REQUIRE_ALL);
            }
        }
        bindings[slot] = b;
    }

    let mut ir = vec![IrCommand::default(); if caps.has_ir() { caps.max_ir } else { 0 }];
    for (i, s) in saved.ir.iter().enumerate().filter(|(_, s)| s.record.protocol != 0) {
        let name = format!("IR remote command {}", i + 1);
        if !caps.has_ir() {
            fit.skip("IR remote commands (this firmware has no IR receiver support)".into());
            break;
        }
        if i >= ir.len() {
            fit.skip(format!("{name} (this device has {} IR commands)", ir.len()));
            continue;
        }
        let c = s.record;
        let problem = caps.noun_problem(c.noun, c.action).map(String::from);
        match problem.map_or_else(|| fit.targets(s, c.noun, c.index, &name), Err) {
            Ok(targets) => ir[i] = IrCommand { targets, ..c },
            Err(why) => fit.skip(format!("{name} ({why})")),
        }
    }

    let mut macros = vec![Macro::default(); caps.max_macros];
    for (i, m) in saved.macros.iter().enumerate().filter(|(_, m)| !m.steps.is_empty() || !m.name.is_empty()) {
        let name = named("Automation", i, &m.name);
        if i >= caps.max_macros || caps.max_steps == 0 {
            fit.skip(if caps.max_macros == 0 {
                "Automations (not supported by this firmware)".into()
            } else {
                format!("{name} (this device has {} automations)", caps.max_macros)
            });
            continue;
        }
        if m.steps.len() > caps.max_steps {
            fit.skip(format!("{name}: actions after {n} (this device allows {n})", n = caps.max_steps));
        }
        let mut steps = vec![MacroStep::default(); m.steps.len().min(caps.max_steps)];
        for (n, s) in m.steps.iter().take(caps.max_steps).enumerate().filter(|(_, s)| s.record != MacroStep::default()) {
            let step = s.record;
            let problem = if step.noun == noun::MACRO {
                Some("an automation cannot run another automation")
            } else {
                caps.noun_problem(step.noun, step.action)
            };
            let fitted = problem.map(String::from)
                .map_or_else(|| fit.targets(s, step.noun, step.index, &format!("{name} action {}", n + 1)), Err);
            match fitted {
                Ok(targets) => steps[n] = MacroStep { targets, ..step },
                Err(why) => fit.skip(format!("{name}: action {} was left empty ({why})", n + 1)),
            }
        }
        macros[i] = Macro { name: m.name.clone(), steps };
    }

    // One with a term that does not fit is left out whole: the rest would
    // start at other times. A term may lose channels; that is reported.
    let mut triggers = vec![Trigger::default(); if caps.has_automations() { caps.max_macros } else { 0 }];
    for (i, t) in saved.triggers.iter().enumerate().filter(|(_, t)| **t != Trigger::default()) {
        if !caps.has_automations() {
            fit.skip("Triggers and conditions of automations (not supported by this firmware)".into());
            break;
        }
        let name = format!("Triggers and conditions of automation {}", i + 1);
        if i >= caps.max_macros {
            fit.skip(format!("{name} (this device has {} automations)", caps.max_macros));
            continue;
        }
        match fit_trigger(&mut fit, t, &name) {
            Ok(t) => triggers[i] = t,
            Err(why) => fit.skip(format!("{name} ({why})")),
        }
    }

    let (mut display, mut pages) = (None, Vec::new());
    if caps.has_type(ty::DISPLAY) {
        display = block.display_config.as_deref().and_then(unhex).filter(|d| d.len() >= 12).map(|d| DisplayConfig::parse(&d));
        pages = vec![DisplayPage::default(); caps.display_pages];
        for (i, s) in saved.pages.iter().enumerate().filter(|(_, s)| s.record.flags & PAGE_ACTIVE != 0) {
            let name = format!("Display page {}", i + 1);
            if i >= caps.display_pages {
                fit.skip(format!("{name} (this device has {} pages)", caps.display_pages));
                continue;
            }
            let p = &s.record;
            if !caps.nouns.get(p.noun as usize).is_some_and(NounDesc::is_displayable) {
                fit.skip(format!("{name} (its value is not available on this device)"));
                continue;
            }
            match fit.targets(s, p.noun, p.index, &name) {
                Ok(targets) => pages[i] = DisplayPage { targets, ..p.clone() },
                Err(why) => fit.skip(format!("{name} ({why})")),
            }
        }
    } else if saved.pages.iter().any(|p| p.record.flags & PAGE_ACTIVE != 0)
        || saved.bindings.iter().any(|b| b.record.kind == ty::DISPLAY)
    {
        fit.skip("I2C display and its pages (not supported by this firmware)".into());
    }

    let names = (0..caps.max_bindings).map(|i| block.names.get(i).map(|n| fit_name(n)).unwrap_or_default()).collect();
    CsRestorePlan {
        config: ControlsConfig { bindings, names, ir, macros, triggers, armed: None, display, pages },
        skipped: fit.skipped,
    }
}

fn fit_trigger(fit: &mut Fit, saved: &Trigger, name: &str) -> Result<Trigger, String> {
    let mut out = saved.clone();
    let parts: [(&mut [Term], &str); 2] = [(&mut out.events, "trigger"), (&mut out.conditions, "condition")];
    for (terms, what) in parts {
        for (n, t) in terms.iter_mut().enumerate().filter(|(_, t)| t.op != 0) {
            if let Some(why) = fit.caps.term_problem(t) {
                return Err(why.into());
            }
            t.targets = fit.targets(&Saved::new(*t, t.targets), t.noun, t.index, &format!("{name}, {what} {}", n + 1))?;
            if t.targets.count_ones() < 2 {
                t.flags &= !FLAG_REQUIRE_ALL;
            }
        }
    }
    Ok(out)
}

/// A backup with nothing set in it: zero-filled hex is an empty record in
/// either layout.
pub fn is_empty(b: &ControlSurfacesBlock) -> bool {
    [&b.bindings, &b.ir_commands, &b.macros, &b.automations, &b.display_pages]
        .into_iter().flatten().all(|h| h.chars().all(|c| c == '0'))
}
