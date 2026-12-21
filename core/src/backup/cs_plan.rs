//! Turning a device's Control Surfaces tables into a backup section and back
//! (the Windows Console's `DeviceBackupCsPlan`). Pure: the service reads and
//! writes the device, this decides what.

use std::collections::BTreeMap;

use super::cs_wire::{self as w, action, flags, kind, target, ty, unit, Binding, DisplayCfg, DisplayPage, Group,
                     IrCommand, Macro, MacroStep, NounDesc};
use super::document::*;

/// The Control Surfaces tables as read from a device: what a backup
/// captures, and what a restore compares against.
#[derive(Clone, Debug, Default)]
pub struct CsDeviceTables {
    pub caps: w::CapsHeader,
    pub nouns: Vec<Option<NounDesc>>,
    pub bindings: Vec<Binding>,
    pub names: Vec<String>,
    /// None when the firmware has no IR commands.
    pub ir_commands: Option<Vec<IrCommand>>,
    /// None before caps v9.
    pub groups: Option<Vec<Group>>,
    pub macros: Option<Vec<Macro>>,
    /// None without display support.
    pub display_cfg: Option<DisplayCfg>,
    pub display_pages: Option<Vec<DisplayPage>>,
    pub dirty: bool,
}

/// What the target firmware offers, read from its caps.
#[derive(Clone, Debug, Default)]
pub struct CsTargetInfo {
    pub caps: w::CapsHeader,
    pub nouns: Vec<Option<NounDesc>>,
    /// The display's own page limit (CS.DISPLAY_CAPS); 0 when unknown.
    pub display_max_pages: usize,
    /// The display settings the device has now, which a setting the backup
    /// leaves out keeps; None when unknown (the defaults then).
    pub current_display_cfg: Option<DisplayCfg>,
}

impl CsTargetInfo {
    pub fn caps_version(&self) -> i64 {
        self.caps.caps_version as i64
    }
    pub fn slot_count(&self) -> usize {
        (self.caps.max_bindings as usize).min(w::MAX_BINDINGS)
    }
    pub fn ir_supported(&self) -> bool {
        self.caps.max_ir_commands > 0 && self.caps.type_count > ty::IR
    }
    pub fn ir_count(&self) -> usize {
        if self.ir_supported() { (self.caps.max_ir_commands as usize).min(w::MAX_IR_COMMANDS) } else { 0 }
    }
    pub fn groups_supported(&self) -> bool {
        self.caps.has_groups_and_macros()
    }
    pub fn group_count(&self) -> usize {
        if self.groups_supported() { (self.caps.max_groups as usize).min(w::MAX_GROUPS) } else { 0 }
    }
    pub fn macro_count(&self) -> usize {
        if self.groups_supported() { (self.caps.max_macros as usize).min(w::MAX_MACROS) } else { 0 }
    }
    pub fn macro_step_count(&self) -> usize {
        if self.groups_supported() { (self.caps.max_macro_steps as usize).min(w::MAX_MACRO_STEPS) } else { 0 }
    }
    pub fn display_supported(&self) -> bool {
        self.caps.has_display()
    }
    pub fn page_count(&self) -> usize {
        if !self.display_supported() {
            0
        } else if self.display_max_pages > 0 {
            self.display_max_pages.min(w::MAX_DISPLAY_PAGES)
        } else {
            w::MAX_DISPLAY_PAGES
        }
    }
    /// An IR command may address a group (caps v10, with the display).
    pub fn ir_groups_supported(&self) -> bool {
        self.display_supported() && self.groups_supported()
    }
    pub fn has_type(&self, t: i64) -> bool {
        t > 0 && t < self.caps.type_count as i64 && (t as usize) < self.caps.types.len()
    }
    /// A type's descriptor; all zero (no actions) past the table.
    pub fn type_desc(&self, t: u8) -> w::TypeDesc {
        self.caps.types.get(t as usize).copied().unwrap_or_default()
    }
    pub fn noun(&self, n: i64) -> Option<&NounDesc> {
        if n >= 0 { self.nouns.get(n as usize).and_then(Option::as_ref) } else { None }
    }
    /// Channels a group of this kind may hold: the widest target count any
    /// noun of that space advertises.
    pub fn channel_count(&self, k: u8) -> usize {
        let mut max = 0;
        for nd in self.nouns.iter().flatten() {
            if !nd.is_available() {
                continue;
            }
            let nk = if nd.target_kind == target::DSP_BAND { target::DSP_CH } else { nd.target_kind };
            if nk == k && nd.target_count as usize > max {
                max = nd.target_count as usize;
            }
        }
        max
    }
    pub fn from_tables(t: &CsDeviceTables, display_max_pages: usize) -> Self {
        CsTargetInfo {
            caps: t.caps.clone(),
            nouns: t.nouns.clone(),
            current_display_cfg: t.display_cfg.clone(),
            display_max_pages: if display_max_pages > 0 {
                display_max_pages
            } else {
                t.display_pages.as_ref().map_or(0, Vec::len)
            },
        }
    }
}

/// What a Control Surfaces restore writes, every table sized for the target
/// and encoded for its caps version. A None table is left alone.
#[derive(Clone, Debug, Default)]
pub struct CsRestorePlan {
    pub bindings: Option<Vec<Binding>>,
    pub names: Option<Vec<String>>,
    pub ir_commands: Option<Vec<IrCommand>>,
    pub groups: Option<Vec<Group>>,
    pub macros: Option<Vec<Macro>>,
    pub display_cfg: Option<DisplayCfg>,
    pub display_pages: Option<Vec<DisplayPage>>,
    /// The words a report uses for each target slot.
    pub slot_labels: Vec<String>,
    pub skipped: Vec<String>,
}

const PREFIX: &str = "Control Surfaces, ";

// ── Capture ─────────────────────────────────────────────────────────

pub fn capture(t: &CsDeviceTables) -> BackupControlSurfaces {
    let mut cs = BackupControlSurfaces {
        caps_version: t.caps.caps_version as i64,
        had_unsaved_changes: t.dirty,
        slots: Some(Vec::new()),
        ..Default::default()
    };
    let slots = (t.caps.max_bindings as usize).min(w::MAX_BINDINGS).min(t.bindings.len());
    for s in 0..slots {
        let b = &t.bindings[s];
        let name = t.names.get(s).cloned().unwrap_or_default();
        if !b.is_configured() && name.is_empty() {
            continue;
        }
        cs.slots.as_mut().unwrap().push(BackupCsSlot {
            slot: s as i64,
            name: if name.is_empty() { None } else { Some(name) },
            control: if b.is_configured() { Some(capture_control(b, &t.nouns)) } else { None },
        });
    }
    if let Some(ir) = &t.ir_commands {
        let mut list = Vec::new();
        for (i, c) in ir.iter().enumerate() {
            if !c.is_configured() {
                continue;
            }
            list.push(BackupCsIrCommand {
                act: fill_action(c.noun, c.action, c.flags, c.target, c.index, c.value, c.step, noun_unit(c.noun as i64, &t.nouns)),
                slot: i as i64,
                protocol: c.proto as i64,
                code: c.code,
            });
        }
        cs.ir_commands = Some(list);
    }
    if let Some(groups) = &t.groups {
        let mut list = Vec::new();
        for (g, grp) in groups.iter().enumerate() {
            if !grp.is_configured() {
                continue;
            }
            list.push(BackupCsGroup {
                slot: g as i64,
                kind: grp.kind as i64,
                channels: Some((0..32).filter(|ch| grp.member_mask & (1u32 << ch) != 0).collect()),
                name: if grp.name.is_empty() { None } else { Some(grp.name.clone()) },
            });
        }
        cs.groups = Some(list);
    }
    if let Some(macros) = &t.macros {
        let mut list = Vec::new();
        for (m, mac) in macros.iter().enumerate() {
            if !mac.is_configured() {
                continue;
            }
            let steps = mac
                .steps
                .iter()
                .take(mac.step_count as usize)
                .map(|st| BackupCsMacroStep {
                    act: fill_action(st.noun, st.action, st.flags, st.target, st.index, st.value, st.step, noun_unit(st.noun as i64, &t.nouns)),
                    delay_seconds: st.pre_delay as f64 * w::MACRO_DELAY_UNIT_SECONDS,
                })
                .collect();
            list.push(BackupCsMacro {
                slot: m as i64,
                name: if mac.name.is_empty() { None } else { Some(mac.name.clone()) },
                steps: Some(steps),
            });
        }
        cs.macros = Some(list);
    }
    if let Some(cfg) = &t.display_cfg {
        let mut d = BackupCsDisplay {
            mode: Some(cfg.mode as i64),
            home_page: Some(cfg.home_page as i64),
            dwell_seconds: Some(tenths(cfg.dwell)),
            overlay_seconds: Some(tenths(cfg.overlay_hold)),
            brightness: Some(cfg.brightness as i64),
            overlay_any: Some(cfg.has_flag(w::display_cfg_flags::OVERLAY_ANY)),
            edit_gated: Some(cfg.has_flag(w::display_cfg_flags::EDIT_GATED)),
            label_align: Some(cfg.label_align() as i64),
            value_align: Some(cfg.value_align() as i64),
            edit_timeout_seconds: Some(tenths(cfg.edit_timeout)),
            scroll_step_ms: Some(cfg.scroll_step as i64 * 10),
            pages: Some(Vec::new()),
        };
        if let Some(pages) = &t.display_pages {
            for (p, pg) in pages.iter().enumerate() {
                if !pg.is_active() {
                    continue;
                }
                d.pages.as_mut().unwrap().push(BackupCsDisplayPage {
                    slot: p as i64,
                    noun: pg.noun as i64,
                    target: pg.target as i64,
                    index: pg.index as i64,
                    grouped: pg.is_grouped(),
                    large: pg.is_large(),
                    bar: pg.has_bar(),
                });
            }
        }
        cs.display = Some(d);
    }
    cs
}

fn capture_control(b: &Binding, nouns: &[Option<NounDesc>]) -> BackupCsControl {
    let u = binding_unit(b.ty, b.noun as i64, nouns);
    let no_range = b.range_min == 0 && b.range_max == 0;
    BackupCsControl {
        act: fill_action(b.noun, b.action, b.flags, b.target, b.index, b.value, b.step, u),
        ty: b.ty as i64,
        pin: b.gpio0 as i64,
        pin2: if b.gpio1 == w::GPIO_UNUSED { None } else { Some(b.gpio1 as i64) },
        event: b.event as i64,
        brightness: b.base_bright as i64,
        range_min: if no_range { None } else { Some(w::decode_value(b.range_min, u)) },
        range_max: if no_range { None } else { Some(w::decode_value(b.range_max, u)) },
        on_delay_seconds: tenths(b.on_delay),
        off_delay_seconds: tenths(b.off_delay),
        extras: b.extras as i64,
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_action(noun: u8, act: u8, fl: u8, tg: u8, index: u8, value: i16, step: i16, u: u8) -> BackupCsAction {
    BackupCsAction {
        noun: noun as i64,
        action: act as i64,
        flags: fl as i64,
        target: tg as i64,
        index: index as i64,
        unit: u as i64,
        value: w::decode_value(value, u),
        step: if step == 0 { None } else { Some(w::decode_step(step, u)) },
    }
}

/// The unit a binding's value fields are in. The container types carry no
/// noun, so theirs are fixed: a dimmable aux output's boot level is 8.8
/// percent, the rest (the display's address) plain numbers.
pub fn binding_unit(t: u8, noun: i64, nouns: &[Option<NounDesc>]) -> u8 {
    match t {
        ty::AUX_PWM => unit::PERCENT,
        ty::IR | ty::DISPLAY | ty::AUX_OUT => unit::NONE,
        _ => noun_unit(noun, nouns),
    }
}

fn noun_unit(noun: i64, nouns: &[Option<NounDesc>]) -> u8 {
    if noun >= 0 {
        if let Some(Some(nd)) = nouns.get(noun as usize) {
            return nd.unit;
        }
    }
    unit::NONE
}

fn is_container(t: i64) -> bool {
    matches!(t, 7..=10)
}

fn tenths(raw: u16) -> f64 {
    raw as f64 / 10.0
}

fn from_tenths(seconds: f64) -> u16 {
    w::round_even(seconds * 10.0).clamp(0.0, u16::MAX as f64) as u16
}

// ── Restore ─────────────────────────────────────────────────────────

/// Plan a restore of `backup` onto a device offering `target`. Everything the
/// target can't hold is left out and named in `skipped`.
pub fn build(backup: &BackupControlSurfaces, target: &CsTargetInfo) -> CsRestorePlan {
    let mut skipped: Vec<String> = Vec::new();

    // Groups first: bindings, remote buttons, steps and pages check against them.
    let mut groups: Option<Vec<Group>> = None;
    if let Some(list) = &backup.groups {
        if !target.groups_supported() {
            if !list.is_empty() {
                skipped.push(format!("{PREFIX}target groups (not supported by this firmware)"));
            }
        } else {
            let mut gs = vec![Group::cleared(); target.group_count()];
            for g in last(list, |g| g.slot) {
                let subject = group_subject(g.slot, g.name.as_deref());
                if g.slot < 0 || g.slot as usize >= gs.len() {
                    skipped.push(line(&subject, &format!("this firmware holds {} groups", gs.len())));
                    continue;
                }
                if !matches!(g.kind, 1..=3) {
                    skipped.push(line(&subject, "its kind of channel is not known to this firmware"));
                    continue;
                }
                let count = target.channel_count(g.kind as u8).min(32) as i64;
                let mut channels: Vec<i64> = Vec::new();
                for &c in g.channels.iter().flatten() {
                    if (0..32).contains(&c) && !channels.contains(&c) {
                        channels.push(c);
                    }
                }
                let missing: Vec<i64> = channels.iter().copied().filter(|&c| c >= count).collect();
                let mask = channels.iter().filter(|&&c| c < count).fold(0u32, |m, &c| m | 1u32 << c);
                if mask == 0 {
                    skipped.push(line(&subject, "none of its channels are on this device"));
                    continue;
                }
                if !missing.is_empty() {
                    let list = missing.iter().map(|c| (c + 1).to_string()).collect::<Vec<_>>().join(", ");
                    skipped.push(line(&subject, &format!("channels {list} are not on this device and were left out")));
                }
                gs[g.slot as usize] = Group { kind: g.kind as u8, member_mask: mask, name: g.name.clone().unwrap_or_default() };
            }
            groups = Some(gs);
        }
    }
    let group_ok = |idx: i64| -> bool {
        groups.as_ref().is_some_and(|gs| idx >= 0 && (idx as usize) < gs.len() && gs[idx as usize].is_configured())
    };

    // Slots: containers first, since the aux nouns check what their target slot holds.
    let mut bindings: Option<Vec<Binding>> = None;
    let mut names: Option<Vec<String>> = None;
    let mut labels: Vec<String> = (0..target.slot_count()).map(|s| format!("control {}", s + 1)).collect();
    if let Some(list) = &backup.slots {
        let n = target.slot_count();
        let mut bs = vec![Binding::cleared(); n];
        let mut ns = vec![String::new(); n];
        let slots = last(list, |s| s.slot);
        for s in &slots {
            let subject = slot_subject(s);
            if s.slot < 0 || s.slot as usize >= n {
                skipped.push(line(&subject, &format!("this firmware has {n} control slots")));
                continue;
            }
            labels[s.slot as usize] = subject;
            // As the device will hold it (31 UTF-8 bytes), so the read-back compares like with like.
            ns[s.slot as usize] = w::fit_name(s.name.as_deref().unwrap_or(""));
        }
        let mut ordered: Vec<&&BackupCsSlot> =
            slots.iter().filter(|s| s.control.is_some() && s.slot >= 0 && (s.slot as usize) < n).collect();
        // A stable sort, as LINQ's OrderBy.
        ordered.sort_by_key(|s| if is_container(s.control.as_ref().unwrap().ty) { 0 } else { 1 });
        for s in ordered {
            let c = s.control.as_ref().unwrap();
            let slot = s.slot as usize;
            match encode_control(c, target, &group_ok, &bs) {
                Ok((b, dropped)) => {
                    bs[slot] = b;
                    for d in dropped {
                        skipped.push(line(&labels[slot], &d));
                    }
                }
                Err(reason) => skipped.push(line(&labels[slot], &reason)),
            }
        }
        bindings = Some(bs);
        names = Some(ns);
    }

    let mut ir: Option<Vec<IrCommand>> = None;
    if let Some(list) = &backup.ir_commands {
        if !target.ir_supported() {
            if !list.is_empty() {
                skipped.push(format!("{PREFIX}IR remote buttons (not supported by this firmware)"));
            }
        } else {
            let mut cmds = vec![IrCommand::default(); target.ir_count()];
            for c in last(list, |c| c.slot) {
                let subject = format!("remote button {}", c.slot + 1);
                if c.slot < 0 || c.slot as usize >= cmds.len() {
                    skipped.push(line(&subject, &format!("this firmware holds {} remote buttons", cmds.len())));
                    continue;
                }
                match encode_ir(c, target, &group_ok, bindings.as_deref()) {
                    Ok(cmd) => cmds[c.slot as usize] = cmd,
                    Err(reason) => skipped.push(line(&subject, &reason)),
                }
            }
            ir = Some(cmds);
        }
    }

    let mut macros: Option<Vec<Macro>> = None;
    if let Some(list) = &backup.macros {
        if !target.groups_supported() {
            if !list.is_empty() {
                skipped.push(format!("{PREFIX}macros (not supported by this firmware)"));
            }
        } else {
            let mut ms = vec![Macro::default(); target.macro_count()];
            for m in last(list, |m| m.slot) {
                let subject = macro_subject(m.slot, m.name.as_deref());
                if m.slot < 0 || m.slot as usize >= ms.len() {
                    skipped.push(line(&subject, &format!("this firmware holds {} macros", ms.len())));
                    continue;
                }
                let mut mac = Macro { name: m.name.clone().unwrap_or_default(), ..Default::default() };
                let mut kept = 0usize;
                for (i, step) in m.steps.iter().flatten().enumerate() {
                    let step_subject = format!("{subject} step {}", i + 1);
                    if kept >= target.macro_step_count() {
                        skipped.push(line(&step_subject, &format!("this firmware runs {} steps a macro", target.macro_step_count())));
                        continue;
                    }
                    match encode_step(step, target, &group_ok, bindings.as_deref()) {
                        Ok(st) => {
                            mac.steps[kept] = st;
                            kept += 1;
                        }
                        Err(reason) => skipped.push(line(&step_subject, &reason)),
                    }
                }
                mac.step_count = kept as u8;
                ms[m.slot as usize] = mac;
            }
            macros = Some(ms);
        }
    }

    let mut display_cfg: Option<DisplayCfg> = None;
    let mut pages: Option<Vec<DisplayPage>> = None;
    if let Some(display) = &backup.display {
        if !target.display_supported() {
            if display.pages.as_ref().is_some_and(|p| !p.is_empty()) {
                skipped.push(format!("{PREFIX}display pages and settings (not supported by this firmware)"));
            }
        } else {
            let mut cfg = encode_display_cfg(display, target, &mut skipped);
            if let Some(list) = &display.pages {
                let mut ps = vec![DisplayPage::default(); target.page_count()];
                for p in last(list, |p| p.slot) {
                    let subject = format!("display page {}", p.slot + 1);
                    if p.slot < 0 || p.slot as usize >= ps.len() {
                        skipped.push(line(&subject, &format!("this display holds {} pages", ps.len())));
                        continue;
                    }
                    match encode_page(p, target, &group_ok, &mut skipped, &subject) {
                        Ok(page) => ps[p.slot as usize] = page,
                        Err(reason) => skipped.push(line(&subject, &reason)),
                    }
                }
                if cfg.home_page as usize >= ps.len() {
                    cfg.home_page = 0;
                }
                pages = Some(ps);
            }
            display_cfg = Some(cfg);
        }
    }

    CsRestorePlan {
        bindings,
        names,
        ir_commands: ir,
        groups,
        macros,
        display_cfg,
        display_pages: pages,
        slot_labels: labels,
        skipped,
    }
}

/// The order bindings are written in: aux outputs first (a control on an aux
/// noun is refused unless its slot already holds one), then the other
/// containers (the display's first attach seeds pages, which the page writes
/// then replace), then everything else.
pub fn binding_write_order(planned: &[Binding]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..planned.len()).collect();
    order.sort_by_key(|&s| {
        let b = &planned[s];
        (if b.is_aux() { 0 } else if is_container(b.ty as i64) { 1 } else { 2 }, s)
    });
    order
}

/// "group 2 \"Mains\"", as the report names a group.
pub fn group_label(slot: usize, g: &Group) -> String {
    if g.is_configured() && !g.name.is_empty() {
        format!("group {} \"{}\"", slot + 1, g.name)
    } else {
        format!("group {}", slot + 1)
    }
}

/// "macro 3 \"Night\"", as the report names a macro.
pub fn macro_label(slot: usize, m: &Macro) -> String {
    if !m.name.is_empty() {
        format!("macro {} \"{}\"", slot + 1, m.name)
    } else {
        format!("macro {}", slot + 1)
    }
}

/// What a re-read after the writes shows differently from the plan, by the
/// names the report uses for each entry. An entry empty on both sides matches
/// whatever its unused bytes hold.
pub fn mismatches(plan: &CsRestorePlan, after: &CsDeviceTables) -> Vec<String> {
    fn same<T>(planned: &T, read: &T, used: impl Fn(&T) -> bool, equal: impl Fn(&T, &T) -> bool) -> bool {
        (!used(planned) && !used(read)) || equal(planned, read)
    }
    let mut differ = Vec::new();
    if let Some(bs) = &plan.bindings {
        for (s, (p, r)) in bs.iter().zip(&after.bindings).enumerate() {
            if !same(p, r, Binding::is_configured, Binding::wire_equals) {
                differ.push(label(plan, s));
            }
        }
    }
    if let Some(ns) = &plan.names {
        for (s, (p, r)) in ns.iter().zip(&after.names).enumerate() {
            if p != r {
                differ.push(format!("the name of {}", label(plan, s)));
            }
        }
    }
    if let (Some(ir), Some(read)) = (&plan.ir_commands, &after.ir_commands) {
        for (i, (p, r)) in ir.iter().zip(read).enumerate() {
            if !same(p, r, IrCommand::is_configured, IrCommand::wire_equals) {
                differ.push(format!("remote button {}", i + 1));
            }
        }
    }
    if let (Some(gs), Some(read)) = (&plan.groups, &after.groups) {
        for (g, (p, r)) in gs.iter().zip(read).enumerate() {
            if !same(p, r, Group::is_configured, Group::wire_equals) {
                differ.push(group_label(g, p));
            }
        }
    }
    if let (Some(ms), Some(read)) = (&plan.macros, &after.macros) {
        for (m, (p, r)) in ms.iter().zip(read).enumerate() {
            if !same(p, r, Macro::is_configured, Macro::wire_equals) {
                differ.push(macro_label(m, p));
            }
        }
    }
    if let (Some(ps), Some(read)) = (&plan.display_pages, &after.display_pages) {
        for (i, (p, r)) in ps.iter().zip(read).enumerate() {
            if !same(p, r, DisplayPage::is_active, DisplayPage::wire_equals) {
                differ.push(format!("display page {}", i + 1));
            }
        }
    }
    if let (Some(cfg), Some(read)) = (&plan.display_cfg, &after.display_cfg) {
        if !cfg.for_caps_version(after.caps.caps_version as i64).wire_equals(read) {
            differ.push("display settings".into());
        }
    }
    differ
}

fn label(plan: &CsRestorePlan, slot: usize) -> String {
    plan.slot_labels.get(slot).cloned().unwrap_or_else(|| format!("control {}", slot + 1))
}

/// True when the plan leaves a table this firmware has alone (the backup came
/// from firmware without it), so unsaved changes the device already had there
/// would survive the restore and go out with its save.
pub fn leaves_tables_alone(plan: &CsRestorePlan, t: &CsTargetInfo) -> bool {
    plan.bindings.is_none()
        || plan.names.is_none()
        || (t.ir_supported() && plan.ir_commands.is_none())
        || (t.groups_supported() && (plan.groups.is_none() || plan.macros.is_none()))
        || (t.display_supported() && (plan.display_cfg.is_none() || plan.display_pages.is_none()))
}

/// Slots whose current binding must go before anything is written:
/// everything that will hold something else, so its pins are free for
/// whichever slot (or control interface) takes them next.
pub fn slots_to_clear(current: &[Binding], planned: &[Binding]) -> Vec<usize> {
    current
        .iter()
        .zip(planned)
        .enumerate()
        .filter(|(_, (c, p))| c.is_configured() && !c.wire_equals(p))
        .map(|(s, _)| s)
        .collect()
}

fn byte_ok(v: i64) -> bool {
    (0..=255).contains(&v)
}

fn encode_control(
    c: &BackupCsControl, t: &CsTargetInfo, group_ok: &dyn Fn(i64) -> bool, planned: &[Binding],
) -> Result<(Binding, Vec<String>), String> {
    let mut dropped = Vec::new();
    if !t.has_type(c.ty) {
        return Err(format!("{} controls are not supported by this firmware", type_name(c.ty)));
    }
    let a = &c.act;
    if !byte_ok(c.pin) || c.pin2.is_some_and(|p| !byte_ok(p)) || !byte_ok(c.event) || !byte_ok(a.flags)
        || !byte_ok(a.target) || !byte_ok(a.index) || !byte_ok(a.noun) || !byte_ok(a.action)
    {
        return Err("the backup's record for it is not valid".into());
    }
    let u = binding_unit(c.ty as u8, a.noun, &t.nouns);
    if !is_container(c.ty) {
        if let Some(why) = check_action(a, t, t.type_desc(c.ty as u8), group_ok, Some(planned)) {
            return Err(why);
        }
    }
    let (value, step) = convert_action(a, u, &mut dropped)?;
    let (mut range_min, mut range_max) = (0i16, 0i16);
    if c.range_min.is_some() || c.range_max.is_some() {
        let from = a.unit;
        match (
            try_encode(convert_value(c.range_min.unwrap_or(0.0), from, u), u),
            try_encode(convert_value(c.range_max.unwrap_or(0.0), from, u), u),
        ) {
            (Some(lo), Some(hi)) => {
                range_min = lo;
                range_max = hi;
            }
            _ => return Err("its range does not fit this firmware's encoding".into()),
        }
    }
    let mut b = Binding {
        ty: c.ty as u8,
        noun: a.noun as u8,
        action: a.action as u8,
        flags: a.flags as u8,
        gpio0: c.pin as u8,
        gpio1: c.pin2.map_or(w::GPIO_UNUSED, |p| p as u8),
        event: c.event as u8,
        target: a.target as u8,
        index: a.index as u8,
        base_bright: c.brightness.clamp(0, 255) as u8,
        value,
        step,
        range_min,
        range_max,
        on_delay: from_tenths(c.on_delay_seconds),
        off_delay: from_tenths(c.off_delay_seconds),
        extras: c.extras.clamp(0, 255) as u8,
    };
    if (b.on_delay != 0 || b.off_delay != 0) && t.caps_version() < 8 {
        b.on_delay = 0;
        b.off_delay = 0;
        dropped.push("its on and off delays are not supported by this firmware and were left out".into());
    }
    if b.base_bright != 0 && t.caps_version() < 12 {
        b.base_bright = 0;
        dropped.push("its brightness limit is not supported by this firmware and was left out".into());
    }
    Ok((b, dropped))
}

fn encode_ir(
    c: &BackupCsIrCommand, t: &CsTargetInfo, group_ok: &dyn Fn(i64) -> bool, planned: Option<&[Binding]>,
) -> Result<IrCommand, String> {
    if c.protocol <= 0 || c.protocol > 255 || c.code == 0 {
        return Err("it holds no learned code".into());
    }
    let a = &c.act;
    if !byte_ok(a.noun) || !byte_ok(a.action) || !byte_ok(a.flags) || !byte_ok(a.target) || !byte_ok(a.index) {
        return Err("the backup's record for it is not valid".into());
    }
    if a.flags & flags::GROUP as i64 != 0 && !t.ir_groups_supported() {
        return Err("remote buttons can't address a group on this firmware".into());
    }
    if let Some(why) = check_action(a, t, t.type_desc(ty::IR), group_ok, planned) {
        return Err(why);
    }
    let u = noun_unit(a.noun, &t.nouns);
    let mut dropped = Vec::new();
    let (value, step) = convert_action(a, u, &mut dropped)?;
    Ok(IrCommand {
        noun: a.noun as u8,
        action: a.action as u8,
        flags: a.flags as u8,
        target: a.target as u8,
        index: a.index as u8,
        proto: c.protocol as u8,
        value,
        step,
        code: c.code,
    })
}

fn encode_step(
    s: &BackupCsMacroStep, t: &CsTargetInfo, group_ok: &dyn Fn(i64) -> bool, planned: Option<&[Binding]>,
) -> Result<MacroStep, String> {
    let a = &s.act;
    if !byte_ok(a.noun) || !byte_ok(a.action) || !byte_ok(a.flags) || !byte_ok(a.target) || !byte_ok(a.index) {
        return Err("the backup's record for it is not valid".into());
    }
    // A step is button-shaped: the button's action set, and a noun that takes it.
    if let Some(why) = check_action(a, t, t.type_desc(ty::BUTTON), group_ok, planned) {
        return Err(why);
    }
    let u = noun_unit(a.noun, &t.nouns);
    let mut dropped = Vec::new();
    let (value, step) = convert_action(a, u, &mut dropped)?;
    let delay = s.delay_seconds.max(0.0);
    Ok(MacroStep {
        noun: a.noun as u8,
        action: a.action as u8,
        flags: a.flags as u8,
        target: a.target as u8,
        index: a.index as u8,
        value,
        step,
        pre_delay: w::round_even(delay / w::MACRO_DELAY_UNIT_SECONDS).clamp(0.0, u16::MAX as f64) as u16,
    })
}

/// Whether the target can run this action: its noun, action, enum value,
/// channel, group and aux slot. None when it can, else why not.
fn check_action(
    a: &BackupCsAction, t: &CsTargetInfo, type_desc: w::TypeDesc, group_ok: &dyn Fn(i64) -> bool,
    planned: Option<&[Binding]>,
) -> Option<String> {
    let noun = w::noun_name(a.noun);
    let nd = match t.noun(a.noun) {
        Some(nd) if nd.is_bindable() => nd,
        _ => return Some(format!("{noun} is not available on this firmware")),
    };
    if a.action > 15 || !type_desc.supports_action(a.action as u8) || !nd.supports_action(a.action as u8) {
        return Some(format!("{} {noun} is not supported by this firmware", action_name(a.action)));
    }
    if a.flags & flags::GROUP as i64 != 0 {
        if !t.groups_supported() {
            return Some("target groups are not supported by this firmware".into());
        }
        if !group_ok(a.target) {
            return Some(format!("its target group {} is not restored on this device", a.target + 1));
        }
    } else if nd.target_kind == target::AUX {
        let level = a.noun == w::noun::AUX_LEVEL as i64;
        let ok = planned.is_some_and(|p| {
            (a.target as usize) < p.len() && {
                let b = &p[a.target as usize];
                if level { b.ty == ty::AUX_PWM } else { b.is_aux() }
            }
        });
        if !ok {
            return Some(format!("the aux output it switches (slot {}) is not restored on this device", a.target + 1));
        }
    } else if nd.is_targeted() && a.target >= nd.target_count as i64 {
        return Some(format!("{noun} on channel {} is not on this device", a.target + 1));
    }
    let compares_value = matches!(a.action as u8, action::SET | action::MOMENTARY | action::IND_EQUALS | action::IND_ABOVE);
    if compares_value && nd.kind == kind::ENUM && (a.value < 0.0 || a.value >= nd.enum_count as f64) {
        return Some(format!(
            "{noun} \"{}\" is not offered by this firmware",
            w::enum_label(a.noun, w::round_even(a.value) as i64)
        ));
    }
    None
}

/// The value and step in the target's unit. Units that differ only in
/// encoding (ms in 8.8 and ms on a log scale) convert; any other change of
/// unit means the noun changed meaning, and the record is not restored.
fn convert_action(a: &BackupCsAction, to: u8, dropped: &mut Vec<String>) -> Result<(i16, i16), String> {
    let from = a.unit;
    if !units_compatible(from, to) {
        return Err(format!("{} uses a different unit on this firmware", w::noun_name(a.noun)));
    }
    let value = try_encode(convert_value(a.value, from, to), to).ok_or("its value does not fit this firmware's encoding")?;
    let mut step = 0i16;
    if let Some(s) = a.step {
        if from_octaves(from) != w::unit_steps_in_octaves(to) {
            dropped.push("its step size uses another scale on this firmware and was reset to the default".into());
        } else {
            let raw = w::round_even(if to == unit::NONE { s } else { s * 256.0 });
            if raw.is_nan() || raw < i16::MIN as f64 || raw > i16::MAX as f64 {
                return Err("its step does not fit this firmware's encoding".into());
            }
            step = raw as i16;
        }
    }
    Ok((value, step))
}

fn from_octaves(u: i64) -> bool {
    (0..=255).contains(&u) && w::unit_steps_in_octaves(u as u8)
}

/// Whether a value in `from` can be written in `to`.
pub fn units_compatible(from: i64, to: u8) -> bool {
    let ms = |u: i64| u == unit::MS as i64 || u == unit::MS_LOG as i64;
    from == to as i64 || (ms(from) && ms(to as i64))
}

/// Both ms units hold milliseconds; MS_LOG only whole ones.
fn convert_value(v: f64, from: i64, to: u8) -> f64 {
    if to == unit::MS_LOG && from == unit::MS as i64 { w::round_even(v) } else { v }
}

fn try_encode(v: f64, u: u8) -> Option<i16> {
    let r = w::round_even(if w::unit_is_fixed_point(u) { v * 256.0 } else { v });
    if r.is_nan() || r < i16::MIN as f64 || r > i16::MAX as f64 {
        None
    } else {
        Some(r as i16)
    }
}

/// The display settings to write: the backup's over the device's own, so one
/// a hand-edited file leaves out stays as the device has it.
fn encode_display_cfg(d: &BackupCsDisplay, t: &CsTargetInfo, skipped: &mut Vec<String>) -> DisplayCfg {
    let mut cfg = t.current_display_cfg.clone().unwrap_or_default();
    if let Some(mode) = d.mode {
        cfg.mode = if (0..=2).contains(&mode) { mode as u8 } else { w::display_mode::FIXED };
    }
    if let Some(home) = d.home_page {
        cfg.home_page = home.clamp(0, w::MAX_DISPLAY_PAGES as i64 - 1) as u8;
    }
    if let Some(dwell) = d.dwell_seconds {
        cfg.dwell = from_tenths(dwell);
    }
    if let Some(overlay) = d.overlay_seconds {
        cfg.overlay_hold = from_tenths(overlay);
    }
    if let Some(b) = d.brightness {
        cfg.brightness = b.clamp(0, 255) as u8;
    }
    if let Some(timeout) = d.edit_timeout_seconds {
        cfg.edit_timeout = from_tenths(timeout);
    }
    if let Some(any) = d.overlay_any {
        cfg.set_flag(w::display_cfg_flags::OVERLAY_ANY, any);
    }
    if let Some(gated) = d.edit_gated {
        cfg.set_flag(w::display_cfg_flags::EDIT_GATED, gated);
    }
    if t.caps_version() >= 11 {
        if let Some(la) = d.label_align {
            cfg.set_label_align(if (0..=2).contains(&la) { la as u8 } else { 0 });
        }
        if let Some(va) = d.value_align {
            cfg.set_value_align(if (0..=2).contains(&va) { va as u8 } else { 0 });
        }
    } else if d.label_align.is_some_and(|v| v != 0) || d.value_align.is_some_and(|v| v != 0) {
        skipped.push(line("display settings", "line alignment is not supported by this firmware and was left out"));
    }
    if let Some(ms) = d.scroll_step_ms {
        let step = w::round_even(ms as f64 / 10.0) as i64;
        if t.caps_version() < 24 {
            if ms != 0 {
                skipped.push(line("display settings", "the text scroll speed is not supported by this firmware and was left out"));
            }
        } else {
            cfg.scroll_step = if (10..=250).contains(&step) { step as u8 } else { 0 };
        }
    }
    cfg
}

fn encode_page(
    p: &BackupCsDisplayPage, t: &CsTargetInfo, group_ok: &dyn Fn(i64) -> bool, skipped: &mut Vec<String>, subject: &str,
) -> Result<DisplayPage, String> {
    let noun = w::noun_name(p.noun);
    if !byte_ok(p.noun) || !byte_ok(p.target) || !byte_ok(p.index) {
        return Err("the backup's record for it is not valid".into());
    }
    let nd = match t.noun(p.noun) {
        Some(nd) if nd.is_displayable() && !matches!(p.noun as u8, w::noun::DISPLAY_PAGE | w::noun::DISPLAY_EDIT | w::noun::PAGE_VALUE) => nd,
        _ => return Err(format!("{noun} is not available on this firmware")),
    };
    if t.caps_version() >= 24 && nd.actions == w::TRIGGER_ONLY {
        return Err(format!("{noun} can't be shown as a page on this firmware"));
    }
    if p.grouped {
        if !t.groups_supported() {
            return Err("target groups are not supported by this firmware".into());
        }
        if !group_ok(p.target) {
            return Err(format!("its target group {} is not restored on this device", p.target + 1));
        }
    } else if nd.is_targeted() && nd.target_kind != target::AUX && p.target >= nd.target_count as i64 {
        return Err(format!("{noun} on channel {} is not on this device", p.target + 1));
    }
    let mut page = DisplayPage { noun: p.noun as u8, target: p.target as u8, index: p.index as u8, flags: 0 };
    page.set_flag(w::page_flags::ACTIVE, true);
    page.set_flag(w::page_flags::GROUP, p.grouped);
    page.set_flag(w::page_flags::LARGE, p.large);
    if p.bar {
        if w::bar_allowed(p.noun, &t.nouns, t.caps_version() >= 13) {
            page.set_flag(w::page_flags::BAR, true);
        } else {
            skipped.push(line(subject, "its level bar is not supported by this firmware and was left out"));
        }
    }
    Ok(page)
}

// ── Words ───────────────────────────────────────────────────────────

fn line(subject: &str, reason: &str) -> String {
    format!("{PREFIX}{subject} ({reason})")
}

fn named(kind: &str, slot: i64, name: Option<&str>) -> String {
    match name.map(str::trim) {
        Some(n) if !n.is_empty() => format!("{kind} {} \"{n}\"", slot + 1),
        _ => format!("{kind} {}", slot + 1),
    }
}

fn slot_subject(s: &BackupCsSlot) -> String {
    let aux = s.control.as_ref().is_some_and(|c| c.ty == ty::AUX_OUT as i64 || c.ty == ty::AUX_PWM as i64);
    named(if aux { "aux output" } else { "control" }, s.slot, s.name.as_deref())
}

fn group_subject(slot: i64, name: Option<&str>) -> String {
    named("group", slot, name)
}

fn macro_subject(slot: i64, name: Option<&str>) -> String {
    named("macro", slot, name)
}

pub fn type_name(t: i64) -> String {
    match t {
        1 => "Button".into(),
        2 => "Switch".into(),
        3 => "Potentiometer".into(),
        4 => "Rotary encoder".into(),
        5 => "LED".into(),
        6 => "Dimmable LED".into(),
        7 => "IR receiver".into(),
        8 => "Display".into(),
        9 => "Aux output".into(),
        10 => "Dimmable aux output".into(),
        _ => format!("Type {t}"),
    }
}

fn action_name(a: i64) -> String {
    match a {
        0 => "Adjusting".into(),
        1 => "Stepping".into(),
        2 => "Raising".into(),
        3 => "Lowering".into(),
        4 => "Toggling".into(),
        5 => "Setting".into(),
        6 => "Following a switch with".into(),
        7 => "Triggering".into(),
        8 | 10 | 11 => "Indicating".into(),
        9 => "Holding".into(),
        _ => format!("Action {a} on"),
    }
}

/// One entry per slot, the last when a hand-edited file repeats one, in slot order.
fn last<T>(items: &[T], slot: impl Fn(&T) -> i64) -> Vec<&T> {
    let mut by_slot: BTreeMap<i64, &T> = BTreeMap::new();
    for item in items {
        by_slot.insert(slot(item), item);
    }
    by_slot.into_values().collect()
}
