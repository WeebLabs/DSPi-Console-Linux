//! Applying many pin settings at once: a port of the macOS Console's
//! `PinIOApply.swift` and `PinIOApplyDevice.swift`.
//!
//! Firmware 1.1.7 lets a function hold its pins only while it is in use
//! (pin_availability_query_spec.md 4.6). A pin SET on a function that is off
//! is a store that cannot conflict; switching a function on, or moving one
//! that runs, is checked against every other active claim. A sequence of
//! plain SETs in the old order (types, then pins, then enables) is refused
//! part-way, so the preset-file import goes through this routine:
//!
//!   1. release   switch off what is off in the target or about to move
//!   2. store     write the pins of everything now off
//!   3. move      move the functions that stay on, repeating while any move
//!                lands, and break a swap through a temporary pin
//!   4. start     switch things on again, checking every answer
//!
//! It works from the device's answers. The one pin rule it copies is the PWM
//! pair (`pwm_pins_pair`), to track the right pin a left-pin SET moves.
//! Input blocks (S/PDIF, I2S, ADAT) hold their pins while on, selected or
//! not, so the input source itself never needs a pin; it only steps aside
//! when the target switches its block off.

use std::collections::{BTreeMap, HashSet};
use std::thread;
use std::time::{Duration, Instant};

use crate::protocol::*;
use crate::types::*;
use crate::registry::{vc, VendorCommand};
use crate::transport::{LegacyStatusFamily, VcStatus, PIN_CONFIG_WIRED_ONLY};
use crate::DspiCore;

/// ADAT input pin that is not set (it ships unset).
pub const ADAT_INPUT_PIN_UNSET: u8 = 0xFF;
/// Default PWM right pin per output slot: each default data pin's partner.
pub const OUTPUT_PIN_R_DEFAULTS: [u8; 4] = [7, 6, 9, 8];
const I2S_CLOCK_PIN_MODE_SPLIT: u8 = 1;
const I2S_CLOCK_MODE_SLAVE: u8 = 1;

/// PWM slice of a GPIO (firmware `pwm_gpio_to_slice_num`).
pub fn pwm_slice(gpio: u8) -> u8 {
    if gpio < 32 { (gpio >> 1) & 7 } else { 8 + ((gpio >> 1) & 3) }
}

/// Whether two pins are the A and B outputs of one slice, the only valid PWM pair.
pub fn pwm_pins_pair(a: u8, b: u8) -> bool {
    a != b && pwm_slice(a) == pwm_slice(b) && (a & 1) != (b & 1)
}

/// A hardware IO configuration. As a target, None means "leave it as it
/// is"; as the current state, None means "this board does not have it".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PinIoConfig {
    pub slot_types: Option<Vec<u8>>,
    /// By slot: the data pin, which is also a PWM slot's left pin.
    pub output_pins: Option<Vec<u8>>,
    /// By slot: the PWM right pin, stored for every slot type.
    pub output_pins_r: Option<Vec<u8>>,
    pub pwm_levels: Option<Vec<u8>>,
    /// The main outputs' switch (OUTPUT.ENABLE; None on a board without one)
    /// and how many slots run. A slot that does not run holds no pins.
    pub outputs_on: Option<bool>,
    pub output_count: Option<u8>,
    /// Index 0 the master or unified pair, 1 the slave pair.
    pub bck_pins: Option<Vec<u8>>,
    pub clock_pin_mode: Option<u8>,
    pub clock_mode: Option<u8>,
    pub mck_enabled: Option<bool>,
    pub mck_pin: Option<u8>,
    /// 0 = 128 x fs, 1 = 256 x fs.
    pub mck_multiplier: Option<u8>,
    pub spdif_pins: Option<Vec<u8>>,
    /// The S/PDIF input block: a switch and a count. While on, inputs
    /// 0..count hold their pins whether or not one is selected.
    pub spdif_enabled: Option<bool>,
    pub spdif_count: Option<u8>,
    /// The I2S input block switch. While on it holds the clock pair and the
    /// data pins of the counted pairs, selected or not.
    pub i2s_enabled: Option<bool>,
    pub i2s_channels: Option<u8>,
    pub i2s_rx_pins: Option<Vec<u8>>,
    /// 0 = 44.1k, 1 = 48k, 2 = 96k.
    pub i2s_rate: Option<u8>,
    pub input_source: Option<u8>,
    pub adat_pin: Option<u8>,
    pub adat_enabled: Option<bool>,
    pub adat_in_pin: Option<u8>,
    pub adat_in_clock_mode: Option<u8>,
    pub adat_in_enabled: Option<bool>,
}

/// One SET the routine can issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinIoOp {
    SlotType(usize, u8),
    OutputPin(usize, u8),
    OutputPinR(usize, u8),
    PwmLevel(usize, u8),
    OutputsEnable(bool),
    OutputCount(u8),
    BckPin(usize, u8),
    ClockPinMode(u8),
    ClockMode(u8),
    MckEnable(bool),
    MckPin(u8),
    MckMultiplier(u8),
    SpdifPin(usize, u8),
    SpdifEnable(bool),
    SpdifCount(u8),
    I2sEnable(bool),
    I2sChannels(u8),
    I2sRxPin(usize, u8),
    I2sRate(u8),
    InputSource(u8),
    AdatPin(u8),
    AdatEnable(bool),
    AdatInPin(u8),
    AdatInClockMode(u8),
    AdatInEnable(bool),
}

impl PinIoOp {
    /// The function (claim id, index) whose own pins never stand in the way.
    fn pin_owner(self) -> Option<(u8, u8)> {
        use crate::pinmap::function::*;
        use PinIoOp::*;
        match self {
            SlotType(i, _) | OutputPin(i, _) | OutputPinR(i, _) => Some((OUTPUT, i as u8)),
            BckPin(role, _) => Some((I2S_CLOCK, role as u8)),
            MckEnable(_) | MckPin(_) => Some((MCK, 0)),
            SpdifPin(i, _) => Some((SPDIF_RX, i as u8)),
            I2sRxPin(i, _) => Some((I2S_RX, i as u8)),
            AdatPin(_) | AdatEnable(_) => Some((ADAT_TX, 0)),
            AdatInPin(_) | AdatInEnable(_) => Some((ADAT_RX, 0)),
            _ => None,
        }
    }
}

/// What the routine needs from a device. Statuses are PIN_CONFIG_* bytes,
/// 0xFF when there was no answer.
pub trait PinIoDevice {
    fn perform(&mut self, op: PinIoOp) -> u8;
    /// After an accepted SET the device applies on its main loop (an output
    /// type, the input source, the I2S clock mode): wait (bounded) until it
    /// reads back. The firmware compares later SETs with the live value, so
    /// the routine must not go on while the switch is still queued.
    fn wait_for_apply(&mut self, op: PinIoOp) -> bool;
    /// The fresh free mask of an output pin, for choosing a temporary pin.
    fn free_mask_output(&mut self, index: usize) -> Option<u64>;
    fn free_mask_spdif(&mut self, input: usize) -> Option<u64>;
    fn free_mask_i2s(&mut self, pair: usize) -> Option<u64>;
    /// Every GPIO with any claim, active or stored.
    fn claimed_pins(&mut self) -> Option<HashSet<u8>>;
    /// Who holds `pins`, for the report of a refused op.
    fn conflict_text(&mut self, op: PinIoOp, pins: &[u8]) -> Option<String>;
    /// False once the device changed (abort the run).
    fn still_current(&mut self) -> bool {
        true
    }
    /// How much of the run is done, 0..1.
    fn progress(&mut self, _done: f32) {}
}

/// A pending move of a function that stays in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mover {
    Output(usize),
    Spdif(usize),
    I2sRx(usize),
    Bck(usize),
    AdatTx,
    AdatRx,
}

impl Mover {
    fn is_input(self) -> bool {
        matches!(self, Mover::Spdif(_) | Mover::I2sRx(_) | Mover::AdatRx)
    }
}

fn at<T: Copy>(v: &Option<Vec<T>>, i: usize) -> Option<T> {
    v.as_ref().and_then(|a| a.get(i).copied())
}

fn set_at<T>(v: &mut Option<Vec<T>>, i: usize, x: T) {
    if let Some(e) = v.as_mut().and_then(|a| a.get_mut(i)) {
        *e = x;
    }
}

/// A target value that differs from the current one.
fn change<T: PartialEq + Copy>(t: Option<T>, c: Option<T>) -> Option<T> {
    match (t, c) {
        (Some(t), Some(c)) if t != c => Some(t),
        _ => None,
    }
}

fn element<T: PartialEq + Copy>(t: &Option<Vec<T>>, c: &Option<Vec<T>>, i: usize) -> Option<T> {
    match (at(t, i), at(c, i)) {
        (Some(t), Some(c)) if t != c => Some(t),
        _ => None,
    }
}

fn pins_in(mask: u64) -> impl Iterator<Item = u8> {
    (0..64u8).filter(move |&p| mask & (1u64 << p) != 0)
}


pub struct PinIoApply<'d, D: PinIoDevice> {
    device: &'d mut D,
    cur: PinIoConfig,
    orig: PinIoConfig,
    tgt: PinIoConfig,
    pub problems: Vec<String>,
    pub notes: Vec<String>,
    /// Slots switched to S/PDIF only so their pins could move, with the type they had.
    parked: BTreeMap<usize, u8>,
}

impl<'d, D: PinIoDevice> PinIoApply<'d, D> {
    pub fn new(device: &'d mut D, current: PinIoConfig, target: PinIoConfig) -> Self {
        let mut t = target;
        let mut kept: Option<String> = None;
        // A target that leaves the source alone keeps the block of the source
        // that is playing, as the firmware's own restores do, rather than
        // knocking the device back to USB.
        if t.input_source.is_none() {
            if let Some(src) = current.input_source {
                match src {
                    INPUT_SOURCE_I2S if t.i2s_enabled == Some(false) => {
                        t.i2s_enabled = Some(true);
                        kept = Some("The I2S input".into());
                    }
                    INPUT_SOURCE_ADAT if t.adat_in_enabled == Some(false) => {
                        t.adat_in_enabled = Some(true);
                        kept = Some("The ADAT input".into());
                    }
                    _ => {
                        if let Some(i) = spdif_index(src) {
                            if t.spdif_enabled == Some(false) {
                                t.spdif_enabled = Some(true);
                                kept = Some("The S/PDIF input".into());
                            }
                            if let Some(n) = t.spdif_count {
                                if n <= i {
                                    t.spdif_count = Some(i + 1);
                                    kept = Some(format!("S/PDIF input {}", i + 1));
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut notes = Vec::new();
        if let Some(k) = kept {
            notes.push(format!("{k} stayed on because it is the input source"));
        }
        Self { device, orig: current.clone(), cur: current, tgt: t, problems: Vec::new(), notes, parked: BTreeMap::new() }
    }

    // ── Naming ──

    fn name(op: PinIoOp) -> String {
        use PinIoOp::*;
        match op {
            SlotType(s, t) => {
                if t == OUTPUT_TYPE_PWM { format!("Output {} switch to PWM", s + 1) } else { format!("Output {} type", s + 1) }
            }
            OutputPin(i, _) => format!("Output {} GPIO", i + 1),
            OutputPinR(i, _) => format!("Output {} PWM right GPIO", i + 1),
            PwmLevel(i, _) => format!("Output {} PWM level", i + 1),
            OutputsEnable(_) => "Main outputs".into(),
            OutputCount(_) => "Main output count".into(),
            BckPin(r, _) => if r == 0 { "I2S BCK pin".into() } else { "I2S slave BCK pin".into() },
            ClockPinMode(_) => "I2S clock pin mode".into(),
            ClockMode(_) => "I2S clock mode".into(),
            MckEnable(_) => "MCK enable".into(),
            MckPin(_) => "MCK pin".into(),
            MckMultiplier(_) => "MCK multiplier".into(),
            SpdifPin(i, _) => if i == 0 { "S/PDIF RX pin".into() } else { format!("S/PDIF {} RX pin", i + 1) },
            SpdifEnable(_) => "S/PDIF input".into(),
            SpdifCount(_) => "S/PDIF input count".into(),
            I2sEnable(_) => "I2S input".into(),
            I2sChannels(_) => "I2S input channels".into(),
            I2sRxPin(p, _) => format!("I2S serial data {} pin", p + 1),
            I2sRate(_) => "I2S input rate".into(),
            InputSource(_) => "Input source".into(),
            AdatPin(_) => "ADAT output pin".into(),
            AdatEnable(_) => "ADAT output enable".into(),
            AdatInPin(_) => "ADAT input pin".into(),
            AdatInClockMode(_) => "ADAT input clock mode".into(),
            AdatInEnable(_) => "ADAT input enable".into(),
        }
    }

    fn describe(status: u8, op: PinIoOp) -> String {
        if let PinIoOp::SlotType(_, OUTPUT_TYPE_PWM) = op {
            match status {
                PIN_CONFIG_OUTPUT_ACTIVE => return "needs an output latency of 3 ms or more at a rate PWM supports".into(),
                PIN_CONFIG_INVALID_PIN => return "its two pins are not one PWM slice".into(),
                _ => {}
            }
        }
        if matches!(op, PinIoOp::OutputsEnable(_) | PinIoOp::OutputCount(_)) {
            match status {
                PIN_CONFIG_OUTPUT_ACTIVE => return "a PWM output needs an output latency of 3 ms or more at a rate PWM supports".into(),
                PIN_CONFIG_INVALID_PIN => return "an output that would start has invalid pins".into(),
                _ => {}
            }
        }
        if matches!(op, PinIoOp::OutputPinR(..)) && status == PIN_CONFIG_INVALID_PIN {
            return "not the PWM partner of the left pin".into();
        }
        match status {
            PIN_CONFIG_INVALID_PIN => "invalid pin".into(),
            PIN_CONFIG_PIN_IN_USE => "pin already in use".into(),
            PIN_CONFIG_INVALID_OUTPUT => "not available on this device".into(),
            PIN_CONFIG_OUTPUT_ACTIVE => "busy, switch it off first".into(),
            PIN_CONFIG_INVALID_PARAM => "invalid value".into(),
            PIN_CONFIG_WIRED_ONLY => "available over USB only".into(),
            s => format!("status 0x{s:02X}"),
        }
    }

    // ── State ──

    /// Issue `op`; on success record it in `cur`. Reports a refusal unless `quiet`.
    fn send(&mut self, op: PinIoOp, quiet: bool) -> bool {
        let status = self.device.perform(op);
        if status != PIN_CONFIG_SUCCESS {
            if !quiet {
                let mut text = match status {
                    0xFF => format!("{} not changed: the device did not answer", Self::name(op)),
                    PIN_CONFIG_WIRED_ONLY => format!("{} not changed: available over USB only", Self::name(op)),
                    _ => format!("{} rejected by the device ({})", Self::name(op), Self::describe(status, op)),
                };
                if status == PIN_CONFIG_PIN_IN_USE {
                    let pins = self.pins_needed(op);
                    if let Some(who) = self.device.conflict_text(op, &pins) {
                        text += &format!(": {who}");
                    }
                }
                self.problems.push(text);
            }
            return false;
        }
        if Self::is_deferred(op) && !self.device.wait_for_apply(op) {
            self.problems.push(format!("{} did not take effect on the device in time", Self::name(op)));
            return false;
        }
        self.apply(op);
        true
    }

    /// SETs the device only queues; see `PinIoDevice::wait_for_apply`.
    pub fn is_deferred(op: PinIoOp) -> bool {
        matches!(op, PinIoOp::SlotType(..) | PinIoOp::OutputsEnable(_) | PinIoOp::OutputCount(_) | PinIoOp::InputSource(_)
            | PinIoOp::ClockMode(_))
    }

    /// The pins `op` would take, from the routine's own view of the device.
    fn pins_needed(&self, op: PinIoOp) -> Vec<u8> {
        use PinIoOp::*;
        let pair = self.active_clock_pair();
        let clock: Vec<u8> = at(&self.cur.bck_pins, pair).map(|p| vec![p, p.wrapping_add(1)]).unwrap_or_default();
        match op {
            OutputPin(_, p) | SpdifPin(_, p) | I2sRxPin(_, p) | MckPin(p) | AdatPin(p) | AdatInPin(p) | OutputPinR(_, p) => {
                vec![p]
            }
            BckPin(_, p) => vec![p, p.wrapping_add(1)],
            SlotType(s, OUTPUT_TYPE_PWM) => [at(&self.cur.output_pins, s), at(&self.cur.output_pins_r, s)].into_iter().flatten().collect(),
            OutputsEnable(on) => if on { self.start_pins(0, self.running_count(), clock) } else { vec![] },
            OutputCount(n) => {
                let have = self.running_count();
                if self.cur.outputs_on != Some(false) && n as usize > have { self.start_pins(have, n as usize, clock) } else { vec![] }
            }
            MckEnable(_) => self.cur.mck_pin.into_iter().collect(),
            SpdifEnable(_) => self.spdif_pins(0, self.cur.spdif_count.unwrap_or(1) as usize),
            SpdifCount(n) => {
                let have = self.cur.spdif_count.unwrap_or(1);
                if self.cur.spdif_enabled == Some(true) && n > have { self.spdif_pins(have as usize, n as usize) } else { vec![] }
            }
            I2sEnable(_) => {
                let pairs = (self.cur.i2s_channels.unwrap_or(2) / 2) as usize;
                let data: Vec<u8> = self.cur.i2s_rx_pins.as_ref().map(|p| p.iter().take(pairs).copied().collect()).unwrap_or_default();
                let mut v = if self.any_i2s_slot() { vec![] } else { clock };
                v.extend(data);
                v
            }
            AdatEnable(_) => self.cur.adat_pin.into_iter().collect(),
            AdatInEnable(_) => self.cur.adat_in_pin.into_iter().collect(),
            SlotType(..) | ClockMode(_) | ClockPinMode(_) => clock,
            // The pairs already running hold their own pins
            I2sChannels(n) => {
                let have = (self.cur.i2s_channels.unwrap_or(2) / 2) as usize;
                self.cur.i2s_rx_pins.as_ref().map(|p| p.iter().take((n / 2) as usize).skip(have).copied().collect()).unwrap_or_default()
            }
            _ => vec![],
        }
    }

    /// The pins slots `from..to` take when they start, with the clock pair if
    /// they bring it up.
    fn start_pins(&self, from: usize, to: usize, clock: Vec<u8>) -> Vec<u8> {
        let (mut pins, mut starts_clocks) = (vec![], false);
        for s in from..to {
            let (Some(kind), Some(left)) = (at(&self.cur.slot_types, s), at(&self.cur.output_pins, s)) else { continue };
            pins.push(left);
            if kind == OUTPUT_TYPE_PWM {
                pins.extend(at(&self.cur.output_pins_r, s));
            }
            starts_clocks |= kind == OUTPUT_TYPE_I2S;
        }
        if starts_clocks && !self.any_i2s_slot() && !self.i2s_block_on() {
            pins.extend(clock);
        }
        pins
    }

    fn spdif_pins(&self, from: usize, to: usize) -> Vec<u8> {
        let Some(pins) = &self.cur.spdif_pins else { return vec![] };
        (from..to).filter(|&i| i < pins.len()).map(|i| pins[i]).collect()
    }

    fn apply(&mut self, op: PinIoOp) {
        use PinIoOp::*;
        let c = &mut self.cur;
        match op {
            SlotType(s, t) => set_at(&mut c.slot_types, s, t),
            OutputPin(i, p) => {
                set_at(&mut c.output_pins, i, p);
                // The device moves the right pin to the new pin's partner when the pair breaks.
                if let Some(r) = at(&c.output_pins_r, i) {
                    if !pwm_pins_pair(p, r) {
                        set_at(&mut c.output_pins_r, i, p ^ 1);
                    }
                }
            }
            OutputPinR(i, p) => set_at(&mut c.output_pins_r, i, p),
            PwmLevel(i, l) => set_at(&mut c.pwm_levels, i, l),
            OutputsEnable(on) => c.outputs_on = Some(on),
            OutputCount(n) => c.output_count = Some(n),
            BckPin(r, p) => set_at(&mut c.bck_pins, r, p),
            ClockPinMode(m) => c.clock_pin_mode = Some(m),
            ClockMode(m) => c.clock_mode = Some(m),
            MckEnable(e) => c.mck_enabled = Some(e),
            MckPin(p) => c.mck_pin = Some(p),
            MckMultiplier(m) => c.mck_multiplier = Some(m),
            SpdifPin(i, p) => set_at(&mut c.spdif_pins, i, p),
            SpdifEnable(e) => c.spdif_enabled = Some(e),
            SpdifCount(n) => c.spdif_count = Some(n),
            I2sEnable(e) => c.i2s_enabled = Some(e),
            I2sChannels(n) => c.i2s_channels = Some(n),
            I2sRxPin(i, p) => set_at(&mut c.i2s_rx_pins, i, p),
            I2sRate(r) => c.i2s_rate = Some(r),
            InputSource(s) => c.input_source = Some(s),
            AdatPin(p) => c.adat_pin = Some(p),
            AdatEnable(e) => c.adat_enabled = Some(e),
            AdatInPin(p) => c.adat_in_pin = Some(p),
            AdatInClockMode(m) => c.adat_in_clock_mode = Some(m),
            AdatInEnable(e) => c.adat_in_enabled = Some(e),
        }
    }

    /// Slots that run while the outputs are on.
    fn running_count(&self) -> usize {
        self.cur.output_count.map_or(self.cur.slot_types.as_ref().map_or(0, Vec::len), usize::from)
    }
    fn slot_in_use(&self, s: usize) -> bool {
        self.cur.outputs_on != Some(false) && s < self.running_count()
    }
    fn any_i2s_slot(&self) -> bool {
        self.cur.slot_types.as_ref().is_some_and(|t| (0..t.len()).any(|s| self.slot_in_use(s) && t[s] == OUTPUT_TYPE_I2S))
    }
    fn i2s_block_on(&self) -> bool {
        self.cur.i2s_enabled == Some(true)
    }
    /// The clock pair the running clocks use (firmware `outputs_clock_pair`).
    fn active_clock_pair(&self) -> usize {
        (self.cur.clock_pin_mode == Some(I2S_CLOCK_PIN_MODE_SPLIT) && self.cur.clock_mode == Some(I2S_CLOCK_MODE_SLAVE)) as usize
    }
    fn bck_in_use(&self, role: usize) -> bool {
        (self.any_i2s_slot() || self.i2s_block_on()) && role == self.active_clock_pair()
    }
    fn i2s_pair_in_use(&self, p: usize) -> bool {
        self.i2s_block_on() && p < (self.cur.i2s_channels.unwrap_or(2) / 2) as usize
    }
    fn spdif_in_use(&self, i: usize) -> bool {
        self.cur.spdif_enabled == Some(true) && i < self.cur.spdif_count.unwrap_or(1) as usize
    }
    /// Whether a slot's left or right pin changes in this apply.
    fn slot_pins_move(&self, s: usize) -> bool {
        element(&self.tgt.output_pins, &self.cur.output_pins, s).is_some()
            || element(&self.tgt.output_pins_r, &self.cur.output_pins_r, s).is_some()
    }

    // ── Run ──

    pub fn run(&mut self) {
        let phases = [Self::release, Self::store, Self::do_move, Self::start];
        for (i, phase) in phases.iter().enumerate() {
            if !self.device.still_current() {
                return;
            }
            phase(self);
            self.device.progress((i + 1) as f32 / phases.len() as f32);
        }
    }

    /// Whether `source` can be selected with the input blocks in `c`. The
    /// device refuses a source whose block is off (VC_ERR_STATE), and refuses
    /// to switch off or cut the block of the active or pending source.
    fn source_usable(source: u8, c: &PinIoConfig) -> bool {
        match source {
            INPUT_SOURCE_USB => true,
            INPUT_SOURCE_ADAT => c.adat_in_enabled == Some(true),
            INPUT_SOURCE_I2S => c.i2s_enabled == Some(true),
            INPUT_SOURCE_SPDIF => c.spdif_enabled.unwrap_or(true),
            4..=6 => {
                let i = source - INPUT_SOURCE_SPDIF2 + 1;
                c.spdif_enabled == Some(true) && i < c.spdif_count.unwrap_or(1)
            }
            _ => true,
        }
    }

    /// The source the device should end on.
    fn final_source(&self) -> Option<u8> {
        self.tgt.input_source.or(self.orig.input_source)
    }

    fn release(&mut self) {
        // The source steps aside first when its input block is about to be
        // switched off or cut below it.
        if let Some(src) = self.cur.input_source {
            let mut after = self.cur.clone();
            if self.tgt.adat_in_enabled == Some(false) { after.adat_in_enabled = Some(false); }
            if self.tgt.i2s_enabled == Some(false) { after.i2s_enabled = Some(false); }
            if self.tgt.spdif_enabled == Some(false) { after.spdif_enabled = Some(false); }
            if let (Some(n), Some(c)) = (self.tgt.spdif_count, after.spdif_count) {
                if n < c { after.spdif_count = Some(n); }
            }
            if !Self::source_usable(src, &after) {
                let interim = self.final_source().filter(|&s| Self::source_usable(s, &after)).unwrap_or(INPUT_SOURCE_USB);
                self.send(PinIoOp::InputSource(interim), false);
            }
        }
        // Input blocks and counts that end off or smaller.
        if let Some(n) = change(self.tgt.spdif_count, self.cur.spdif_count) {
            if n < self.cur.spdif_count.unwrap_or(0) { self.send(PinIoOp::SpdifCount(n), false); }
        }
        if self.cur.spdif_enabled == Some(true) && self.tgt.spdif_enabled == Some(false) {
            self.send(PinIoOp::SpdifEnable(false), false);
        }
        if self.cur.i2s_enabled == Some(true) && self.tgt.i2s_enabled == Some(false) {
            self.send(PinIoOp::I2sEnable(false), false);
        }
        if let Some(n) = change(self.tgt.i2s_channels, self.cur.i2s_channels) {
            if n < self.cur.i2s_channels.unwrap_or(0) { self.send(PinIoOp::I2sChannels(n), false); }
        }
        // Outputs that end switched off or past a smaller count stop first, so
        // their pins are free for the rest and their own changes are stores.
        if self.cur.outputs_on == Some(true) && self.tgt.outputs_on == Some(false) {
            self.send(PinIoOp::OutputsEnable(false), false);
        }
        if let Some(n) = change(self.tgt.output_count, self.cur.output_count) {
            if n < self.cur.output_count.unwrap_or(0) { self.send(PinIoOp::OutputCount(n), false); }
        }
        // Slots that end as another type go through S/PDIF.
        if let Some(types) = self.cur.slot_types.clone() {
            for s in 0..types.len() {
                if self.slot_in_use(s) && types[s] != OUTPUT_TYPE_SPDIF && element(&self.tgt.slot_types, &self.cur.slot_types, s).is_some() {
                    self.send(PinIoOp::SlotType(s, OUTPUT_TYPE_SPDIF), false);
                }
            }
        }
        // A PWM pair moves as S/PDIF and switches back at start, so no
        // half-moved pair is ever checked as a running unit.
        if let Some(n) = self.cur.slot_types.as_ref().map(Vec::len) {
            for s in 0..n {
                if self.slot_in_use(s) && at(&self.cur.slot_types, s) == Some(OUTPUT_TYPE_PWM) && self.slot_pins_move(s) {
                    if self.send(PinIoOp::SlotType(s, OUTPUT_TYPE_SPDIF), true) {
                        self.parked.insert(s, OUTPUT_TYPE_PWM);
                    } else {
                        self.problems.push(format!("Output {} could not be switched to S/PDIF to move its PWM pins", s + 1));
                    }
                }
            }
        }
        // The pair the I2S outputs run on cannot move under them
        // (VC_ERR_STATE), so they are parked on S/PDIF until start.
        let pair = self.active_clock_pair();
        if self.any_i2s_slot() && element(&self.tgt.bck_pins, &self.cur.bck_pins, pair).is_some() {
            if let Some(types) = self.cur.slot_types.clone() {
                for s in 0..types.len() {
                    if self.slot_in_use(s) && types[s] == OUTPUT_TYPE_I2S {
                        if self.send(PinIoOp::SlotType(s, OUTPUT_TYPE_SPDIF), true) {
                            self.parked.insert(s, OUTPUT_TYPE_I2S);
                        } else {
                            self.problems.push(format!("Output {} type could not be switched to S/PDIF to move the clock pins", s + 1));
                        }
                    }
                }
            }
        }
        // Enables that end off. MCK also stops to move its pin; the others
        // move while running.
        if self.cur.mck_enabled == Some(true)
            && (self.tgt.mck_enabled == Some(false) || change(self.tgt.mck_pin, self.cur.mck_pin).is_some())
        {
            self.send(PinIoOp::MckEnable(false), false);
        }
        if self.cur.adat_enabled == Some(true) && self.tgt.adat_enabled == Some(false) {
            self.send(PinIoOp::AdatEnable(false), false);
        }
        if self.cur.adat_in_enabled == Some(true) && self.tgt.adat_in_enabled == Some(false) {
            self.send(PinIoOp::AdatInEnable(false), false);
        }
    }

    fn store(&mut self) {
        // The type first: a slot stored as PWM has its pin checked as a pair.
        for s in 0..self.cur.slot_types.as_ref().map_or(0, Vec::len) {
            if self.slot_in_use(s) {
                continue;
            }
            if let Some(t) = element(&self.tgt.slot_types, &self.cur.slot_types, s) {
                self.send(PinIoOp::SlotType(s, t), false);
            }
            if let Some(p) = element(&self.tgt.output_pins, &self.cur.output_pins, s) {
                self.send(PinIoOp::OutputPin(s, p), false);
            }
        }
        for role in 0..2 {
            if !self.bck_in_use(role) {
                if let Some(p) = element(&self.tgt.bck_pins, &self.cur.bck_pins, role) {
                    self.send(PinIoOp::BckPin(role, p), false);
                }
            }
        }
        if self.cur.mck_enabled != Some(true) {
            if let Some(p) = change(self.tgt.mck_pin, self.cur.mck_pin) {
                self.send(PinIoOp::MckPin(p), false);
            }
        }
        for i in 0..self.cur.spdif_pins.as_ref().map_or(0, Vec::len) {
            if !self.spdif_in_use(i) {
                if let Some(p) = element(&self.tgt.spdif_pins, &self.cur.spdif_pins, i) {
                    self.send(PinIoOp::SpdifPin(i, p), false);
                }
            }
        }
        for p in 0..self.cur.i2s_rx_pins.as_ref().map_or(0, Vec::len) {
            if !self.i2s_pair_in_use(p) {
                if let Some(g) = element(&self.tgt.i2s_rx_pins, &self.cur.i2s_rx_pins, p) {
                    self.send(PinIoOp::I2sRxPin(p, g), false);
                }
            }
        }
        if self.cur.adat_enabled != Some(true) {
            if let Some(p) = change(self.tgt.adat_pin, self.cur.adat_pin) {
                self.send(PinIoOp::AdatPin(p), false);
            }
        }
        if self.cur.adat_in_enabled != Some(true) {
            if let Some(p) = change(self.tgt.adat_in_pin, self.cur.adat_in_pin) {
                if p != ADAT_INPUT_PIN_UNSET {
                    self.send(PinIoOp::AdatInPin(p), false);
                }
            }
        }
    }

    fn pin_of(m: Mover, c: &PinIoConfig) -> Option<u8> {
        match m {
            Mover::Output(i) => at(&c.output_pins, i),
            Mover::Spdif(i) => at(&c.spdif_pins, i),
            Mover::I2sRx(p) => at(&c.i2s_rx_pins, p),
            Mover::Bck(r) => at(&c.bck_pins, r),
            Mover::AdatTx => c.adat_pin,
            Mover::AdatRx => c.adat_in_pin,
        }
    }

    fn op_of(m: Mover, p: u8) -> PinIoOp {
        match m {
            Mover::Output(i) => PinIoOp::OutputPin(i, p),
            Mover::Spdif(i) => PinIoOp::SpdifPin(i, p),
            Mover::I2sRx(pair) => PinIoOp::I2sRxPin(pair, p),
            Mover::Bck(r) => PinIoOp::BckPin(r, p),
            Mover::AdatTx => PinIoOp::AdatPin(p),
            Mover::AdatRx => PinIoOp::AdatInPin(p),
        }
    }

    fn pending_moves(&self) -> Vec<Mover> {
        let mut all: Vec<Mover> = (0..self.cur.output_pins.as_ref().map_or(0, Vec::len))
            .filter(|&s| self.slot_in_use(s)).map(Mover::Output).collect();
        all.extend((0..self.cur.spdif_pins.as_ref().map_or(0, Vec::len)).filter(|&i| self.spdif_in_use(i)).map(Mover::Spdif));
        all.extend((0..self.cur.i2s_rx_pins.as_ref().map_or(0, Vec::len)).filter(|&p| self.i2s_pair_in_use(p)).map(Mover::I2sRx));
        all.extend((0..2).filter(|&r| self.bck_in_use(r)).map(Mover::Bck));
        if self.cur.adat_enabled == Some(true) { all.push(Mover::AdatTx); }
        if self.cur.adat_in_enabled == Some(true) { all.push(Mover::AdatRx); }
        all.into_iter()
            .filter(|&m| match (Self::pin_of(m, &self.tgt), Self::pin_of(m, &self.cur)) {
                (Some(want), Some(have)) => want != have && !(m == Mover::AdatRx && want == ADAT_INPUT_PIN_UNSET),
                _ => false,
            })
            .collect()
    }

    /// Attempt every pending move, quietly, until a pass makes no progress.
    fn settle_moves(&mut self) -> Vec<Mover> {
        let mut pending = self.pending_moves();
        let mut progress = true;
        while progress && !pending.is_empty() && self.device.still_current() {
            progress = false;
            for m in pending {
                if let Some(want) = Self::pin_of(m, &self.tgt) {
                    if self.send(Self::op_of(m, want), true) {
                        progress = true;
                    }
                }
            }
            pending = self.pending_moves();
        }
        pending
    }

    fn do_move(&mut self) {
        let mut left = self.settle_moves();
        // What remains is either a swap (each wants a pin another holds) or a
        // real refusal. Break swaps through a temporary pin.
        let mut attempts = 0;
        while !left.is_empty() && attempts < left.len() && self.device.still_current() {
            attempts += 1;
            let Some((m, temp)) = self.swap_break(&left) else { break };
            let Some(original) = Self::pin_of(m, &self.cur) else { break };
            if !self.send(Self::op_of(m, temp), true) {
                break;
            }
            let before = left.len();
            left = self.settle_moves();
            if left.len() < before && !left.contains(&m) {
                self.notes.push(format!("{} was routed through GPIO {temp} briefly to swap pins", Self::mover_name(m)));
            } else if Self::pin_of(m, &self.cur) == Some(temp) {
                // Nothing moved into its old pin: put it back.
                if !self.send(Self::op_of(m, original), true) {
                    self.problems.push(format!("{} was left on GPIO {temp} after a failed swap; set it by hand", Self::mover_name(m)));
                }
                break;
            }
        }
        for m in self.pending_moves() {
            let Some(want) = Self::pin_of(m, &self.tgt) else { continue };
            let swap = self.blocking(m).is_some();
            // One last attempt, reported, so the message carries the reason.
            if !self.send(Self::op_of(m, want), false) && swap {
                self.notes.push(format!("{} could not swap pins automatically; move it by hand", Self::mover_name(m)));
            }
        }
    }

    fn mover_name(m: Mover) -> String {
        match m {
            Mover::Output(i) => format!("Output {}", i + 1),
            Mover::Spdif(i) => if i == 0 { "S/PDIF input".into() } else { format!("S/PDIF input {}", i + 1) },
            Mover::I2sRx(p) => format!("I2S serial data {}", p + 1),
            Mover::Bck(_) => "I2S clock pins".into(),
            Mover::AdatTx => "ADAT output".into(),
            Mover::AdatRx => "ADAT input".into(),
        }
    }

    /// Every pin a mover occupies: the clock pair is BCK and LRCLK (BCK + 1).
    fn held_pins(m: Mover, c: &PinIoConfig) -> Vec<u8> {
        match (Self::pin_of(m, c), m) {
            (None, _) => vec![],
            (Some(p), Mover::Bck(_)) => vec![p, p.wrapping_add(1)],
            (Some(p), _) => vec![p],
        }
    }

    /// The pending mover holding a pin `m` wants, if any.
    fn blocking(&self, m: Mover) -> Option<Mover> {
        let want = Self::held_pins(m, &self.tgt);
        if want.is_empty() {
            return None;
        }
        self.pending_moves()
            .into_iter()
            .find(|&o| o != m && Self::held_pins(o, &self.cur).iter().any(|p| want.contains(p)))
    }

    /// Choose who moves to a temporary pin, and which pin. An input in the
    /// swap goes first, since an input pin drives nothing. An output only
    /// takes a pin no function claims at all, active or stored, and that no
    /// target of this apply wants.
    fn swap_break(&mut self, left: &[Mover]) -> Option<(Mover, u8)> {
        let members: Vec<Mover> = left
            .iter()
            .copied()
            .filter(|&m| self.blocking(m).is_some() && m != Mover::Bck(0) && m != Mover::Bck(1))
            .collect();
        if members.is_empty() {
            return None;
        }
        let t = &self.tgt;
        let mut targets: HashSet<u8> = self.pending_moves().into_iter().filter_map(|m| Self::pin_of(m, t)).collect();
        targets.extend([t.mck_pin, t.adat_pin, t.adat_in_pin].into_iter().flatten());
        for v in [&t.output_pins, &t.output_pins_r, &t.spdif_pins, &t.i2s_rx_pins].into_iter().flatten() {
            targets.extend(v.iter().copied());
        }
        if let Some(b) = &t.bck_pins {
            targets.extend(b.iter().flat_map(|&p| [p, p.wrapping_add(1)]));
        }
        let ordered: Vec<Mover> =
            members.iter().copied().filter(|m| m.is_input()).chain(members.iter().copied().filter(|m| !m.is_input())).collect();
        let claimed = self.device.claimed_pins();
        for m in ordered {
            let mask = match m {
                Mover::Output(i) => self.device.free_mask_output(i),
                Mover::Spdif(i) => self.device.free_mask_spdif(i),
                Mover::I2sRx(p) => self.device.free_mask_i2s(p),
                _ => None,
            };
            let Some(mask) = mask else { continue };
            for p in pins_in(mask) {
                if targets.contains(&p) {
                    continue;
                }
                if !m.is_input() && !claimed.as_ref().is_some_and(|c| !c.contains(&p)) {
                    continue;
                }
                return Some((m, p));
            }
        }
        None
    }

    fn start(&mut self) {
        // Clocks: pin mode, then clock mode, then the slots and the input.
        if let Some(m) = change(self.tgt.clock_pin_mode, self.cur.clock_pin_mode) {
            self.send(PinIoOp::ClockPinMode(m), false);
        }
        if let Some(m) = change(self.tgt.clock_mode, self.cur.clock_mode) {
            self.send(PinIoOp::ClockMode(m), false);
        }
        // Clock pins of a pair that came out of use above, now that the mode settled.
        for role in 0..2 {
            if !self.bck_in_use(role) {
                if let Some(p) = element(&self.tgt.bck_pins, &self.cur.bck_pins, role) {
                    self.send(PinIoOp::BckPin(role, p), false);
                }
            }
        }
        // Right pins after the left pins settled (each must pair with its
        // left pin), then types: a PWM switch claims both pins as one unit.
        if let (Some(pins_r), Some(have_len)) = (self.tgt.output_pins_r.clone(), self.cur.output_pins_r.as_ref().map(Vec::len)) {
            for s in 0..pins_r.len().min(have_len) {
                // A moved left pin may have dragged the right one; resend
                // rather than trust the model. An unchanged right pin that no
                // longer pairs with the moved left pin is stale: the device's
                // dragged partner stands.
                let left_moved = element(&self.cur.output_pins, &self.orig.output_pins, s).is_some();
                let pairs = self.cur.output_pins.as_ref().map_or(true, |l| s < l.len() && pwm_pins_pair(l[s], pins_r[s]));
                let stale = !pairs && Some(pins_r[s]) == at(&self.orig.output_pins_r, s);
                if (Some(pins_r[s]) != at(&self.cur.output_pins_r, s) || left_moved) && !stale {
                    self.send(PinIoOp::OutputPinR(s, pins_r[s]), false);
                }
            }
        }
        if let Some(n) = self.cur.slot_types.as_ref().map(Vec::len) {
            for s in 0..n {
                let have = at(&self.cur.slot_types, s).unwrap_or(OUTPUT_TYPE_SPDIF);
                let want = at(&self.tgt.slot_types, s).or_else(|| self.parked.get(&s).copied()).unwrap_or(have);
                if want != OUTPUT_TYPE_SPDIF && have != want {
                    self.send(PinIoOp::SlotType(s, want), false);
                }
            }
        }
        if let (Some(levels), Some(have)) = (self.tgt.pwm_levels.clone(), self.cur.pwm_levels.clone()) {
            for s in 0..levels.len().min(have.len()) {
                if levels[s] != have[s] {
                    self.send(PinIoOp::PwmLevel(s, levels[s]), false);
                }
            }
        }
        // The slots that start do so as one unit, with their settings stored
        // above. While the switch is off the count is a plain store, so it goes first.
        if let Some(n) = change(self.tgt.output_count, self.cur.output_count) {
            self.send(PinIoOp::OutputCount(n), false);
        }
        if self.tgt.outputs_on == Some(true) && self.cur.outputs_on == Some(false) {
            self.send(PinIoOp::OutputsEnable(true), false);
        }
        if let Some(n) = change(self.tgt.i2s_channels, self.cur.i2s_channels) {
            if n > self.cur.i2s_channels.unwrap_or(0) { self.send(PinIoOp::I2sChannels(n), false); }
        }
        if let Some(r) = change(self.tgt.i2s_rate, self.cur.i2s_rate) {
            self.send(PinIoOp::I2sRate(r), false);
        }
        if let Some(m) = change(self.tgt.mck_multiplier, self.cur.mck_multiplier) {
            self.send(PinIoOp::MckMultiplier(m), false);
        }

        // Enables, back to the target or to how they were. Their pins were
        // stored above, so a refusal here means another function holds one.
        // A count raise goes before its block switch: while the block is off
        // it is a plain store, and the switch then claims every input as one unit.
        if self.tgt.mck_enabled.or(self.orig.mck_enabled) == Some(true) && self.cur.mck_enabled == Some(false) {
            self.send(PinIoOp::MckEnable(true), false);
        }
        if let Some(n) = change(self.tgt.spdif_count, self.cur.spdif_count) {
            if n > self.cur.spdif_count.unwrap_or(0) { self.send(PinIoOp::SpdifCount(n), false); }
        }
        if self.tgt.spdif_enabled.or(self.orig.spdif_enabled) == Some(true) && self.cur.spdif_enabled == Some(false) {
            self.send(PinIoOp::SpdifEnable(true), false);
        }
        if self.tgt.i2s_enabled.or(self.orig.i2s_enabled) == Some(true) && self.cur.i2s_enabled == Some(false) {
            self.send(PinIoOp::I2sEnable(true), false);
        }
        if let Some(m) = change(self.tgt.adat_in_clock_mode, self.cur.adat_in_clock_mode) {
            self.send(PinIoOp::AdatInClockMode(m), false);
        }
        if self.tgt.adat_enabled.or(self.orig.adat_enabled) == Some(true) && self.cur.adat_enabled == Some(false) {
            self.send(PinIoOp::AdatEnable(true), false);
        }
        if self.tgt.adat_in_enabled.or(self.orig.adat_in_enabled) == Some(true) && self.cur.adat_in_enabled == Some(false) {
            self.send(PinIoOp::AdatInEnable(true), false);
        }
        // The source last: its input is running again by now. A source whose
        // input the target leaves off cannot come back; say where it stayed.
        if let (Some(src), Some(now)) = (self.final_source(), self.cur.input_source) {
            if now != src {
                if Self::source_usable(src, &self.cur) {
                    self.send(PinIoOp::InputSource(src), false);
                } else {
                    let at = if now == INPUT_SOURCE_USB { "USB".to_string() } else { format!("source {now}") };
                    self.notes.push(format!("The input source stayed on {at} because its input is now switched off"));
                }
            }
        }
    }
}

/// An input source's name for report lines (macOS `builtInInputSourceTitle`).
pub fn input_source_title(s: u8, multi_spdif: bool) -> String {
    match s {
        INPUT_SOURCE_USB => "USB".into(),
        INPUT_SOURCE_SPDIF => if multi_spdif { "S/PDIF 1".into() } else { "S/PDIF".into() },
        4..=6 => format!("S/PDIF {}", s - 2),
        INPUT_SOURCE_I2S => "I2S".into(),
        INPUT_SOURCE_ADAT => "ADAT".into(),
        INPUT_SOURCE_BLUETOOTH => "Bluetooth".into(),
        INPUT_SOURCE_AIRPLAY => "AirPlay".into(),
        INPUT_SOURCE_VBAN => "VBAN".into(),
        _ => format!("Source {s}"),
    }
}

// ═══════════════════════════════════════════════════════════════════
// The core as a PinIoDevice
// ═══════════════════════════════════════════════════════════════════

/// Every op goes through the core's own setter, so the state follows each
/// accepted SET exactly as it does for a single edit.
pub struct CorePinIoDevice<'a> {
    pub core: &'a mut DspiCore,
    generation: Option<u64>,
}

impl<'a> CorePinIoDevice<'a> {
    pub fn new(core: &'a mut DspiCore) -> Self {
        let generation = core.device_manager.transport().map(|t| t.generation());
        Self { core, generation }
    }

    fn free(&mut self, cmd: &VendorCommand, value: usize) -> Option<u64> {
        let d = self.core.dev().ok()?.get_len(cmd, value as u16, 24).ok()?;
        crate::pinmap::PinAvailability::decode(&d).map(|a| a.masks[0][0].free)
    }

    fn claims(&mut self) -> Option<Vec<crate::pinmap::PinClaim>> {
        let d = self.core.dev().ok()?.get_len(&vc::SYS::PIN_CLAIMS, 0, 256).ok()?;
        crate::pinmap::decode_claims(&d).map(|(_, c)| c)
    }

    fn wait_read(&mut self, cmd: &VendorCommand, value: u16, want: u8) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if self.core.dev().ok().and_then(|d| d.get_u8(cmd, value).ok()) == Some(want) {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

impl PinIoDevice for CorePinIoDevice<'_> {
    fn perform(&mut self, op: PinIoOp) -> u8 {
        use PinIoOp::*;
        let c = &mut *self.core;
        let r = match op {
            SlotType(s, t) => c.set_output_type(s as u8, t),
            OutputPin(i, p) => c.set_output_pin(i as u8, p),
            OutputPinR(i, p) => c.set_output_pin_r(i as u8, p),
            PwmLevel(i, l) => c.set_pwm_level(i as u8, l).map(|_| PIN_CONFIG_SUCCESS),
            OutputsEnable(on) => c.set_outputs_enabled(on),
            OutputCount(n) => c.set_output_slot_count(n),
            BckPin(r, p) => c.set_i2s_bck_pin(r as u8, p),
            ClockPinMode(m) => c.set_i2s_clock_pin_mode(m),
            ClockMode(m) => c.set_i2s_clock_mode_and_wait(m),
            MckEnable(on) => c.set_mck_enabled(on),
            MckPin(p) => c.set_mck_pin(p),
            MckMultiplier(m) => c.set_mck_multiplier(m),
            SpdifPin(i, p) => c.set_spdif_rx_pin(i as u8, p),
            SpdifEnable(on) => c.set_spdif_rx_enable(on),
            SpdifCount(n) => c.set_spdif_rx_count(n),
            I2sEnable(on) => c.set_i2s_input_enable(on),
            I2sChannels(n) => c.set_i2s_input_channels(n),
            I2sRxPin(p, g) => c.set_i2s_rx_pin(p as u8, g),
            I2sRate(r) => c.set_input_rate_and_wait(r),
            InputSource(s) => c.set_input_source_and_wait(s),
            AdatPin(p) => c.set_adat_out_pin(p),
            AdatEnable(on) => c.set_adat_out_enabled(on),
            AdatInPin(p) => c.set_adat_input_pin(p),
            AdatInClockMode(m) => c.set_adat_input_clock_mode(m),
            AdatInEnable(on) => c.set_adat_input_enabled(on),
        };
        r.unwrap_or(0xFF)
    }

    fn wait_for_apply(&mut self, op: PinIoOp) -> bool {
        // The switch waits for a fade to silence and the DAC mute hold.
        let ok = match op {
            // The pins of a stopped slot are free only once it has stopped
            PinIoOp::OutputsEnable(_) | PinIoOp::OutputCount(_) => return self.core.await_output_block(),
            PinIoOp::SlotType(slot, t) => self.wait_read(&vc::OUTPUT::TYPE, slot as u16, t),
            PinIoOp::InputSource(s) => self.wait_read(&vc::INPUT::SOURCE, 0, s),
            PinIoOp::ClockMode(m) => self.wait_read(&vc::CLOCK::I2S_CLOCK_MODE, 0, (m == I2S_CLOCK_MODE_SLAVE) as u8),
            _ => return true,
        };
        if !ok {
            // The setter already stored the new value; keep what the device holds.
            let c = &mut *self.core;
            match op {
                PinIoOp::SlotType(slot, _) => {
                    if let Ok(t) = c.dev().and_then(|d| d.get_u8(&vc::OUTPUT::TYPE, slot as u16)) {
                        if let Some(x) = c.state.output_types.get_mut(slot) { *x = t; }
                    }
                }
                PinIoOp::InputSource(_) => {
                    if let Ok(s) = c.dev().and_then(|d| d.get_u8(&vc::INPUT::SOURCE, 0)) { c.state.input_source = s; }
                }
                PinIoOp::ClockMode(_) => {
                    if let Ok(m) = c.dev().and_then(|d| d.get_u8(&vc::CLOCK::I2S_CLOCK_MODE, 0)) { c.state.i2s_clock_mode = m; }
                }
                _ => {}
            }
        }
        ok
    }

    fn free_mask_output(&mut self, index: usize) -> Option<u64> {
        self.free(&vc::OUTPUT::PIN_AVAIL, index)
    }
    fn free_mask_spdif(&mut self, input: usize) -> Option<u64> {
        self.free(&vc::INPUT::SPDIF_RX_PIN_AVAIL, input)
    }
    fn free_mask_i2s(&mut self, pair: usize) -> Option<u64> {
        self.free(&vc::INPUT::I2S_RX_PIN_AVAIL, pair)
    }

    fn claimed_pins(&mut self) -> Option<HashSet<u8>> {
        Some(self.claims()?.into_iter().map(|c| c.gpio).collect())
    }

    fn conflict_text(&mut self, op: PinIoOp, pins: &[u8]) -> Option<String> {
        self.core.describe_pin_conflict(op.pin_owner(), pins)
    }

    fn still_current(&mut self) -> bool {
        self.core.device_manager.transport().map(|t| t.generation()) == self.generation
    }

    /// The pins are the middle of an import, the only run that shows it.
    fn progress(&mut self, done: f32) {
        self.core.report_progress(0.4 + 0.5 * done);
    }
}

impl DspiCore {
    /// The hardware IO configuration as the core holds it (macOS
    /// `currentPinIOConfig`).
    pub fn current_pin_io_config(&self, spdif_limit: usize) -> PinIoConfig {
        let s = &self.state;
        let slots = (s.num_pin_outputs as usize).clamp(1, MAX_PHYSICAL_OUTPUTS);
        let rp2350 = s.platform_id == 1;
        let pairs = if rp2350 { 4 } else { 1 };
        PinIoConfig {
            slot_types: Some(s.output_types[..slots].to_vec()),
            output_pins: Some(s.output_pins[..slots].to_vec()),
            output_pins_r: Some(s.output_pins_r[..slots].to_vec()),
            pwm_levels: Some(s.pwm_levels[..slots].to_vec()),
            outputs_on: self.has_output_switch().then_some(s.outputs_on),
            output_count: Some(s.output_slot_count),
            bck_pins: Some(vec![s.i2s_bck_pin, s.i2s_bck_pin_slave]),
            clock_pin_mode: Some(s.i2s_clock_pin_mode),
            clock_mode: Some(s.i2s_clock_mode),
            mck_enabled: Some(s.mck_enabled),
            mck_pin: Some(s.mck_pin),
            mck_multiplier: Some(s.mck_multiplier),
            spdif_pins: Some(s.spdif_rx_pins[..spdif_limit.clamp(1, 4)].to_vec()),
            spdif_enabled: Some(s.input_enable_mask & INPUT_ENABLE_SPDIF != 0),
            spdif_count: Some(s.spdif_rx_count.clamp(1, spdif_limit.clamp(1, 4) as u8)),
            i2s_enabled: Some(s.input_enable_mask & INPUT_ENABLE_I2S != 0),
            i2s_channels: Some(s.i2s_input_channels),
            i2s_rx_pins: Some(s.i2s_rx_pins[..pairs].to_vec()),
            i2s_rate: Some(s.i2s_input_rate),
            input_source: Some(s.input_source),
            adat_pin: rp2350.then_some(s.adat_out_pin),
            adat_enabled: rp2350.then_some(s.adat_out_enabled),
            adat_in_pin: rp2350.then_some(s.adat_input_pin),
            adat_in_clock_mode: rp2350.then_some(s.adat_input_clock_mode),
            adat_in_enabled: rp2350.then_some(s.input_enable_mask & INPUT_ENABLE_ADAT != 0),
        }
    }

    /// Reach `target` from the current configuration. Returns (problems, notes).
    pub fn apply_pin_io(&mut self, target: PinIoConfig) -> (Vec<String>, Vec<String>) {
        let current = self.current_pin_io_config(self.spdif_input_limit());
        let mut dev = CorePinIoDevice::new(self);
        let mut routine = PinIoApply::new(&mut dev, current, target);
        routine.run();
        (std::mem::take(&mut routine.problems), std::mem::take(&mut routine.notes))
    }

    /// Move output data pins (slot, pin) through the shared routine, which
    /// swaps pins through a free one and parks a PWM slot on S/PDIF while its
    /// pair moves (macOS `movePins`). `reset_right` also puts every right pin
    /// back to its default (Reset Pins). The moved slots' pins and types are
    /// re-read afterwards. Returns (problems, notes).
    pub fn move_output_pins(&mut self, pins: &[(usize, u8)], reset_right: bool) -> (Vec<String>, Vec<String>) {
        let current = self.current_pin_io_config(self.spdif_input_limit());
        let Some(mut output_pins) = current.output_pins.clone() else { return (vec![], vec![]) };
        for &(i, p) in pins {
            if i < output_pins.len() {
                output_pins[i] = p;
            }
        }
        let mut target = PinIoConfig { output_pins: Some(output_pins), ..Default::default() };
        if reset_right {
            if let Some(r) = &current.output_pins_r {
                target.output_pins_r = Some(r.iter().enumerate()
                    .map(|(i, &p)| OUTPUT_PIN_R_DEFAULTS.get(i).copied().unwrap_or(p)).collect());
            }
        }
        let result = self.apply_pin_io(target);
        for &(i, _) in pins {
            let _ = self.fetch_output_pin(i as u8);
            let _ = self.fetch_output_pin_r(i as u8);
            if let Ok(t) = self.dev().and_then(|d| d.get_u8(&vc::OUTPUT::TYPE, i as u16)) {
                if let Some(x) = self.state.output_types.get_mut(i) {
                    *x = t;
                }
            }
        }
        result
    }

    /// How many S/PDIF inputs this build has (INPUT.SPDIF_RX_CONFIG byte 0,
    /// macOS `spdifInputCount`); 4 when the device does not say.
    pub fn spdif_input_limit(&self) -> usize {
        self.dev().map_or(4, |d| spdif_input_limit(&d))
    }

    /// CLOCK.I2S_CLOCK_MODE, waiting for the verdict (moving running clocks
    /// to the other pair is pin-checked). A PIN_CONFIG_* status.
    pub fn set_i2s_clock_mode_and_wait(&mut self, mode: u8) -> crate::transport::Result<u8> {
        let mode = mode.min(1);
        let status = self.dev()?.set(&vc::CLOCK::I2S_CLOCK_MODE, 0, &[mode], true);
        if status == VcStatus::Ok {
            self.state.i2s_clock_mode = mode;
        }
        Ok(LegacyStatusFamily::Pin.byte(status, &[]).unwrap_or(0xFF))
    }

    /// INPUT.I2S_RX_RATE (index 0 = 44.1k, 1 = 48k, 2 = 96k), waiting for the
    /// verdict. A PIN_CONFIG_* status.
    pub fn set_input_rate_and_wait(&mut self, index: u8) -> crate::transport::Result<u8> {
        let index = if index > 2 { 1 } else { index };
        let hz: u32 = match index { 0 => 44_100, 2 => 96_000, _ => 48_000 };
        let status = self.dev()?.set(&vc::INPUT::I2S_RX_RATE, 0, &hz.to_le_bytes(), true);
        if status == VcStatus::Ok {
            self.state.i2s_input_rate = index;
        }
        Ok(LegacyStatusFamily::Pin.byte(status, &[]).unwrap_or(0xFF))
    }
}

pub(crate) fn spdif_input_limit(dev: &crate::transport::Device) -> usize {
    match dev.get_len(&vc::INPUT::SPDIF_RX_CONFIG, 0, 7) {
        Ok(d) if d.len() >= 4 => (d[0] as usize).min(d.len() - 3).clamp(1, 4),
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device that accepts everything except what `refuse` says, and logs ops.
    struct Fake {
        log: Vec<PinIoOp>,
        refuse: Box<dyn FnMut(&PinIoOp, &[PinIoOp]) -> u8>,
        free: u64,
    }

    impl PinIoDevice for Fake {
        fn perform(&mut self, op: PinIoOp) -> u8 {
            let st = (self.refuse)(&op, &self.log);
            if st == PIN_CONFIG_SUCCESS {
                self.log.push(op);
            }
            st
        }
        fn wait_for_apply(&mut self, _op: PinIoOp) -> bool {
            true
        }
        fn free_mask_output(&mut self, _: usize) -> Option<u64> {
            Some(self.free)
        }
        fn free_mask_spdif(&mut self, _: usize) -> Option<u64> {
            Some(self.free)
        }
        fn free_mask_i2s(&mut self, _: usize) -> Option<u64> {
            Some(self.free)
        }
        fn claimed_pins(&mut self) -> Option<HashSet<u8>> {
            Some(HashSet::new())
        }
        fn conflict_text(&mut self, _: PinIoOp, pins: &[u8]) -> Option<String> {
            Some(format!("GPIO {} is held by Output 2", pins[0]))
        }
    }

    fn board() -> PinIoConfig {
        PinIoConfig {
            slot_types: Some(vec![0, 0, 0, 0]),
            output_pins: Some(vec![6, 7, 8, 9]),
            output_pins_r: Some(vec![7, 6, 9, 8]),
            pwm_levels: Some(vec![2, 2, 2, 2]),
            outputs_on: Some(true),
            output_count: Some(4),
            bck_pins: Some(vec![14, 16]),
            clock_pin_mode: Some(0),
            clock_mode: Some(0),
            mck_enabled: Some(false),
            mck_pin: Some(13),
            mck_multiplier: Some(0),
            spdif_pins: Some(vec![11, 12, 20, 21]),
            spdif_enabled: Some(true),
            spdif_count: Some(1),
            i2s_enabled: Some(false),
            i2s_channels: Some(2),
            i2s_rx_pins: Some(vec![22, 23, 24, 25]),
            i2s_rate: Some(1),
            input_source: Some(INPUT_SOURCE_USB),
            adat_pin: Some(10),
            adat_enabled: Some(false),
            adat_in_pin: Some(0xFF),
            adat_in_clock_mode: Some(0),
            adat_in_enabled: Some(false),
        }
    }

    fn run(cur: PinIoConfig, tgt: PinIoConfig, dev: &mut Fake) -> (Vec<String>, Vec<String>) {
        let mut r = PinIoApply::new(dev, cur, tgt);
        r.run();
        (r.problems, r.notes)
    }

    #[test]
    fn pwm_pairs_follow_the_slices() {
        assert!(pwm_pins_pair(6, 7) && pwm_pins_pair(7, 6));
        assert!(!pwm_pins_pair(6, 8) && !pwm_pins_pair(6, 6) && !pwm_pins_pair(7, 8));
    }

    #[test]
    fn a_swap_of_output_pins_goes_through_a_free_pin() {
        // Outputs 1 and 2 swap GPIOs 6 and 7: each refused while the other holds it
        let mut dev = Fake {
            log: vec![],
            free: 1 << 3,
            refuse: Box::new(|op, log| {
                let mut pins = [6u8, 7];
                for o in log {
                    if let PinIoOp::OutputPin(i, p) = o { if *i < 2 { pins[*i] = *p; } }
                }
                match op {
                    PinIoOp::OutputPin(i, p) if *i < 2 && pins[1 - i] == *p => PIN_CONFIG_PIN_IN_USE,
                    _ => PIN_CONFIG_SUCCESS,
                }
            }),
        };
        let mut tgt = PinIoConfig::default();
        tgt.output_pins = Some(vec![7, 6, 8, 9]);
        let (problems, notes) = run(board(), tgt, &mut dev);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(notes.iter().any(|n| n.contains("routed through GPIO 3")), "{notes:?}");
        let last: Vec<_> = dev.log.iter().filter(|o| matches!(o, PinIoOp::OutputPin(..))).collect();
        assert_eq!(last.len(), 3);
    }

    #[test]
    fn the_source_steps_aside_when_its_block_goes_off_and_comes_back_last() {
        let mut cur = board();
        cur.input_source = Some(INPUT_SOURCE_I2S);
        cur.i2s_enabled = Some(true);
        let mut tgt = PinIoConfig::default();
        tgt.i2s_enabled = Some(false);
        tgt.input_source = Some(INPUT_SOURCE_SPDIF);
        let mut dev = Fake { log: vec![], free: 0, refuse: Box::new(|_, _| PIN_CONFIG_SUCCESS) };
        let (problems, _) = run(cur, tgt, &mut dev);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(dev.log[0], PinIoOp::InputSource(INPUT_SOURCE_SPDIF));
        assert_eq!(dev.log[1], PinIoOp::I2sEnable(false));
    }

    #[test]
    fn a_target_leaving_the_source_keeps_its_block_on() {
        let mut cur = board();
        cur.input_source = Some(INPUT_SOURCE_I2S);
        cur.i2s_enabled = Some(true);
        let mut tgt = PinIoConfig::default();
        tgt.i2s_enabled = Some(false);
        let mut dev = Fake { log: vec![], free: 0, refuse: Box::new(|_, _| PIN_CONFIG_SUCCESS) };
        let (_, notes) = run(cur, tgt, &mut dev);
        assert_eq!(notes, vec!["The I2S input stayed on because it is the input source".to_string()]);
        assert!(dev.log.is_empty());
    }

    #[test]
    fn blocks_raise_count_before_the_switch_and_report_refusals() {
        let mut cur = board();
        cur.spdif_enabled = Some(false);
        let mut tgt = PinIoConfig::default();
        tgt.spdif_enabled = Some(true);
        tgt.spdif_count = Some(3);
        tgt.i2s_enabled = Some(true);
        let mut dev = Fake {
            log: vec![],
            free: 0,
            refuse: Box::new(|op, _| if matches!(op, PinIoOp::I2sEnable(true)) { PIN_CONFIG_PIN_IN_USE } else { PIN_CONFIG_SUCCESS }),
        };
        let (problems, _) = run(cur, tgt, &mut dev);
        assert_eq!(dev.log, vec![PinIoOp::SpdifCount(3), PinIoOp::SpdifEnable(true)]);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("I2S input rejected by the device (pin already in use): GPIO 14 is held by"), "{problems:?}");
    }

    #[test]
    fn a_pwm_slot_moves_parked_on_spdif() {
        let mut cur = board();
        cur.slot_types = Some(vec![2, 0, 0, 0]);
        let mut tgt = PinIoConfig::default();
        tgt.output_pins = Some(vec![2, 7, 8, 9]);
        tgt.output_pins_r = Some(vec![3, 6, 9, 8]);
        let mut dev = Fake { log: vec![], free: 0, refuse: Box::new(|_, _| PIN_CONFIG_SUCCESS) };
        let (problems, _) = run(cur, tgt, &mut dev);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(dev.log, vec![
            PinIoOp::SlotType(0, OUTPUT_TYPE_SPDIF),
            PinIoOp::OutputPin(0, 2),
            PinIoOp::OutputPinR(0, 3),
            PinIoOp::SlotType(0, OUTPUT_TYPE_PWM),
        ]);
    }

    /// macOS OutputBlockTests: outputs that stop release their pins before
    /// anything else takes them, a stopped slot's changes are stores, and
    /// slots start last, as one unit.
    #[test]
    fn outputs_stop_first_and_start_last() {
        let mut cur = board();
        cur.slot_types = Some(vec![0, 0, 0, 1]);
        let tgt = PinIoConfig {
            output_count: Some(2),
            slot_types: Some(vec![0, 0, 0, 0]),
            output_pins: Some(vec![6, 8, 3, 9]),
            ..Default::default()
        };
        let mut dev = Fake { log: vec![], free: 0, refuse: Box::new(|_, _| PIN_CONFIG_SUCCESS) };
        let (problems, _) = run(cur, tgt, &mut dev);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(dev.log, vec![
            PinIoOp::OutputCount(2),
            PinIoOp::OutputPin(2, 3),
            PinIoOp::SlotType(3, OUTPUT_TYPE_SPDIF),
            PinIoOp::OutputPin(1, 8),
        ]);

        let mut cur = board();
        cur.outputs_on = Some(false);
        cur.output_count = Some(1);
        let tgt = PinIoConfig {
            outputs_on: Some(true),
            output_count: Some(3),
            slot_types: Some(vec![1, 0, 2, 0]),
            ..Default::default()
        };
        let mut dev = Fake {
            log: vec![],
            free: 0,
            refuse: Box::new(|op, _| if matches!(op, PinIoOp::OutputsEnable(true)) { PIN_CONFIG_PIN_IN_USE } else { PIN_CONFIG_SUCCESS }),
        };
        let (problems, _) = run(cur, tgt, &mut dev);
        assert_eq!(dev.log, vec![
            PinIoOp::SlotType(0, OUTPUT_TYPE_I2S),
            PinIoOp::SlotType(2, OUTPUT_TYPE_PWM),
            PinIoOp::OutputCount(3),
        ]);
        assert!(problems.len() == 1 && problems[0].starts_with("Main outputs rejected by the device (pin already in use): GPIO 6"), "{problems:?}");
    }
}

#[cfg(test)]
mod model_tests;
