//! Control Surfaces: GPIO buttons, switches, pots, encoders, LEDs, an IR
//! remote receiver, an I2C display and auxiliary outputs, each bound to a
//! device function (a "noun") through an action; plus macros. Each record
//! carries the channels it acts on as a mask in its noun's own space. The
//! configuration lives on the device (not in presets), which stores every
//! change by itself.
//!
//! SETs are applied in the device's main loop: the result is read from the
//! status packet, whose `last_slot` names the record (slot n, IR 0x80|n,
//! macro 0x60|n, automation 0x70|n, display 0x50|n). The firmware ACKs every
//! OUT transfer, so that poll is the only way to know.
//!
//! The GUI talks to this module in JSON: `snapshot()` describes everything,
//! `apply(op)` performs one operation and re-reads what it changed.

use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::registry::{vc, VendorCommand};
use crate::transport::{Device, VcStatus, Result};
use crate::DspiCore;

pub mod automation;
pub mod catalog;
pub mod config;

/// Component types (firmware `CsType`).
pub mod ty {
    pub const POT: u8 = 3;
    pub const LED_PWM: u8 = 6;
    pub const IR: u8 = 7;
    pub const DISPLAY: u8 = 8;
    pub const AUX_OUT: u8 = 9;
    pub const AUX_PWM: u8 = 10;
}

/// What a noun's targets number (firmware `CsTargetKind`).
pub mod target {
    pub const NONE: u8 = 0;
    pub const INPUT_CH: u8 = 1;
    pub const OUTPUT_CH: u8 = 2;
    pub const DSP_CH: u8 = 3;
    pub const DSP_BAND: u8 = 4;
    pub const AUX: u8 = 5;
}

pub const CS_MAX_BINDINGS: usize = 16;
pub const CS_MAX_IR: usize = 16;
pub const CS_MAX_MACROS: usize = 8;
pub const CS_MAX_STEPS: usize = 8;
pub const CS_MAX_PAGES: usize = 16;
const NAME_LEN: usize = 32;
/// A display page's title, with its NUL.
const PAGE_LABEL_LEN: usize = 19;

const ST_PENDING: u8 = 0x16;
const ST_BUSY: u8 = 0x1B;
const ST_NO_IR: u8 = 0x1E;
const ST_INVALID_MACRO: u8 = 0x20;
/// A manual run its automation's conditions refused
const ST_CONDITION_FALSE: u8 = 0x28;
/// Not device codes: one of a record's actions is allowed over USB only, and
/// a write that never got a device result
const ST_USB_ONLY: u8 = 0xFE;
const ST_NO_ANSWER: u8 = 0xFF;
/// IR learn states (CS.IR_LEARN_STATUS byte 0): 1 listening
pub(crate) const IR_LEARN_ARMED: u8 = 1;

fn i16_at(b: &[u8], o: usize) -> i16 {
    i16::from_le_bytes([b[o], b[o + 1]])
}
fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn name_from(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}
/// How many bytes of `s` fit in `max`, whole characters only.
fn fit(s: &str, max: usize) -> usize {
    let mut n = s.len().min(max);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    n
}
fn name_bytes(s: &str) -> [u8; NAME_LEN] {
    let mut out = [0u8; NAME_LEN];
    let n = fit(s, NAME_LEN - 1);
    out[..n].copy_from_slice(&s.as_bytes()[..n]);
    out
}
fn jn(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f.round() as i64)).or_else(|| x.as_bool().map(|b| b as i64))).unwrap_or(0)
}

// ═══════════════════════════════════════════════════════════════════
// Records
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Binding {
    pub kind: u8,
    pub noun: u8,
    pub action: u8,
    pub flags: u8,
    pub gpio: [u8; 2],
    /// Channels (or the aux slot), one bit each in the noun's own space.
    pub targets: u16,
    pub event: u8,
    pub index: u8,
    pub base_bright: u8,
    pub value: i16,
    pub step: i16,
    pub range_min: i16,
    pub range_max: i16,
    pub on_delay: u16,
    pub off_delay: u16,
    pub extras: u8,
}

impl Binding {
    pub fn parse(b: &[u8]) -> Option<Self> {
        (b.len() >= 24).then(|| Self {
            kind: b[0], noun: b[1], action: b[2], flags: b[3], gpio: [b[4], b[5]], targets: u16_at(b, 6),
            event: b[8], index: b[9], base_bright: b[10], extras: b[11], value: i16_at(b, 12), step: i16_at(b, 14),
            range_min: i16_at(b, 16), range_max: i16_at(b, 18), on_delay: u16_at(b, 20), off_delay: u16_at(b, 22),
        })
    }
    pub fn encode(&self) -> [u8; 24] {
        let mut b = [0u8; 24];
        b[..6].copy_from_slice(&[self.kind, self.noun, self.action, self.flags, self.gpio[0], self.gpio[1]]);
        b[6..8].copy_from_slice(&self.targets.to_le_bytes());
        b[8..12].copy_from_slice(&[self.event, self.index, self.base_bright, self.extras]);
        b[12..14].copy_from_slice(&self.value.to_le_bytes());
        b[14..16].copy_from_slice(&self.step.to_le_bytes());
        b[16..18].copy_from_slice(&self.range_min.to_le_bytes());
        b[18..20].copy_from_slice(&self.range_max.to_le_bytes());
        b[20..22].copy_from_slice(&self.on_delay.to_le_bytes());
        b[22..24].copy_from_slice(&self.off_delay.to_le_bytes());
        b
    }
    pub(crate) fn json(&self) -> Value {
        json!({ "type": self.kind, "noun": self.noun, "action": self.action, "flags": self.flags,
                "gpio0": self.gpio[0], "gpio1": self.gpio[1], "event": self.event, "targets": self.targets,
                "index": self.index, "baseBright": self.base_bright, "value": self.value, "step": self.step,
                "rangeMin": self.range_min, "rangeMax": self.range_max, "onDelay": self.on_delay,
                "offDelay": self.off_delay, "extras": self.extras })
    }
    fn from_json(v: &Value) -> Self {
        Self {
            kind: jn(v, "type") as u8, noun: jn(v, "noun") as u8, action: jn(v, "action") as u8,
            flags: jn(v, "flags") as u8,
            gpio: [jn(v, "gpio0") as u8, v.get("gpio1").map(|_| jn(v, "gpio1") as u8).unwrap_or(0xFF)],
            event: jn(v, "event") as u8, targets: jn(v, "targets") as u16, index: jn(v, "index") as u8,
            base_bright: jn(v, "baseBright") as u8, value: jn(v, "value") as i16, step: jn(v, "step") as i16,
            range_min: jn(v, "rangeMin") as i16, range_max: jn(v, "rangeMax") as i16,
            on_delay: jn(v, "onDelay") as u16, off_delay: jn(v, "offDelay") as u16, extras: jn(v, "extras") as u8,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IrCommand {
    pub noun: u8,
    pub action: u8,
    pub flags: u8,
    pub index: u8,
    pub targets: u16,
    pub value: i16,
    pub step: i16,
    pub protocol: u8,
    pub code: u32,
}

impl IrCommand {
    pub fn parse(b: &[u8]) -> Option<Self> {
        (b.len() >= 16).then(|| Self {
            noun: b[0], action: b[1], flags: b[2], index: b[3], targets: u16_at(b, 4),
            value: i16_at(b, 6), step: i16_at(b, 8), protocol: b[10], code: u32_at(b, 12),
        })
    }
    pub fn encode(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[..4].copy_from_slice(&[self.noun, self.action, self.flags, self.index]);
        b[4..6].copy_from_slice(&self.targets.to_le_bytes());
        b[6..8].copy_from_slice(&self.value.to_le_bytes());
        b[8..10].copy_from_slice(&self.step.to_le_bytes());
        b[10] = self.protocol;
        b[12..16].copy_from_slice(&self.code.to_le_bytes());
        b
    }
    fn json(&self) -> Value {
        json!({ "noun": self.noun, "action": self.action, "flags": self.flags, "targets": self.targets,
                "index": self.index, "protocol": self.protocol, "value": self.value, "step": self.step, "code": self.code })
    }
    fn from_json(v: &Value) -> Self {
        Self {
            noun: jn(v, "noun") as u8, action: jn(v, "action") as u8, flags: jn(v, "flags") as u8,
            targets: jn(v, "targets") as u16, index: jn(v, "index") as u8, protocol: jn(v, "protocol") as u8,
            value: jn(v, "value") as i16, step: jn(v, "step") as i16, code: jn(v, "code") as u32,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MacroStep {
    pub noun: u8,
    pub action: u8,
    pub flags: u8,
    pub index: u8,
    pub targets: u16,
    pub value: i16,
    pub step: i16,
    pub pre_delay: u16,
}

impl MacroStep {
    pub(crate) fn parse(b: &[u8]) -> Self {
        Self { noun: b[0], action: b[1], flags: b[2], index: b[3], targets: u16_at(b, 4), value: i16_at(b, 6),
               step: i16_at(b, 8), pre_delay: u16_at(b, 10) }
    }
    fn encode(&self) -> [u8; 12] {
        let mut b = [0u8; 12];
        b[..4].copy_from_slice(&[self.noun, self.action, self.flags, self.index]);
        b[4..6].copy_from_slice(&self.targets.to_le_bytes());
        b[6..8].copy_from_slice(&self.value.to_le_bytes());
        b[8..10].copy_from_slice(&self.step.to_le_bytes());
        b[10..12].copy_from_slice(&self.pre_delay.to_le_bytes());
        b
    }
    fn json(&self) -> Value {
        json!({ "noun": self.noun, "action": self.action, "flags": self.flags, "targets": self.targets,
                "index": self.index, "value": self.value, "step": self.step, "preDelay": self.pre_delay })
    }
    fn from_json(v: &Value) -> Self {
        Self { noun: jn(v, "noun") as u8, action: jn(v, "action") as u8, flags: jn(v, "flags") as u8,
               targets: jn(v, "targets") as u16, index: jn(v, "index") as u8, value: jn(v, "value") as i16,
               step: jn(v, "step") as i16, pre_delay: jn(v, "preDelay") as u16 }
    }
}

/// One display page: 24 bytes, all zero when empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayPage {
    pub noun: u8,
    pub index: u8,
    pub targets: u16,
    pub flags: u8,
    /// Replaces the title; empty for the device's automatic one.
    pub label: String,
}

impl DisplayPage {
    pub fn parse(b: &[u8]) -> Option<Self> {
        (b.len() >= 24).then(|| Self {
            noun: b[0], index: b[1], targets: u16_at(b, 2), flags: b[4], label: name_from(&b[5..24]),
        })
    }
    pub fn encode(&self) -> [u8; 24] {
        let mut b = [0u8; 24];
        b[0] = self.noun;
        b[1] = self.index;
        b[2..4].copy_from_slice(&self.targets.to_le_bytes());
        b[4] = self.flags;
        let n = fit(&self.label, PAGE_LABEL_LEN - 1);
        b[5..5 + n].copy_from_slice(&self.label.as_bytes()[..n]);
        b
    }
    pub(crate) fn json(&self) -> Value {
        json!({ "noun": self.noun, "index": self.index, "targets": self.targets, "flags": self.flags, "label": self.label })
    }
    fn from_json(v: &Value) -> Self {
        Self { noun: jn(v, "noun") as u8, index: jn(v, "index") as u8, targets: jn(v, "targets") as u16,
               flags: jn(v, "flags") as u8, label: v.get("label").and_then(Value::as_str).unwrap_or("").to_owned() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Macro {
    pub name: String,
    pub steps: Vec<MacroStep>,
}

impl Macro {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 132 {
            return None;
        }
        let count = (b[32] as usize).min(CS_MAX_STEPS);
        Some(Self { name: name_from(&b[..32]), steps: (0..count).map(|i| MacroStep::parse(&b[36 + 12 * i..])).collect() })
    }
    /// The whole 132-byte record, as CS.MACRO returns it.
    pub fn encode(&self) -> [u8; 132] {
        let mut b = [0u8; 132];
        b[..NAME_LEN].copy_from_slice(&name_bytes(&self.name));
        b[32] = self.steps.len() as u8;
        for (i, s) in self.steps.iter().take(CS_MAX_STEPS).enumerate() {
            b[36 + 12 * i..48 + 12 * i].copy_from_slice(&s.encode());
        }
        b
    }
    fn json(&self) -> Value {
        json!({ "name": self.name, "steps": self.steps.iter().map(MacroStep::json).collect::<Vec<_>>() })
    }
    fn from_json(v: &Value) -> Self {
        Self { name: v.get("name").and_then(Value::as_str).unwrap_or("").to_owned(),
               steps: v.get("steps").and_then(Value::as_array).into_iter().flatten()
                   .take(CS_MAX_STEPS).map(MacroStep::from_json).collect() }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DisplayConfig {
    pub mode: u8,
    pub home_page: u8,
    pub dwell: u16,
    pub overlay_hold: u16,
    pub brightness: u8,
    pub flags: u8,
    pub edit_timeout: u16,
    /// Text scroll speed (byte 10, caps v24; reserved, and refused non-zero,
    /// before that).
    pub scroll_step: u8,
}

impl DisplayConfig {
    pub(crate) fn parse(b: &[u8]) -> Self {
        Self { mode: b[0], home_page: b[1], dwell: u16_at(b, 2), overlay_hold: u16_at(b, 4), brightness: b[6],
               flags: b[7], edit_timeout: u16_at(b, 8), scroll_step: b[10] }
    }
    pub(crate) fn encode(&self) -> [u8; 12] {
        let mut b = [0u8; 12];
        b[0] = self.mode;
        b[1] = self.home_page;
        b[2..4].copy_from_slice(&self.dwell.to_le_bytes());
        b[4..6].copy_from_slice(&self.overlay_hold.to_le_bytes());
        b[6] = self.brightness;
        b[7] = self.flags;
        b[8..10].copy_from_slice(&self.edit_timeout.to_le_bytes());
        b[10] = self.scroll_step;
        b
    }
    fn json(&self) -> Value {
        json!({ "mode": self.mode, "homePage": self.home_page, "dwell": self.dwell, "overlayHold": self.overlay_hold,
                "brightness": self.brightness, "flags": self.flags, "editTimeout": self.edit_timeout,
                "scrollStep": self.scroll_step, "scrollLabel": catalog::scroll_step_label(self.scroll_step) })
    }
    /// A config from the UI. Left out, `scrollStep` keeps `current`'s value,
    /// so an edit from a page without the Text Scroll Speed row never wipes
    /// a scroll speed set from another console.
    fn from_json(v: &Value, current: &DisplayConfig) -> Self {
        let scroll_step = v.get("scrollStep").and_then(Value::as_u64).map(|n| n as u8).unwrap_or(current.scroll_step);
        Self { mode: jn(v, "mode") as u8, home_page: jn(v, "homePage") as u8, dwell: jn(v, "dwell") as u16,
               overlay_hold: jn(v, "overlayHold") as u16, brightness: jn(v, "brightness") as u8,
               flags: jn(v, "flags") as u8, edit_timeout: jn(v, "editTimeout") as u16, scroll_step }
    }

    /// The 12 bytes for a CS.DISPLAY_CONFIG SET: byte 10 was reserved before
    /// caps v24, which refuses a config carrying it (macOS
    /// `performDisplayCfgSet`).
    fn encode_for(&self, caps_version: u8) -> [u8; 12] {
        let mut c = *self;
        if caps_version < 24 {
            c.scroll_step = 0;
        }
        c.encode()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NounDesc {
    pub kind: u8,
    pub enum_count: u8,
    pub actions: u16,
    pub min: i16,
    pub max: i16,
    pub unit: u8,
    pub target_kind: u8,
    pub target_count: u8,
    pub dflags: u8,
}

/// Records from this caps version on hold a mask of channels.
pub const CHANNEL_MASK_CAPS: u8 = 27;
/// Automations have triggers from this one on.
pub const AUTOMATION_CAPS: u8 = 28;

/// Everything read from the device, kept between operations.
#[derive(Debug, Clone, Default)]
pub struct CsState {
    pub supported: bool,
    /// Records the last full read could not get; they read as empty.
    pub unread: u16,
    pub caps_version: u8,
    pub max_bindings: u8,
    pub types: Vec<(u16, u8, u8)>, // actions, pin count, pin class
    pub nouns: Vec<NounDesc>,
    pub max_ir: u8,
    pub max_macros: u8,
    pub max_steps: u8,
    pub status: Vec<u8>,
    pub bindings: [Binding; CS_MAX_BINDINGS],
    pub names: Vec<String>,
    pub ir: [IrCommand; CS_MAX_IR],
    pub macros: Vec<Macro>,
    /// What starts each macro by itself, and what it requires.
    pub triggers: Vec<automation::Trigger>,
    /// CS.AUTO_STATUS; empty until it is read.
    pub auto_status: Vec<u8>,
    pub ext: Vec<u8>,
    pub display_limits: (u8, u8),
    pub display: DisplayConfig,
    pub pages: [DisplayPage; CS_MAX_PAGES],
    pub display_status: Vec<u8>,
    pub aux_state: [u8; 16],
    pub aux_level: [u16; 16],
    /// The last IR learn result from a notification: state, protocol, code.
    pub learn: Option<(u8, u8, u32)>,
}

// ═══════════════════════════════════════════════════════════════════
// Device access
// ═══════════════════════════════════════════════════════════════════

/// The device transfers of Control Surfaces, on a board handle and a copy of
/// the state: they run without the core's lock (a full read is ~180 round
/// trips, slow over Wi-Fi or a hub; macOS reads off the main thread), and the
/// caller puts the state back (`dspi_cs_apply`, `dspi_cs_fetch`).
pub(crate) struct CsIo<'a> {
    pub dev: &'a Device,
    pub cs: &'a mut CsState,
}

impl CsIo<'_> {
    fn cs_get(&self, cmd: &VendorCommand, value: u16) -> Result<Vec<u8>> {
        self.dev.get(cmd, value)
    }

    /// A parameterless CS action (zero-length SET); its status, unreported.
    fn cs_action(&self, cmd: &VendorCommand, value: u16) -> Result<VcStatus> {
        Ok(self.dev.set(cmd, value, &[], true))
    }

    /// Wait for the main loop to apply the SET tagged `tag`: its status code
    /// (0 = done), or PENDING if it hasn't finished. The budget is counted in
    /// polls, not wall-clock time (macOS `pollCsDeferred`: 25 polls 20 ms
    /// apart), so a slow link (Wi-Fi, a hub) gets as many reads as USB:
    /// at least 25 and at least 600 ms.
    fn cs_wait(&mut self, tag: u8) -> u8 {
        const MIN_POLLS: u32 = 25;
        let start = Instant::now();
        let mut polls = 0u32;
        loop {
            polls += 1;
            if let Ok(s) = self.cs_get(&vc::CS::STATUS, 0) {
                if s.len() >= 2 && s[1] == tag && s[0] != ST_PENDING {
                    self.cs.status = s.clone();
                    return s[0];
                }
            }
            if polls >= MIN_POLLS && start.elapsed() > Duration::from_millis(600) {
                return ST_PENDING;
            }
            thread::sleep(Duration::from_millis(if polls < 5 { 5 } else { 20 }));
        }
    }

    /// The SET with its verdict, also over a link that queues writes (Wi-Fi):
    /// a refused SET never runs its handler, so polling STATUS after one would
    /// read the previous SET's result under the same tag.
    fn cs_set(&mut self, cmd: &VendorCommand, value: u16, data: &[u8], tag: u8) -> Result<u8> {
        let st = self.dev.set(cmd, value, data, true);
        self.dev.report(cmd, value, st);
        Ok(match st {
            VcStatus::Ok => self.cs_wait(tag),
            VcStatus::VcBusy => ST_BUSY,
            VcStatus::VcBlocked => ST_USB_ONLY,
            s if s.is_vendor_result() => ST_NO_ANSWER,
            s => return Err(s.into()),
        })
    }

    fn cs_read_status(&mut self) {
        if let Ok(s) = self.cs_get(&vc::CS::STATUS, 0) {
            self.cs.status = s;
        }
        self.cs_read_auto_status();
    }

    /// Every step (an all-zero step clears it), then the header with the
    /// count. A refused step stops there: the header would run the rest.
    fn cs_write_macro(&mut self, idx: usize, m: &Macro) -> u8 {
        let tag = 0x60 | idx as u8;
        self.cs_stop_run(idx);
        let mut st = 0;
        for s in 0..self.cs.max_steps.max(1) as usize {
            let step = m.steps.get(s).copied().unwrap_or_default();
            st = self.cs_set(&vc::CS::MACRO_STEP, ((s as u16) << 8) | idx as u16, &step.encode(), tag).unwrap_or(ST_NO_ANSWER);
            if st != 0 { break; }
        }
        if st == 0 {
            let mut header = [0u8; 36];
            header[..32].copy_from_slice(&name_bytes(&m.name));
            header[32] = m.steps.len() as u8;
            st = self.cs_set(&vc::CS::MACRO_HEADER, idx as u16, &header, tag).unwrap_or(ST_NO_ANSWER);
        }
        if let Some(mc) = self.cs_get(&vc::CS::MACRO, idx as u16).ok().and_then(|b| Macro::parse(&b)) {
            if idx < self.cs.macros.len() { self.cs.macros[idx] = mc; }
        }
        st
    }

    fn cs_read_binding(&mut self, slot: usize) {
        match self.cs_get(&vc::CS::BINDING, slot as u16).ok().and_then(|b| Binding::parse(&b)) {
            Some(b) => self.cs.bindings[slot] = b,
            None => self.cs.unread += 1,
        }
        match self.cs_get(&vc::CS::SLOT_NAME, slot as u16) {
            Ok(n) => self.cs.names[slot] = name_from(&n),
            Err(_) => self.cs.unread += 1,
        }
    }

    fn cs_read_display(&mut self) {
        if self.cs.types.len() <= 8 {
            return;
        }
        // Page slots and model count, then the 12-byte config (one 16-byte
        // read in 1.1.6)
        if let (Ok(caps), Ok(b)) = (self.cs_get(&vc::CS::DISPLAY_CAPS, 0), self.cs_get(&vc::CS::DISPLAY_CONFIG, 0)) {
            if caps.len() >= 2 && b.len() >= 12 {
                self.cs.display_limits = (caps[0], caps[1]);
                self.cs.display = DisplayConfig::parse(&b);
            }
        }
        for p in 0..CS_MAX_PAGES {
            match self.cs_get(&vc::CS::DISPLAY_PAGE, p as u16).ok().and_then(|b| DisplayPage::parse(&b)) {
                Some(page) => self.cs.pages[p] = page,
                None if p < self.cs.display_limits.0 as usize => self.cs.unread += 1,
                None => {}
            }
        }
        if let Ok(b) = self.cs_get(&vc::CS::DISPLAY_STATUS, 0) {
            self.cs.display_status = b;
        }
    }

    fn cs_read_aux(&mut self) {
        if self.cs.types.len() <= 10 {
            return;
        }
        if let Ok(b) = self.cs_get(&vc::CS::AUX_ALL, 0) {
            if b.len() >= 48 {
                self.cs.aux_state.copy_from_slice(&b[..16]);
                for i in 0..16 {
                    self.cs.aux_level[i] = u16_at(&b, 16 + 2 * i);
                }
            }
        }
    }

    /// Read the whole configuration. Ok with `supported` false on firmware
    /// without control surfaces.
    pub fn cs_fetch_all(&mut self) -> Result<()> {
        *self.cs = CsState { learn: self.cs.learn, ..CsState::default() };
        // Ask for more than the known header: the type table grows with the
        // caps version, and the tail is found from the type count.
        let h = match self.dev.get_len(&vc::CS::CAPS, 0, 64) {
            Ok(h) if h.len() >= 4 => h,
            Ok(_) => return Ok(()),
            Err(e) if e.status().is_some_and(|s| s.is_vendor_result()) => return Ok(()),
            Err(e) => return Err(e),
        };
        let type_count = h[2] as usize;
        let noun_count = h[3] as usize;
        let tail = 4 + 4 * type_count;
        self.cs.caps_version = h[0];
        // Older records have the same lengths but another layout (macOS
        // `fetchControlSurfaces`): left alone rather than misread
        if h[0] < CHANNEL_MASK_CAPS {
            return Ok(());
        }
        self.cs.max_bindings = (h[1] as usize).min(CS_MAX_BINDINGS) as u8;
        for t in 0..type_count {
            let o = 4 + 4 * t;
            if o + 4 <= h.len() {
                self.cs.types.push((u16_at(&h, o), h[o + 2], h[o + 3]));
            }
        }
        if h.len() >= tail + 3 {
            self.cs.max_ir = h[tail].min(CS_MAX_IR as u8);
            self.cs.max_macros = h[tail + 1].min(CS_MAX_MACROS as u8);
            self.cs.max_steps = h[tail + 2].min(CS_MAX_STEPS as u8);
        }
        // A noun that can't be read stays a hole (no actions), so the list
        // remains indexed by noun
        for n in 0..noun_count {
            let d = self.cs_get(&vc::CS::NOUN_DESC, n as u16).ok().filter(|b| b.len() >= 12).map(|b| NounDesc {
                kind: b[0], enum_count: b[1], actions: u16_at(&b, 2), min: i16_at(&b, 4), max: i16_at(&b, 6),
                unit: b[8], target_kind: b[9], target_count: b[10], dflags: b[11],
            });
            self.cs.unread += d.is_none() as u16;
            self.cs.nouns.push(d.unwrap_or_default());
        }
        self.cs.names = vec![String::new(); CS_MAX_BINDINGS];
        for slot in 0..self.cs.max_bindings as usize {
            self.cs_read_binding(slot);
        }
        for sub in 0..self.cs.max_ir as usize {
            match self.cs_get(&vc::CS::IR_CMD, sub as u16).ok().and_then(|b| IrCommand::parse(&b)) {
                Some(c) => self.cs.ir[sub] = c,
                None => self.cs.unread += 1,
            }
        }
        for m in 0..self.cs.max_macros as usize {
            let read = self.cs_get(&vc::CS::MACRO, m as u16).ok().and_then(|b| Macro::parse(&b));
            self.cs.unread += read.is_none() as u16;
            self.cs.macros.push(read.unwrap_or_default());
            if h[0] >= AUTOMATION_CAPS {
                self.cs.triggers.push(Default::default());
                self.cs.unread += self.cs_read_trigger(m).is_none() as u16;
            }
        }
        self.cs_read_display();
        self.cs_read_aux();
        self.cs_read_status();
        self.cs.supported = true;
        Ok(())
    }

    /// The display's config and caps (macOS `fetchCsDisplayCfg`): what a
    /// config write re-reads, rather than all the pages.
    fn cs_read_display_config(&mut self) {
        if self.cs.types.len() <= 8 {
            return;
        }
        if let (Ok(caps), Ok(b)) = (self.cs_get(&vc::CS::DISPLAY_CAPS, 0), self.cs_get(&vc::CS::DISPLAY_CONFIG, 0)) {
            if caps.len() >= 2 && b.len() >= 12 {
                self.cs.display_limits = (caps[0], caps[1]);
                self.cs.display = DisplayConfig::parse(&b);
            }
        }
    }

    fn cs_read_display_status(&mut self) {
        if let Ok(b) = self.cs_get(&vc::CS::DISPLAY_STATUS, 0) {
            self.cs.display_status = b;
        }
    }
}

impl DspiCore {
    /// The Control Surfaces transfers on this core's board, holding its lock
    /// (tests, the hardware tests and the backup; the GUI goes through
    /// `dspi_cs_apply`, which releases it).
    fn cs_io<R>(&mut self, f: impl FnOnce(&mut CsIo) -> Result<R>) -> Result<R> {
        let dev = self.dev()?;
        f(&mut CsIo { dev: &dev, cs: &mut self.cs })
    }

    fn cs_action(&mut self, cmd: &VendorCommand, value: u16) -> Result<VcStatus> {
        self.cs_io(|io| io.cs_action(cmd, value))
    }

    fn cs_get(&mut self, cmd: &VendorCommand, value: u16) -> Result<Vec<u8>> {
        self.cs_io(|io| io.cs_get(cmd, value))
    }

    /// Read the whole configuration (see `CsIo::cs_fetch_all`).
    pub fn cs_fetch_all(&mut self) -> Result<()> {
        self.cs_io(|io| io.cs_fetch_all())
    }

    /// The configuration as JSON for the GUI.
    pub fn cs_snapshot(&self) -> Value {
        let c = &self.cs;
        if !c.supported {
            return json!({ "supported": false });
        }
        let s = &c.status;
        let byte = |o: usize| s.get(o).copied().unwrap_or(0);
        let status = json!({
            "lastStatus": byte(0), "lastSlot": byte(1), 
            "activeMask": if s.len() >= 6 { u16_at(s, 4) } else { 0 },
            "slotStatus": (0..16).map(|i| byte(6 + i)).collect::<Vec<_>>(),
            "irActiveMask": if s.len() >= 24 { u16_at(s, 22) } else { 0 },
            "learnState": byte(24),
            "irStatus": (0..16).map(|i| byte(25 + i)).collect::<Vec<_>>(),
        });
        let ds = &c.display_status;
        let db = |o: usize| ds.get(o).copied().unwrap_or(0);
        let bar_supported = c.types.len() > 8 && c.caps_version >= 13;
        json!({
            "supported": true,
            "capsVersion": c.caps_version,
            "maxBindings": c.max_bindings,
            "types": c.types.iter().map(|t| json!({ "actions": t.0, "pins": t.1, "pinClass": t.2 })).collect::<Vec<_>>(),
            // The catalogue's rules ride with each descriptor: which pickers
            // offer the noun, and what a display page's bar plots
            "nouns": c.nouns.iter().enumerate().map(|(i, n)| json!({ "kind": n.kind, "enumCount": n.enum_count,
                "actions": n.actions, "min": n.min, "max": n.max, "unit": n.unit, "targetKind": n.target_kind,
                "targetCount": n.target_count, "deferred": n.dflags & 1 != 0,
                "bindable": n.is_bindable(), "displayable": n.is_displayable(),
                "pageNoun": catalog::is_page_noun(i, &c.nouns),
                "watchable": catalog::is_watchable(i, &c.nouns),
                "barAllowed": catalog::bar_allowed(i, &c.nouns, bar_supported) })).collect::<Vec<_>>(),
            // A page may carry a level bar (caps v13); text pages scroll (caps v24)
            "displayBar": bar_supported,
            "displayScroll": c.types.len() > 8 && catalog::scroll_supported(c.caps_version, &c.nouns),
            "maxIr": c.max_ir, "maxMacros": c.max_macros, "maxSteps": c.max_steps,
            "status": status,
            "bindings": c.bindings[..c.max_bindings as usize].iter().map(Binding::json).collect::<Vec<_>>(),
            "names": c.names,
            "ir": c.ir[..c.max_ir as usize].iter().map(IrCommand::json).collect::<Vec<_>>(),
            "macros": c.macros.iter().map(Macro::json).collect::<Vec<_>>(),
            "triggers": c.triggers.iter().map(automation::Trigger::json).collect::<Vec<_>>(),
            // What runs, waits and was stopped: polled, so the GUI keeps it
            // apart from the rest
            "runs": automation::live_json(&c.auto_status, &c.ext),
            "display": { "maxPages": c.display_limits.0, "modelCount": c.display_limits.1, "config": c.display.json(),
                         "pages": c.pages.iter().map(DisplayPage::json).collect::<Vec<_>>(),
                         "status": { "init": db(0), "page": db(1), "flags": db(2), "model": db(3),
                                     "naks": if ds.len() >= 6 { u16_at(ds, 4) } else { 0 } } },
            "auxState": c.aux_state.to_vec(),
            "auxLevel": c.aux_level.to_vec(),
            "learn": c.learn.map(|(state, protocol, code)| json!({ "state": state, "protocol": protocol, "code": code })),
        })
    }

    /// One operation from the GUI. Returns {ok, status} (status: the
    /// device's result code; 0x16 = still pending) plus op-specific fields.
    pub fn cs_apply(&mut self, op: &Value) -> Result<Value> {
        let kind = op.get("op").and_then(Value::as_str).unwrap_or("");
        Ok(match kind {
            // The static noun catalogue (names, families, fixed labels); no device needed
            "catalog" => catalog::catalog_json(),
            "learnArm" => {
                self.cs.learn = None;
                // The device lock for the whole learn window (the 10 s the
                // device listens plus the UI's margin), released by the result,
                // a cancel, or a refused arm (macOS `csIrLearnArm`)
                self.ir_learn_lock = None;
                if let Some(t) = self.device_manager.transport() {
                    match crate::link::client::lock::acquire(&t, "Learning an IR code", Duration::from_secs(15)) {
                        Some(guard) => self.ir_learn_lock = Some(guard),
                        None => return Ok(json!({ "ok": false, "locked": true })),
                    }
                }
                // VC_ERR_STATE: no receiver bound; VC_ERR_BUSY: the stored
                // settings are being put back
                let r = match self.cs_action(&vc::CS::IR_LEARN_ARM, 0) {
                    Ok(VcStatus::Ok) => return Ok(json!({ "ok": true })),
                    Ok(VcStatus::VcBusy) => Ok(json!({ "ok": false, "status": ST_BUSY })),
                    Ok(_) => Ok(json!({ "ok": false, "status": ST_NO_IR })),
                    Err(e) => Err(e),
                };
                self.ir_learn_lock = None;
                return r;
            }
            "learnCancel" => {
                let _ = self.cs_action(&vc::CS::IR_LEARN_CANCEL, 0);
                self.ir_learn_lock = None;
                json!({ "ok": true })
            }
            "learnRead" => {
                let b = match self.cs_get(&vc::CS::IR_LEARN_STATUS, 0) {
                    Ok(b) => b,
                    Err(e) => {
                        // The UI gives up on the learn after this read
                        self.ir_learn_lock = None;
                        return Err(e);
                    }
                };
                if b.len() < 8 {
                    self.ir_learn_lock = None;
                    return Ok(json!({ "ok": false }));
                }
                // A learn that is no longer armed has ended: its lock goes
                if b[0] != IR_LEARN_ARMED {
                    self.ir_learn_lock = None;
                }
                json!({ "ok": true, "state": b[0], "protocol": b[1], "code": u32_at(&b, 4) })
            }
            _ => self.cs_io(|io| io.apply(op))?,
        })
    }
}

impl CsIo<'_> {
    /// One device operation (everything but the catalogue and the IR learn,
    /// which `DspiCore::cs_apply` keeps for its lock): {ok, status, ...}.
    pub(crate) fn apply(&mut self, op: &Value) -> Result<Value> {
        let kind = op.get("op").and_then(Value::as_str).unwrap_or("");
        let idx = jn(op, "index").clamp(0, 255) as usize;
        let done = |st: u8| json!({ "ok": st == 0, "status": st });
        Ok(match kind {
            "refresh" => {
                self.cs_fetch_all()?;
                json!({ "ok": true })
            }
            "refreshStatus" => {
                self.cs_read_status();
                json!({ "ok": true })
            }
            "binding" if idx < CS_MAX_BINDINGS => {
                let b = Binding::from_json(op.get("binding").unwrap_or(&Value::Null));
                let st = self.cs_set(&vc::CS::BINDING, idx as u16, &b.encode(), idx as u8)?;
                self.cs_read_binding(idx);
                self.cs_read_status();
                // Always (macOS): a slot that stops being aux reads 0 there too
                self.cs_read_aux();
                if b.kind == 8 {
                    self.cs_read_display();
                }
                done(st)
            }
            "name" if idx < CS_MAX_BINDINGS => {
                // One NUL clears: an empty OUT never reaches the firmware
                let text = op.get("name").and_then(Value::as_str).unwrap_or("");
                let data: Vec<u8> = if text.is_empty() { vec![0] } else { name_bytes(text)[..text.len().min(31)].to_vec() };
                let st = self.cs_set(&vc::CS::SLOT_NAME, idx as u16, &data, idx as u8)?;
                self.cs_read_binding(idx);
                done(st)
            }
            "ir" if idx < CS_MAX_IR => {
                let c = IrCommand::from_json(op.get("command").unwrap_or(&Value::Null));
                let st = self.cs_set(&vc::CS::IR_CMD, idx as u16, &c.encode(), 0x80 | idx as u8)?;
                if let Some(c) = self.cs_get(&vc::CS::IR_CMD, idx as u16).ok().and_then(|b| IrCommand::parse(&b)) {
                    self.cs.ir[idx] = c;
                }
                self.cs_read_status();
                done(st)
            }
            "macro" if idx < CS_MAX_MACROS => {
                let m = Macro::from_json(op.get("macro").unwrap_or(&Value::Null));
                let st = self.cs_write_macro(idx, &m);
                self.cs_read_status();
                done(st)
            }
            "automation" | "autoArm" | "autoStatus" => self.apply_automation(op)?,
            "displayConfig" => {
                let d = DisplayConfig::from_json(op.get("config").unwrap_or(&Value::Null), &self.cs.display);
                let st = self.cs_set(&vc::CS::DISPLAY_CONFIG, 0, &d.encode_for(self.cs.caps_version), 0x50)?;
                // The config, the status and the panel's state, not every
                // page (macOS `performDisplayCfgSet`)
                self.cs_read_display_config();
                self.cs_read_status();
                self.cs_read_display_status();
                done(st)
            }
            "displayPage" if idx < CS_MAX_PAGES => {
                let p = DisplayPage::from_json(op.get("page").unwrap_or(&Value::Null));
                let st = self.cs_set(&vc::CS::DISPLAY_PAGE, idx as u16, &p.encode(), 0x50 | idx as u8)?;
                // That page and the status (macOS `performDisplayPageSet`)
                if let Some(p) = self.cs_get(&vc::CS::DISPLAY_PAGE, idx as u16).ok().and_then(|b| DisplayPage::parse(&b)) {
                    self.cs.pages[idx] = p;
                }
                self.cs_read_status();
                done(st)
            }
            "displayStatus" => {
                self.cs_read_display_status();
                json!({ "ok": true })
            }
            "macroFire" => {
                let st = match self.cs_action(&vc::CS::MACRO_FIRE, idx as u16)? {
                    VcStatus::Ok => 0,
                    VcStatus::VcBusy => ST_BUSY,
                    VcStatus::VcState => ST_CONDITION_FALSE,
                    VcStatus::VcBlocked => ST_USB_ONLY,
                    _ => ST_INVALID_MACRO,
                };
                self.cs_read_status();
                json!({ "ok": st == 0, "status": st })
            }
            "macroCancel" => {
                let ok = self.cs_action(&vc::CS::MACRO_CANCEL, 0)? == VcStatus::Ok;
                self.cs_read_status();
                json!({ "ok": ok })
            }
            "auxState" if idx < 16 => {
                let on = (jn(op, "on") != 0) as u8;
                self.dev.send_ok(&vc::CS::AUX_STATE, idx as u16, &[on])?;
                self.cs.aux_state[idx] = on;
                json!({ "ok": true })
            }
            "auxLevel" if idx < 16 => {
                let q8 = (op.get("percent").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 100.0) * 256.0).round() as u16;
                self.dev.send_ok(&vc::CS::AUX_LEVEL, idx as u16, &q8.to_le_bytes())?;
                self.cs.aux_level[idx] = q8.min(25600);
                json!({ "ok": true })
            }
            "auxRead" => {
                self.cs_read_aux();
                json!({ "ok": true })
            }
            _ => json!({ "ok": false, "error": format!("unknown operation {kind}") }),
        })
    }

}

impl DspiCore {
    /// GPIOs held by live bindings, as (pin, slot): a binding reserves its
    /// pins only while its active bit is set.
    pub fn cs_pin_uses(&self) -> Vec<(u8, u8)> {
        let s = &self.cs.status;
        let active = if s.len() >= 6 { u16_at(s, 4) } else { 0 };
        let mut out = Vec::new();
        for (slot, b) in self.cs.bindings[..self.cs.max_bindings as usize].iter().enumerate() {
            if b.kind == 0 || active & (1 << slot) == 0 {
                continue;
            }
            out.push((b.gpio[0], slot as u8));
            if b.gpio[1] != 0xFF {
                out.push((b.gpio[1], slot as u8));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Over a slow link each STATUS read takes a while: the wait still gets
    /// its 25 polls (macOS `pollCsDeferred`), not a 600 ms clock that a link
    /// with 40 ms reads exhausts in about 13 (review m21).
    #[test]
    fn a_deferred_set_gets_its_polls_on_a_slow_link() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;
        let reads = Arc::new(AtomicU32::new(0));
        let n = Arc::clone(&reads);
        let t = crate::transport::mock::MockTransport::new(move |r| {
            if r.id() == vc::CS::STATUS.id {
                thread::sleep(Duration::from_millis(40));
                let i = n.fetch_add(1, Ordering::SeqCst);
                Ok(vec![if i < 19 { ST_PENDING } else { 0 }, 7, 0, 0])
            } else {
                Ok(vec![0; r.w_length as usize])
            }
        });
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t);
        assert_eq!(c.cs_io(|io| Ok(io.cs_wait(7))).unwrap(), 0);
        assert_eq!(reads.load(Ordering::SeqCst), 20);
    }

    /// Over a link that queues writes (Wi-Fi), a SET the device refuses
    /// answers that refusal; it does not poll STATUS and take the previous
    /// SET's result under the same tag for its own.
    #[test]
    fn a_refused_set_over_wifi_reports_the_refusal() {
        use std::sync::atomic::Ordering;
        let t = crate::transport::mock::MockTransport::new(move |r| {
            if r.id() == vc::CS::IR_CMD.id && r.dir == crate::transport::Dir::Set {
                Err(VcStatus::VcValue)
            } else if r.id() == vc::CS::STATUS.id {
                // The previous SET under tag 0x80: done, OK
                Ok(vec![0, 0x80, 0, 0])
            } else {
                Ok(vec![0; r.w_length as usize])
            }
        });
        t.queues.store(true, Ordering::SeqCst);
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        let r = c.cs_io(|io| io.cs_set(&vc::CS::IR_CMD, 0, &[0u8; 16], 0x80));
        assert_eq!(r.unwrap(), ST_NO_ANSWER, "the refusal, not the earlier SET's OK");
        assert!(!t.requests().iter().any(|q| q.id() == vc::CS::STATUS.id), "no STATUS poll after a refusal");
    }

    /// Busy and USB-only are worded for the user (macOS `csSetAndPoll`).
    #[test]
    fn refusals_keep_their_reason() {
        for (answer, want) in [(VcStatus::VcBusy, ST_BUSY), (VcStatus::VcBlocked, ST_USB_ONLY), (VcStatus::VcValue, ST_NO_ANSWER)] {
            let t = crate::transport::mock::MockTransport::new(move |r| {
                if r.dir == crate::transport::Dir::Set { Err(answer) } else { Ok(vec![0; r.w_length as usize]) }
            });
            let mut c = DspiCore::new();
            c.device_manager.attach_for_test(t);
            let r = c.cs_apply(&json!({ "op": "displayPage", "index": 1, "page": { "noun": 0, "flags": 1 } })).unwrap();
            assert_eq!((r["ok"].clone(), r["status"].clone()), (json!(false), json!(want)));
        }
        for (answer, want) in [(VcStatus::VcState, ST_CONDITION_FALSE), (VcStatus::VcBlocked, ST_USB_ONLY),
                               (VcStatus::VcBusy, ST_BUSY), (VcStatus::VcAddress, ST_INVALID_MACRO)] {
            let t = crate::transport::mock::MockTransport::new(move |r| {
                if r.id() == vc::CS::MACRO_FIRE.id { Err(answer) } else { Ok(vec![0; r.w_length as usize]) }
            });
            let mut c = DspiCore::new();
            c.device_manager.attach_for_test(t);
            let r = c.cs_apply(&json!({ "op": "macroFire", "index": 0 })).unwrap();
            assert_eq!(r["status"], want);
        }
    }

    /// The V42 records: same lengths as before, other places (macOS
    /// `testBindingRecordRoundTrip` and its neighbours).
    #[test]
    fn binding_round_trip() {
        let b = Binding { kind: 4, noun: 17, action: 1, flags: 0x0A, gpio: [3, 4], targets: 0x0103, event: 5, index: 6,
                          base_bright: 7, value: -256, step: 128, range_min: -15360, range_max: 1,
                          on_delay: 50, off_delay: 0x0201, extras: 8 };
        let e = b.encode();
        assert_eq!(e, [4, 17, 1, 0x0A, 3, 4, 0x03, 0x01, 5, 6, 7, 8, 0x00, 0xFF, 0x80, 0x00, 0x00, 0xC4, 1, 0,
                       50, 0, 0x01, 0x02]);
        assert_eq!(Binding::parse(&e), Some(b));
        assert_eq!(Binding::from_json(&b.json()), b);
    }

    #[test]
    fn ir_macro_and_page_layouts() {
        let c = IrCommand { noun: 17, action: 2, flags: 0x10, targets: 0x0201, index: 3, protocol: 1, value: 4, step: 256, code: 0x20DF10EF };
        let e = c.encode();
        assert_eq!(e, [17, 2, 0x10, 3, 0x01, 0x02, 4, 0, 0, 1, 1, 0, 0xEF, 0x10, 0xDF, 0x20]);
        assert_eq!(IrCommand::parse(&e), Some(c));
        assert_eq!(IrCommand::from_json(&c.json()), c);
        let mut m = [0u8; 132];
        m[..4].copy_from_slice(b"Film");
        m[32] = 2;
        m[36] = 7;
        m[36 + 10..36 + 12].copy_from_slice(&150u16.to_le_bytes());
        m[48] = 0;
        let mac = Macro::parse(&m).unwrap();
        assert_eq!((mac.name.as_str(), mac.steps.len(), mac.steps[0].noun, mac.steps[0].pre_delay), ("Film", 2, 7, 150));
        let s = MacroStep { noun: 6, action: 5, flags: 4, targets: 0x8001, index: 9, value: 2, step: 3, pre_delay: 30 };
        assert_eq!(s.encode(), [6, 5, 4, 9, 0x01, 0x80, 2, 0, 3, 0, 30, 0]);
        assert_eq!(MacroStep::parse(&s.encode()), s);
        let p = DisplayPage { noun: 21, index: 4, targets: 0x0301, flags: 5, label: "Kühlschrank".into() };
        let e = p.encode();
        assert_eq!(&e[..5], &[21, 4, 0x01, 0x03, 5]);
        assert_eq!((DisplayPage::parse(&e), DisplayPage::from_json(&p.json())), (Some(p.clone()), p));
        // 18 bytes at most, whole characters, always a NUL
        let long = DisplayPage { label: "seventeen letters\u{fc}\u{fc}".into(), ..Default::default() };
        let e = long.encode();
        assert_eq!((DisplayPage::parse(&e).unwrap().label.as_str(), e[22], e[23]), ("seventeen letters", 0, 0));
        assert_eq!(DisplayPage::default().encode(), [0u8; 24]);
    }

    /// Caps v30 is 51 bytes: IR commands, macros and steps follow the types;
    /// the running macro and the macro results moved in the extended status.
    #[test]
    fn caps_v30_and_extended_status() {
        use crate::transport::Dir;
        let t = crate::transport::mock::MockTransport::new(move |r| {
            if r.dir == Dir::Set {
                return Ok(vec![]);
            }
            Ok(match r.id() {
                id if id == vc::CS::CAPS.id => {
                    let mut c = vec![30, 16, 11, 0];
                    c.extend_from_slice(&[0u8; 44]);
                    c.extend_from_slice(&[16, 8, 7]);
                    c
                }
                id if id == vc::CS::EXT_STATUS.id => vec![8, 8, 2, 5, 0, 0x21, 0, 0, 0, 0, 0, 0],
                _ => vec![0; r.w_length as usize],
            })
        });
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t);
        c.cs_fetch_all().unwrap();
        assert_eq!((c.cs.caps_version, c.cs.max_ir, c.cs.max_macros, c.cs.max_steps), (30, 16, 8, 7));
        let s = c.cs_snapshot();
        assert_eq!((s["runs"]["running"].clone(), s["runs"]["step"].clone()), (json!(2), json!(5)));
        assert_eq!(s["runs"]["macroStatus"][1], 0x21);
        assert_eq!(s["triggers"].as_array().unwrap().len(), 8);
        assert!(s.get("groups").is_none());
    }

    /// A refused step leaves the header alone: the macro never runs the
    /// steps that were not written.
    #[test]
    fn a_refused_step_stops_the_macro_write() {
        let t = crate::transport::mock::MockTransport::new(move |r| {
            if r.dir == crate::transport::Dir::Set { return Ok(vec![]); }
            Ok(if r.id() == vc::CS::STATUS.id { vec![0x21, 0x60, 16, 0] } else { vec![0; r.w_length as usize] })
        });
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        c.cs.max_steps = 8;
        let r = c.cs_apply(&json!({ "op": "macro", "index": 0, "macro": { "name": "A", "steps": [{ "noun": 1 }] } })).unwrap();
        assert_eq!(r["status"], 0x21);
        assert!(!t.requests().iter().any(|q| q.id() == vc::CS::MACRO_HEADER.id));
    }

    #[test]
    fn display_config_round_trip() {
        let d = DisplayConfig { mode: 1, home_page: 2, dwell: 50, overlay_hold: 20, brightness: 200, flags: 0x05,
                                edit_timeout: 100, scroll_step: 7 };
        assert_eq!(d.encode()[10], 7);
        assert_eq!(DisplayConfig::parse(&d.encode()), d);
        assert_eq!(DisplayConfig::from_json(&d.json(), &DisplayConfig::default()), d);
        // The UI leaves the scroll speed out: the device's value is kept
        let mut ui = d.json();
        ui.as_object_mut().unwrap().remove("scrollStep");
        assert_eq!(DisplayConfig::from_json(&ui, &d).scroll_step, 7);
        // Zeroed only for caps before v24, which refuse byte 10
        assert_eq!(d.encode_for(24)[10], 7);
        assert_eq!(d.encode_for(23)[10], 0);
    }

    /// IR learn holds the device lock from arm to its result (macOS dbbab79):
    /// a refused lock sends nothing; a failed arm, a cancel and a finished
    /// read each let it go
    #[test]
    fn ir_learn_holds_the_device_lock() {
        use crate::transport::{mock::MockTransport, Dir};
        use std::sync::{atomic::{AtomicU8, Ordering}, Arc};
        let state = Arc::new(AtomicU8::new(IR_LEARN_ARMED));
        let st = state.clone();
        let t = MockTransport::new(move |r| {
            if r.dir == Dir::Set {
                return Ok(vec![]);
            }
            if r.id() == vc::CS::IR_LEARN_STATUS.id {
                return Ok(vec![st.load(Ordering::SeqCst), 1, 0, 0, 0xEF, 0x10, 0xDF, 0x20]);
            }
            Ok(vec![0; 64])
        });
        let mut c = crate::DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        let locks = || *t.lock.lock().unwrap();

        // Armed: held until a read finds the learn over
        assert_eq!(c.cs_apply(&json!({ "op": "learnArm" })).unwrap()["ok"], true);
        assert_eq!(locks(), (true, 1, 0));
        assert_eq!(c.cs_apply(&json!({ "op": "learnRead" })).unwrap()["state"], IR_LEARN_ARMED);
        assert_eq!(locks().2, 0, "still listening: still held");
        state.store(2, Ordering::SeqCst);
        assert_eq!(c.cs_apply(&json!({ "op": "learnRead" })).unwrap()["code"], 0x20DF10EFu32);
        assert_eq!(locks(), (true, 1, 1));

        // Cancelled
        c.cs_apply(&json!({ "op": "learnArm" })).unwrap();
        c.cs_apply(&json!({ "op": "learnCancel" })).unwrap();
        assert_eq!(locks(), (true, 2, 2));

        // Refused: nothing is sent
        t.lock.lock().unwrap().0 = false;
        let sent = t.requests().len();
        let r = c.cs_apply(&json!({ "op": "learnArm" })).unwrap();
        assert_eq!((r["ok"].clone(), r["locked"].clone()), (json!(false), json!(true)));
        assert_eq!(t.requests().len(), sent);
        assert_eq!(locks(), (false, 2, 2));
    }

}
