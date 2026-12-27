//! The routine against a model of the 1.1.7 pin rules (macOS PinIOApplyTests).

use super::*;
use PinIoOp::*;

/// A device that follows the pin rules closely enough to show order bugs: a
/// function holds its pins only while in use, a store never conflicts, a start
/// or a move of a running function does. Input blocks hold their pins while
/// on, selected or not, and the source switch needs no pin. RP2350 shape: four
/// slots, each with a stored right pin that a PWM slot claims along with its
/// data pin. Slots past the output count, or all of them while the switch is
/// off, hold nothing and store any valid pin.
struct Board {
    c: PinIoConfig,
    /// A switch to PWM is refused with VC_ERR_STATE (a latency below 3 ms).
    pwm_barred: bool,
    /// Ops answered INVALID_PIN whatever the state.
    refuse: Vec<PinIoOp>,
    /// Pins claimed by something outside this model.
    foreign: HashSet<u8>,
    log: Vec<PinIoOp>,
    /// Output type, input source and clock mode switches are only queued, as
    /// on the device: they land when the caller waits for them.
    pending: Vec<PinIoOp>,
    /// False: a queued switch never lands (a wedged main loop).
    applies_queued: bool,
    /// The pins of the last refused op, as asked about.
    conflict_pins: Vec<u8>,
}

fn valid(p: u8) -> bool {
    p <= 22 || (26..=29).contains(&p)
}

fn store(pins: &[u8]) -> u8 {
    if pins.iter().all(|&p| valid(p)) { PIN_CONFIG_SUCCESS } else { PIN_CONFIG_INVALID_PIN }
}

/// Firmware `pin_pwm_partner`: keep a right pin that still pairs, else the other channel.
fn partner(l: u8, r: u8) -> u8 {
    if pwm_pins_pair(l, r) { r } else { l ^ 1 }
}

impl Board {
    fn new(c: PinIoConfig) -> Self {
        Self { c, pwm_barred: false, refuse: vec![], foreign: HashSet::new(), log: vec![], pending: vec![], applies_queued: true, conflict_pins: vec![] }
    }

    fn ty(&self, s: usize) -> u8 { self.c.slot_types.as_ref().unwrap()[s] }
    fn left(&self, s: usize) -> u8 { self.c.output_pins.as_ref().unwrap()[s] }
    fn right(&self, s: usize) -> u8 { self.c.output_pins_r.as_ref().unwrap()[s] }
    fn bck(&self) -> u8 { self.c.bck_pins.as_ref().unwrap()[self.pair()] }
    fn rx(&self, p: usize) -> u8 { self.c.i2s_rx_pins.as_ref().unwrap()[p] }
    fn spdif(&self, i: usize) -> u8 { self.c.spdif_pins.as_ref().unwrap()[i] }
    fn count(&self) -> usize { self.c.output_count.unwrap() as usize }

    fn used(&self, s: usize) -> bool { self.c.outputs_on.unwrap() && s < self.count() }
    fn any_i2s(&self) -> bool { (0..4).any(|s| self.used(s) && self.ty(s) == OUTPUT_TYPE_I2S) }
    fn pair(&self) -> usize {
        (self.c.clock_pin_mode == Some(I2S_CLOCK_PIN_MODE_SPLIT) && self.c.clock_mode == Some(I2S_CLOCK_MODE_SLAVE)) as usize
    }
    fn clocks_run(&self) -> bool { self.any_i2s() || self.c.i2s_enabled == Some(true) }
    fn spdif_held(&self, i: usize) -> bool { self.c.spdif_enabled == Some(true) && i < self.c.spdif_count.unwrap() as usize }
    fn pairs(&self) -> usize { (self.c.i2s_channels.unwrap() / 2) as usize }

    /// Active claims as (owner, pin).
    fn active(&self) -> Vec<(String, u8)> {
        let mut out = vec![];
        for i in (0..4).filter(|&i| self.used(i)) {
            out.push((format!("out{i}"), self.left(i)));
            if self.ty(i) == OUTPUT_TYPE_PWM {
                out.push((format!("out{i}"), self.right(i)));
            }
        }
        if self.clocks_run() {
            out.push((format!("bck{}", self.pair()), self.bck()));
            out.push((format!("bck{}", self.pair()), self.bck() + 1));
        }
        if self.c.mck_enabled == Some(true) { out.push(("mck".into(), self.c.mck_pin.unwrap())); }
        for i in (0..4).filter(|&i| self.spdif_held(i)) { out.push((format!("spdif{i}"), self.spdif(i))); }
        if self.c.i2s_enabled == Some(true) {
            for p in 0..self.pairs() { out.push((format!("i2s{p}"), self.rx(p))); }
        }
        if self.c.adat_enabled == Some(true) { out.push(("adat".into(), self.c.adat_pin.unwrap())); }
        if self.c.adat_in_enabled == Some(true) { out.push(("adatIn".into(), self.c.adat_in_pin.unwrap())); }
        out
    }

    fn held(&self, pin: u8, me: &str) -> bool {
        self.foreign.contains(&pin) || self.active().iter().any(|(o, p)| *p == pin && o != me)
    }

    /// A claim-mode check of `pins` for `me`.
    fn claim(&self, pins: &[u8], me: &str) -> u8 {
        if store(pins) != PIN_CONFIG_SUCCESS {
            return PIN_CONFIG_INVALID_PIN;
        }
        if pins.iter().any(|&p| self.held(p, me)) { PIN_CONFIG_PIN_IN_USE } else { PIN_CONFIG_SUCCESS }
    }

    /// S/PDIF inputs claimed as one unit: all or nothing.
    fn claim_spdif(&self, from: usize, to: usize) -> u8 {
        (from..to).map(|i| self.claim(&[self.spdif(i)], &format!("spdif{i}"))).find(|&s| s != 0).unwrap_or(0)
    }

    /// Every slot that would start, claimed as one unit with the clock pair it brings up.
    fn start_slots(&self, on: bool, count: usize) -> u8 {
        let starting: Vec<usize> = (0..4).filter(|&s| on && s < count && !self.used(s)).collect();
        let mut pins = vec![];
        for &s in &starting {
            pins.push(self.left(s));
            if self.ty(s) != OUTPUT_TYPE_PWM {
                continue;
            }
            if self.pwm_barred { return PIN_CONFIG_OUTPUT_ACTIVE; }
            if !pwm_pins_pair(self.left(s), self.right(s)) { return PIN_CONFIG_INVALID_PIN; }
            pins.push(self.right(s));
        }
        if !self.clocks_run() && starting.iter().any(|&s| self.ty(s) == OUTPUT_TYPE_I2S) {
            pins.extend([self.bck(), self.bck() + 1]);
        }
        if pins.iter().collect::<HashSet<_>>().len() == pins.len() { self.claim(&pins, "starting") } else { PIN_CONFIG_PIN_IN_USE }
    }

    fn verdict(&self, op: PinIoOp) -> u8 {
        let on_or = |on: Option<bool>, pins: &[u8], me: &str| if on == Some(true) { self.claim(pins, me) } else { store(pins) };
        match op {
            OutputPin(i, p) if !self.used(i) => store(&[p]),
            OutputPin(i, p) if self.ty(i) == OUTPUT_TYPE_PWM => self.claim(&[p, partner(p, self.right(i))], &format!("out{i}")),
            OutputPin(i, p) => self.claim(&[p], &format!("out{i}")),
            OutputPinR(i, p) if p == self.right(i) => 0,
            OutputPinR(i, p) if !pwm_pins_pair(self.left(i), p) => PIN_CONFIG_INVALID_PIN,
            OutputPinR(i, p) if self.used(i) && self.ty(i) == OUTPUT_TYPE_PWM => self.claim(&[p], &format!("out{i}")),
            OutputPinR(_, p) => store(&[p]),
            OutputsEnable(on) => if on { self.start_slots(true, self.count()) } else { 0 },
            OutputCount(n) if !(1..=4).contains(&n) => PIN_CONFIG_INVALID_PARAM,
            OutputCount(n) => self.start_slots(self.c.outputs_on.unwrap(), n as usize),
            SlotType(s, _) if !self.used(s) => 0,
            PwmLevel(_, l) => if l <= 2 { 0 } else { PIN_CONFIG_INVALID_PARAM },
            SlotType(s, OUTPUT_TYPE_PWM) => {
                if self.pwm_barred { return PIN_CONFIG_OUTPUT_ACTIVE; }
                let (l, r) = (self.left(s), self.right(s));
                if !pwm_pins_pair(l, r) { return PIN_CONFIG_INVALID_PIN; }
                self.claim(&[l, r], &format!("out{s}"))
            }
            SlotType(_, t) => {
                if t != OUTPUT_TYPE_I2S || self.clocks_run() { return 0; }
                self.claim(&[self.bck(), self.bck() + 1], &format!("bck{}", self.pair()))
            }
            BckPin(r, _) if self.any_i2s() && r == self.pair() => PIN_CONFIG_OUTPUT_ACTIVE,
            BckPin(r, p) => on_or(Some(self.clocks_run() && r == self.pair()), &[p, p + 1], &format!("bck{r}")),
            // No pin check; a source whose block is off is VC_ERR_STATE.
            InputSource(s) => {
                let on = match s {
                    INPUT_SOURCE_I2S => self.c.i2s_enabled == Some(true),
                    INPUT_SOURCE_ADAT => self.c.adat_in_enabled == Some(true),
                    s => spdif_index(s).map_or(true, |i| self.spdif_held(i as usize)),
                };
                if on { 0 } else { PIN_CONFIG_OUTPUT_ACTIVE }
            }
            MckEnable(on) => if on { self.claim(&[self.c.mck_pin.unwrap()], "mck") } else { 0 },
            MckPin(p) => if self.c.mck_enabled == Some(true) { PIN_CONFIG_OUTPUT_ACTIVE } else { store(&[p]) },
            SpdifPin(i, p) => on_or(Some(self.spdif_held(i)), &[p], &format!("spdif{i}")),
            SpdifEnable(true) => self.claim_spdif(0, self.c.spdif_count.unwrap() as usize),
            SpdifEnable(false) => if spdif_index(self.c.input_source.unwrap()).is_some() { PIN_CONFIG_OUTPUT_ACTIVE } else { 0 },
            SpdifCount(n) if !(1..=4).contains(&n) => PIN_CONFIG_INVALID_PARAM,
            SpdifCount(n) if spdif_index(self.c.input_source.unwrap()).is_some_and(|i| i >= n) => PIN_CONFIG_OUTPUT_ACTIVE,
            SpdifCount(n) => {
                let have = self.c.spdif_count.unwrap();
                if self.c.spdif_enabled == Some(true) && n > have { self.claim_spdif(have as usize, n as usize) } else { 0 }
            }
            I2sEnable(false) => if self.c.input_source == Some(INPUT_SOURCE_I2S) { PIN_CONFIG_OUTPUT_ACTIVE } else { 0 },
            I2sEnable(true) => {
                if (0..self.pairs()).any(|p| self.claim(&[self.rx(p)], &format!("i2s{p}")) != 0) { return PIN_CONFIG_PIN_IN_USE; }
                if self.clocks_run() { 0 } else { self.claim(&[self.bck(), self.bck() + 1], &format!("bck{}", self.pair())) }
            }
            I2sRxPin(p, g) => on_or(Some(self.c.i2s_enabled == Some(true) && p < self.pairs()), &[g], &format!("i2s{p}")),
            I2sChannels(n) => {
                if self.c.i2s_enabled != Some(true) { return 0; }
                let held = (self.pairs()..(n / 2) as usize).any(|p| self.claim(&[self.rx(p)], &format!("i2s{p}")) != 0);
                if held { PIN_CONFIG_PIN_IN_USE } else { 0 }
            }
            AdatPin(p) => on_or(self.c.adat_enabled, &[p], "adat"),
            AdatEnable(on) => if on { self.claim(&[self.c.adat_pin.unwrap()], "adat") } else { 0 },
            AdatInPin(p) => on_or(self.c.adat_in_enabled, &[p], "adatIn"),
            AdatInEnable(true) => self.claim(&[self.c.adat_in_pin.unwrap()], "adatIn"),
            AdatInEnable(false) => if self.c.input_source == Some(INPUT_SOURCE_ADAT) { PIN_CONFIG_OUTPUT_ACTIVE } else { 0 },
            ClockPinMode(_) | ClockMode(_) | MckMultiplier(_) | I2sRate(_) | AdatInClockMode(_) => 0,
        }
    }

    fn commit(&mut self, op: PinIoOp) {
        fn put<T>(v: &mut Option<Vec<T>>, i: usize, x: T) { v.as_mut().unwrap()[i] = x }
        let c = &mut self.c;
        match op {
            SlotType(s, t) => put(&mut c.slot_types, s, t),
            OutputPin(i, p) => {
                put(&mut c.output_pins, i, p);
                let r = partner(p, c.output_pins_r.as_ref().unwrap()[i]);
                put(&mut c.output_pins_r, i, r);
            }
            OutputPinR(i, p) => put(&mut c.output_pins_r, i, p),
            PwmLevel(i, l) => put(&mut c.pwm_levels, i, l),
            OutputsEnable(on) => c.outputs_on = Some(on),
            OutputCount(n) => c.output_count = Some(n),
            BckPin(r, p) => put(&mut c.bck_pins, r, p),
            ClockPinMode(m) => c.clock_pin_mode = Some(m),
            ClockMode(m) => c.clock_mode = Some(m),
            MckEnable(e) => c.mck_enabled = Some(e),
            MckPin(p) => c.mck_pin = Some(p),
            MckMultiplier(m) => c.mck_multiplier = Some(m),
            SpdifPin(i, p) => put(&mut c.spdif_pins, i, p),
            SpdifEnable(e) => c.spdif_enabled = Some(e),
            SpdifCount(n) => c.spdif_count = Some(n),
            I2sEnable(e) => c.i2s_enabled = Some(e),
            I2sChannels(n) => c.i2s_channels = Some(n),
            I2sRxPin(i, p) => put(&mut c.i2s_rx_pins, i, p),
            I2sRate(r) => c.i2s_rate = Some(r),
            InputSource(s) => c.input_source = Some(s),
            AdatPin(p) => c.adat_pin = Some(p),
            AdatEnable(e) => c.adat_enabled = Some(e),
            AdatInPin(p) => c.adat_in_pin = Some(p),
            AdatInClockMode(m) => c.adat_in_clock_mode = Some(m),
            AdatInEnable(e) => c.adat_in_enabled = Some(e),
        }
    }

    fn free(&self, me: &str) -> Option<u64> {
        Some((0..30u8).filter(|&p| valid(p) && !self.held(p, me)).fold(0, |m, p| m | 1 << p))
    }

    fn logged(&self, op: PinIoOp) -> usize {
        self.log.iter().position(|o| *o == op).unwrap_or_else(|| panic!("{op:?} not sent: {:?}", self.log))
    }

    fn apply(&mut self, target: PinIoConfig) -> (Vec<String>, Vec<String>) {
        let cur = self.c.clone();
        let mut r = PinIoApply::new(self, cur, target);
        r.run();
        (r.problems, r.notes)
    }

    fn applies(&mut self, target: PinIoConfig) -> Vec<String> {
        let (problems, notes) = self.apply(target);
        assert_eq!(problems, Vec::<String>::new());
        notes
    }
}

impl PinIoDevice for Board {
    fn perform(&mut self, op: PinIoOp) -> u8 {
        self.log.push(op);
        if self.refuse.contains(&op) {
            return PIN_CONFIG_INVALID_PIN;
        }
        // The firmware compares a queued kind with the LIVE value: a SET equal
        // to it answers OK and changes nothing, leaving any queued switch.
        let same = match op {
            SlotType(s, t) => t == self.ty(s),
            OutputsEnable(on) => Some(on) == self.c.outputs_on,
            OutputCount(n) => Some(n) == self.c.output_count,
            InputSource(s) => Some(s) == self.c.input_source,
            _ => false,
        };
        if same {
            return 0;
        }
        let s = self.verdict(op);
        if s == PIN_CONFIG_SUCCESS {
            if PinIoApply::<Board>::is_deferred(op) { self.pending.push(op) } else { self.commit(op) }
        }
        s
    }
    fn wait_for_apply(&mut self, op: PinIoOp) -> bool {
        if !self.applies_queued {
            return false;
        }
        if let Some(i) = self.pending.iter().position(|o| *o == op) {
            let op = self.pending.remove(i);
            self.commit(op);
        }
        true
    }
    fn free_mask_output(&mut self, i: usize) -> Option<u64> { self.free(&format!("out{i}")) }
    fn free_mask_spdif(&mut self, i: usize) -> Option<u64> { self.free(&format!("spdif{i}")) }
    fn free_mask_i2s(&mut self, p: usize) -> Option<u64> { self.free(&format!("i2s{p}")) }

    /// Active claims plus every stored pin of a function that is off.
    fn claimed_pins(&mut self) -> Option<HashSet<u8>> {
        let mut s: HashSet<u8> = self.active().into_iter().map(|(_, p)| p).collect();
        s.extend(&self.foreign);
        for v in [&self.c.output_pins, &self.c.output_pins_r, &self.c.spdif_pins, &self.c.i2s_rx_pins] {
            s.extend(v.as_ref().unwrap());
        }
        s.extend(self.c.bck_pins.as_ref().unwrap().iter().flat_map(|&p| [p, p + 1]));
        s.extend([self.c.mck_pin.unwrap(), self.c.adat_pin.unwrap()]);
        s.extend(self.c.adat_in_pin.filter(|&p| p != ADAT_INPUT_PIN_UNSET));
        Some(s)
    }
    fn conflict_text(&mut self, _: PinIoOp, pins: &[u8]) -> Option<String> {
        self.conflict_pins = pins.to_vec();
        Some("held".into())
    }
}

/// A quiet RP2350: four S/PDIF slots on 6-9 with the default right pins, clocks idle.
fn base() -> PinIoConfig {
    PinIoConfig {
        slot_types: Some(vec![0; 4]), output_pins: Some(vec![6, 7, 8, 9]), output_pins_r: Some(vec![7, 6, 9, 8]),
        pwm_levels: Some(vec![2; 4]), outputs_on: Some(true), output_count: Some(4),
        bck_pins: Some(vec![14, 26]), clock_pin_mode: Some(0), clock_mode: Some(0),
        mck_enabled: Some(false), mck_pin: Some(13), mck_multiplier: Some(0),
        spdif_pins: Some(vec![5, 20, 21, 22]), spdif_enabled: Some(true), spdif_count: Some(1),
        i2s_enabled: Some(false), i2s_channels: Some(2), i2s_rx_pins: Some(vec![1, 2, 3, 4]), i2s_rate: Some(1),
        input_source: Some(INPUT_SOURCE_USB), adat_pin: Some(12), adat_enabled: Some(false),
        adat_in_pin: Some(ADAT_INPUT_PIN_UNSET), adat_in_clock_mode: Some(0), adat_in_enabled: Some(false),
    }
}

/// Slot 1 PWM on slice 5 (GPIO 10/11), the rest S/PDIF.
fn pwm_base() -> PinIoConfig {
    PinIoConfig {
        slot_types: Some(vec![OUTPUT_TYPE_PWM, 0, 0, 0]), output_pins: Some(vec![10, 7, 8, 9]),
        output_pins_r: Some(vec![11, 6, 9, 8]), ..base()
    }
}

/// The old order set the slot type first, which start-checks the OLD clock
/// pair; here the pair is stored before the slot goes to I2S.
#[test]
fn clock_pins_before_slot_type() {
    let mut dev = Board::new(PinIoConfig { spdif_count: Some(2), spdif_pins: Some(vec![5, 14, 21, 22]), ..base() });
    let tgt = PinIoConfig { slot_types: Some(vec![1, 0, 0, 0]), bck_pins: Some(vec![16, 26]), ..dev.c.clone() };
    dev.applies(tgt.clone());
    assert_eq!(dev.c, tgt);
    assert!(dev.logged(BckPin(0, 16)) < dev.logged(SlotType(0, 1)));
}

/// Moving the clock pair the I2S outputs run on parks them on S/PDIF.
#[test]
fn clock_pin_change_while_slots_stay_i2s() {
    let mut dev = Board::new(PinIoConfig { slot_types: Some(vec![1, 1, 0, 0]), ..base() });
    let tgt = PinIoConfig { bck_pins: Some(vec![16, 26]), ..dev.c.clone() };
    dev.applies(tgt.clone());
    assert_eq!(dev.c, tgt);
}

/// The I2S block switches on once its data pins are in place, then the source follows.
#[test]
fn source_after_rx_pins() {
    let mut dev = Board::new(base());
    let tgt = PinIoConfig {
        spdif_pins: Some(vec![19, 20, 21, 22]), i2s_rx_pins: Some(vec![5, 2, 3, 4]), i2s_enabled: Some(true),
        input_source: Some(INPUT_SOURCE_I2S), ..base()
    };
    dev.applies(tgt.clone());
    assert_eq!(dev.c, tgt);
    assert!(dev.logged(I2sEnable(true)) < dev.logged(InputSource(INPUT_SOURCE_I2S)));
}

/// Two running outputs swapping pins go through a pin with no claim of any
/// kind, stored ones included.
#[test]
fn output_swap_routes_through_an_unclaimed_pin() {
    let mut dev = Board::new(base());
    let notes = dev.applies(PinIoConfig { output_pins: Some(vec![7, 6, 8, 9]), ..base() });
    assert_eq!(dev.c.output_pins, Some(vec![7, 6, 8, 9]));
    assert_eq!(notes.len(), 1);
    let temps: Vec<u8> = dev.log.iter().filter_map(|o| match o { OutputPin(_, p) if ![6, 7].contains(p) => Some(*p), _ => None }).collect();
    assert_eq!(temps.len(), 1);
    assert!(!Board::new(base()).claimed_pins().unwrap().contains(&temps[0]));
}

/// An input in the swap takes the temp pin, since it drives nothing.
#[test]
fn swap_with_an_input_moves_the_input() {
    let mut dev = Board::new(base());
    let tgt = PinIoConfig { output_pins: Some(vec![5, 7, 8, 9]), spdif_pins: Some(vec![6, 20, 21, 22]), ..base() };
    dev.applies(tgt.clone());
    assert_eq!((&dev.c.output_pins, &dev.c.spdif_pins), (&tgt.output_pins, &tgt.spdif_pins));
    let detours: Vec<_> = dev.log.iter().filter(|o| matches!(o, SpdifPin(0, p) | OutputPin(0, p) if ![5, 6].contains(p))).collect();
    assert!(detours.len() == 1 && matches!(detours[0], SpdifPin(..)), "{detours:?}");
}

/// No unclaimed pin for an output-only swap: nothing moves, the user is told.
#[test]
fn swap_with_no_eligible_pin_stops() {
    let mut dev = Board::new(base());
    dev.foreign = (0..30).filter(|&p| valid(p) && p != 6 && p != 7).collect();
    let (problems, notes) = dev.apply(PinIoConfig { output_pins: Some(vec![7, 6, 8, 9]), ..base() });
    assert_eq!(dev.c, base());
    assert!(!problems.is_empty());
    assert!(notes.iter().any(|n| n.contains("by hand")), "{notes:?}");
}

/// The second move of a swap is refused: the first goes back.
#[test]
fn swap_rolls_back_when_the_second_move_fails() {
    let mut dev = Board::new(base());
    dev.refuse = vec![OutputPin(1, 6)];
    let (problems, _) = dev.apply(PinIoConfig { output_pins: Some(vec![7, 6, 8, 9]), ..base() });
    assert_eq!(dev.c.output_pins, base().output_pins);
    assert!(!problems.is_empty());
}

/// The data pin moves first (dragging the right pin), then the switch claims the pair.
#[test]
fn pwm_switch_moves_pins_then_claims_the_pair() {
    let mut dev = Board::new(base());
    dev.applies(pwm_base());
    assert_eq!(dev.c, pwm_base());
    assert!(dev.logged(OutputPin(0, 10)) < dev.logged(SlotType(0, OUTPUT_TYPE_PWM)));
}

/// The default right pin of slot 1 is slot 2's live data pin: the switch is refused.
#[test]
fn pwm_switch_refused_on_a_held_right_pin() {
    let mut dev = Board::new(base());
    let (problems, _) = dev.apply(PinIoConfig { slot_types: Some(vec![OUTPUT_TYPE_PWM, 0, 0, 0]), ..base() });
    assert_eq!(dev.c, base());
    assert!(problems[0].starts_with("Output 1 switch to PWM rejected by the device (pin already in use)"), "{problems:?}");
}

/// A latency below 3 ms bars PWM (VC_ERR_STATE); the reason names the latency.
#[test]
fn pwm_switch_refused_by_latency() {
    let mut dev = Board::new(base());
    dev.pwm_barred = true;
    let (problems, _) = dev.apply(pwm_base());
    assert_eq!(dev.c.slot_types, base().slot_types);
    assert!(problems.iter().any(|p| p.contains("output latency of 3 ms")), "{problems:?}");
}

/// Moving a running PWM pair parks the slot on S/PDIF and switches it back after.
#[test]
fn pwm_pair_move_parks_and_restores() {
    let mut dev = Board::new(pwm_base());
    let tgt = PinIoConfig { output_pins: Some(vec![18, 7, 8, 9]), output_pins_r: Some(vec![19, 6, 9, 8]), ..pwm_base() };
    dev.applies(tgt.clone());
    assert_eq!(dev.c, tgt);
    assert!(dev.logged(SlotType(0, OUTPUT_TYPE_SPDIF)) < dev.logged(OutputPin(0, 18)));
    assert!(dev.logged(OutputPin(0, 18)) < dev.logged(SlotType(0, OUTPUT_TYPE_PWM)));
}

/// Swapping the pair's channels is a right-pin move only.
#[test]
fn pwm_channel_swap() {
    let mut dev = Board::new(pwm_base());
    let tgt = PinIoConfig { output_pins: Some(vec![11, 7, 8, 9]), output_pins_r: Some(vec![10, 6, 9, 8]), ..pwm_base() };
    dev.applies(tgt.clone());
    assert_eq!(dev.c, tgt);
}

/// A right pin outside the left pin's slice is refused with its own reason.
#[test]
fn a_right_pin_that_does_not_pair_is_reported() {
    let mut dev = Board::new(base());
    let (problems, _) = dev.apply(PinIoConfig { output_pins_r: Some(vec![18, 6, 9, 8]), ..base() });
    assert_eq!(dev.c, base());
    assert!(problems.iter().any(|p| p.contains("not the PWM partner of the left pin")), "{problems:?}");
}

/// Levels apply after the types; a level past High is refused.
#[test]
fn pwm_levels() {
    let mut dev = Board::new(pwm_base());
    let (problems, _) = dev.apply(PinIoConfig { pwm_levels: Some(vec![0, 2, 3, 2]), ..pwm_base() });
    assert_eq!(dev.c.pwm_levels, Some(vec![0, 2, 2, 2]));
    assert_eq!(problems, ["Output 3 PWM level rejected by the device (invalid value)"]);
}

/// Cutting the count below the input that is the source: the source steps aside first.
#[test]
fn source_steps_aside_before_its_input_is_cut() {
    let mut dev = Board::new(PinIoConfig { spdif_count: Some(2), input_source: Some(INPUT_SOURCE_SPDIF2), ..base() });
    let tgt = PinIoConfig { spdif_count: Some(1), input_source: Some(INPUT_SOURCE_SPDIF), ..base() };
    dev.applies(tgt.clone());
    assert_eq!(dev.c, tgt);
}

/// Switching a whole block off under the source, to one whose block the target
/// turns on: it goes via USB.
#[test]
fn source_leaves_a_block_that_goes_off() {
    let mut dev = Board::new(PinIoConfig { input_source: Some(INPUT_SOURCE_SPDIF), ..base() });
    let tgt = PinIoConfig { spdif_enabled: Some(false), i2s_enabled: Some(true), input_source: Some(INPUT_SOURCE_I2S), ..base() };
    dev.applies(tgt.clone());
    assert_eq!(dev.c, tgt);
    assert_eq!(dev.log[0], InputSource(INPUT_SOURCE_USB));
}

/// A source switch into a block that is already on needs no pin at all.
#[test]
fn source_switch_into_an_on_block_needs_no_pins() {
    let mut dev = Board::new(PinIoConfig { i2s_enabled: Some(true), spdif_count: Some(3), ..base() });
    let spdif3 = INPUT_SOURCE_SPDIF2 + 1;
    let tgt = PinIoConfig { input_source: Some(spdif3), ..dev.c.clone() };
    dev.applies(tgt);
    assert_eq!(dev.log, [InputSource(spdif3)]);
}

/// The I2S block claims its clock pair even with no I2S output: a held BCK pin
/// refuses the switch and the source stays where it was.
#[test]
fn i2s_block_refused_on_a_held_clock_pin() {
    let mut dev = Board::new(PinIoConfig { output_pins: Some(vec![6, 15, 8, 9]), ..base() });
    let tgt = PinIoConfig { i2s_enabled: Some(true), input_source: Some(INPUT_SOURCE_I2S), ..dev.c.clone() };
    let (problems, notes) = dev.apply(tgt);
    assert_eq!((dev.c.i2s_enabled, dev.c.input_source), (Some(false), Some(INPUT_SOURCE_USB)));
    assert!(problems.iter().any(|p| p.starts_with("I2S input rejected")), "{problems:?}");
    assert!(notes.iter().any(|n| n.contains("stayed on USB")), "{notes:?}");
}

/// A count raise claims every new input as one unit.
#[test]
fn spdif_count_raise_is_all_or_nothing() {
    let mut dev = Board::new(PinIoConfig { spdif_pins: Some(vec![5, 20, 7, 22]), ..base() });
    let (problems, _) = dev.apply(PinIoConfig { spdif_count: Some(4), ..dev.c.clone() });
    assert_eq!(dev.c.spdif_count, Some(1));
    assert!(problems.iter().any(|p| p.starts_with("S/PDIF input count rejected")), "{problems:?}");
}

/// A refused I2S channel raise asks about the new pairs only, not the ones
/// already running.
#[test]
fn i2s_channel_raise_reports_only_the_new_pairs() {
    let mut dev = Board::new(PinIoConfig { i2s_enabled: Some(true), i2s_rx_pins: Some(vec![1, 7, 3, 4]), ..base() });
    let (problems, _) = dev.apply(PinIoConfig { i2s_channels: Some(4), ..dev.c.clone() });
    assert_eq!(dev.c.i2s_channels, Some(2));
    assert!(problems.iter().any(|p| p.starts_with("I2S input channels rejected")), "{problems:?}");
    assert_eq!(dev.conflict_pins, [7]);
}

/// While the block is off its count and pins are plain stores; the switch then
/// claims them all at once.
#[test]
fn spdif_count_and_pins_store_while_off() {
    let mut dev = Board::new(PinIoConfig { spdif_enabled: Some(false), spdif_pins: Some(vec![5, 6, 21, 22]), ..base() });
    let tgt = PinIoConfig { spdif_count: Some(2), spdif_pins: Some(vec![5, 19, 21, 22]), ..base() };
    dev.applies(tgt.clone());
    assert_eq!(dev.c, tgt);
    assert!(dev.logged(SpdifCount(2)) < dev.logged(SpdifEnable(true)));
}

/// Lowering the count frees pins before anything wants them, here for ADAT and
/// for a PWM pair on slot 1's factory pins.
#[test]
fn lower_count_frees_pins_first() {
    let mut dev = Board::new(PinIoConfig { adat_enabled: Some(true), ..base() });
    let tgt = PinIoConfig {
        output_count: Some(1), slot_types: Some(vec![OUTPUT_TYPE_PWM, 0, 0, 0]), adat_pin: Some(8), ..dev.c.clone()
    };
    dev.applies(tgt.clone());
    assert_eq!(dev.log[0], OutputCount(1));
    assert_eq!(dev.c, tgt);
}

/// ADAT takes output 1's pin: the outputs go off first, and nothing visits a spare pin.
#[test]
fn adat_takes_a_main_output_pin() {
    let mut dev = Board::new(base());
    let notes = dev.applies(PinIoConfig { outputs_on: Some(false), adat_pin: Some(6), adat_enabled: Some(true), ..base() });
    assert_eq!(notes, Vec::<String>::new());
    assert_eq!(dev.log, [OutputsEnable(false), AdatPin(6), AdatEnable(true)]);
}

/// And back: ADAT leaves the pin before the outputs start on it.
#[test]
fn outputs_start_after_adat_leaves_their_pin() {
    let mut dev = Board::new(PinIoConfig { outputs_on: Some(false), adat_pin: Some(6), adat_enabled: Some(true), ..base() });
    let tgt = PinIoConfig { adat_enabled: Some(true), ..base() };
    dev.applies(tgt.clone());
    assert_eq!(dev.c, tgt);
    assert!(dev.logged(AdatPin(12)) < dev.logged(OutputsEnable(true)));
}

/// A raise is refused until the new slots' pins have moved, so types and pins
/// are stored first, and a stopped slot is not parked.
#[test]
fn raise_stores_the_new_slots_first() {
    let mut dev = Board::new(PinIoConfig { output_count: Some(2), output_pins: Some(vec![6, 7, 5, 5]), ..base() });
    let tgt = PinIoConfig {
        slot_types: Some(vec![0, 0, OUTPUT_TYPE_PWM, 1]), output_pins: Some(vec![6, 7, 18, 9]),
        output_pins_r: Some(vec![7, 6, 19, 8]), ..base()
    };
    dev.applies(tgt.clone());
    assert_eq!(dev.c, tgt);
    assert!(!dev.log.contains(&SlotType(2, OUTPUT_TYPE_SPDIF)));
    assert_eq!(dev.log.last(), Some(&OutputCount(4)));
}

/// While off the count is a plain store, and the switch then claims every slot at once.
#[test]
fn count_before_switching_on() {
    let mut dev = Board::new(PinIoConfig { outputs_on: Some(false), output_count: Some(1), ..base() });
    dev.applies(base());
    assert_eq!(dev.log, [OutputCount(4), OutputsEnable(true)]);
}

/// A target without the two settings (an older file) leaves them alone and
/// stores the pins of the slots that are not in use, held or not.
#[test]
fn a_target_without_the_settings_keeps_them() {
    let mut dev = Board::new(PinIoConfig {
        outputs_on: Some(false), output_count: Some(2), adat_pin: Some(8), adat_enabled: Some(true), ..base()
    });
    let mut want = dev.c.clone();
    want.output_pins = Some(vec![8, 7, 6, 9]);
    dev.applies(PinIoConfig { outputs_on: None, output_count: None, ..want.clone() });
    assert_eq!((&dev.c.output_pins, dev.c.outputs_on, dev.c.output_count), (&want.output_pins, Some(false), Some(2)));
}

/// The I2S clock pins are locked only while an I2S output runs.
#[test]
fn clock_pins_move_under_a_stopped_i2s_output() {
    let mut dev = Board::new(PinIoConfig { output_count: Some(2), slot_types: Some(vec![0, 0, 1, 0]), ..base() });
    dev.applies(PinIoConfig { bck_pins: Some(vec![16, 26]), ..dev.c.clone() });
    assert_eq!(dev.log, [BckPin(0, 16)]);
}

/// A held pin changes nothing, a barred PWM output names the latency.
#[test]
fn a_refused_start_is_reported() {
    let mut dev = Board::new(PinIoConfig { outputs_on: Some(false), ..base() });
    dev.foreign = [9].into();
    let (problems, _) = dev.apply(base());
    assert_eq!(dev.c.outputs_on, Some(false));
    assert_eq!(problems, ["Main outputs rejected by the device (pin already in use): held"]);

    let mut barred = Board::new(PinIoConfig {
        output_count: Some(1), slot_types: Some(vec![0, OUTPUT_TYPE_PWM, 0, 0]), output_pins: Some(vec![6, 18, 8, 9]),
        output_pins_r: Some(vec![7, 19, 9, 8]), ..base()
    });
    barred.pwm_barred = true;
    let (problems, _) = barred.apply(PinIoConfig { output_count: Some(2), ..barred.c.clone() });
    assert_eq!(barred.c.output_count, Some(1));
    assert!(problems[0].contains("output latency of 3 ms"), "{problems:?}");
}

/// A queued switch that never lands is reported, and the routine does not
/// carry on as if it had.
#[test]
fn a_queued_switch_that_never_lands_is_reported() {
    let mut dev = Board::new(PinIoConfig { slot_types: Some(vec![1, 1, 0, 0]), ..base() });
    dev.applies_queued = false;
    let (problems, _) = dev.apply(PinIoConfig { bck_pins: Some(vec![16, 26]), ..dev.c.clone() });
    assert!(problems.iter().any(|p| p.contains("did not take effect")), "{problems:?}");
    assert_eq!(dev.c.bck_pins, Some(vec![14, 26]), "the pair could not move under running clocks");
}

/// With the I2S block on the clock pair is in use, so an output swapping onto
/// LRCLK while the pair moves onto the output's pin needs a temporary pin.
#[test]
fn swap_with_the_clock_pair_while_the_i2s_block_is_on() {
    let mut dev = Board::new(PinIoConfig { i2s_enabled: Some(true), output_pins: Some(vec![16, 7, 8, 9]), ..base() });
    let tgt = PinIoConfig { bck_pins: Some(vec![16, 26]), output_pins: Some(vec![15, 7, 8, 9]), ..dev.c.clone() };
    dev.applies(tgt);
    assert_eq!((&dev.c.bck_pins.as_ref().unwrap()[0], &dev.c.output_pins.as_ref().unwrap()[0]), (&16, &15));
}

/// A target that leaves the source alone keeps the playing input's block, as
/// the firmware's restores do: the count is not cut below it.
#[test]
fn the_live_source_keeps_its_block() {
    let mut dev = Board::new(PinIoConfig { spdif_count: Some(2), input_source: Some(INPUT_SOURCE_SPDIF2), ..base() });
    let notes = dev.applies(PinIoConfig { spdif_count: Some(1), input_source: None, ..base() });
    assert_eq!((dev.c.input_source, dev.c.spdif_count), (Some(INPUT_SOURCE_SPDIF2), Some(2)));
    assert!(notes.iter().any(|n| n.contains("S/PDIF input 2 stayed on")), "{notes:?}");

    let mut dev = Board::new(PinIoConfig { i2s_enabled: Some(true), input_source: Some(INPUT_SOURCE_I2S), ..base() });
    dev.applies(PinIoConfig { input_source: None, ..base() });
    assert_eq!((dev.c.input_source, dev.c.i2s_enabled), (Some(INPUT_SOURCE_I2S), Some(true)));
}

/// A function that is off stores a held pin; enabling it there is refused and reported.
#[test]
fn enable_on_a_held_pin_is_reported() {
    let mut dev = Board::new(base());
    let (problems, _) = dev.apply(PinIoConfig { mck_enabled: Some(true), mck_pin: Some(6), ..base() });
    assert_eq!((dev.c.mck_pin, dev.c.mck_enabled), (Some(6), Some(false)));
    assert!(problems.iter().any(|p| p.starts_with("MCK enable")), "{problems:?}");
}
