//! What stops the main outputs from starting, and the words for it (macOS
//! `OutputBlock.swift`). The device accepts a switch or count change at once
//! and makes it a little later; `commands.rs` holds the commands.

use crate::cs::ty;
use crate::pinio::{pwm_pins_pair, pwm_slice};
use crate::pinmap::{decode_claims, function, PinClaim, CLAIMS_REQUEST};
use crate::protocol::*;
use crate::registry::vc;
use crate::transport::PIN_CONFIG_WIRED_ONLY;
use crate::types::*;
use crate::DspiCore;

/// The main outputs' switch and how many slots run while it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputBlock {
    pub on: bool,
    pub count: u8,
}

impl OutputBlock {
    /// Whether `slot` (from 0) runs and holds its pins.
    pub fn uses(&self, slot: usize) -> bool {
        self.on && slot < self.count as usize
    }
}

/// One reason the device would refuse to start output slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartProblem {
    /// From 0; None for something all the starting slots share.
    pub slot: Option<usize>,
    pub text: String,
}

impl StartProblem {
    /// With the output named, for a message that covers several of them.
    pub fn named(&self) -> String {
        match self.slot {
            Some(s) => format!("Output {}: {}", s + 1, self.text),
            None => self.text.clone(),
        }
    }
}

impl DspiCore {
    /// The switch and count once an accepted change has been made. The device
    /// judges further changes against this, not against what runs now.
    pub fn eventual_output_block(&self) -> OutputBlock {
        OutputBlock { on: self.state.outputs_on, count: self.state.output_slot_count }
    }

    /// Why the device would refuse `target`, from the cached claims.
    pub fn output_start_problems(&self, target: OutputBlock) -> Vec<StartProblem> {
        self.start_problems(target, &self.pin_map().claims)
    }

    /// The same against a fresh claim list, after a refusal.
    pub fn describe_output_refusal(&self, target: OutputBlock) -> Vec<StartProblem> {
        let fresh = self.dev().and_then(|d| d.get_len(&vc::SYS::PIN_CLAIMS, 0, CLAIMS_REQUEST)).ok();
        match fresh.and_then(|d| decode_claims(&d)) {
            Some((_, claims)) => self.start_problems(target, &claims),
            None => self.output_start_problems(target),
        }
    }

    /// The device checks the starting slots as one unit, each other included.
    fn start_problems(&self, target: OutputBlock, claims: &[PinClaim]) -> Vec<StartProblem> {
        let s = &self.state;
        let before = self.eventual_output_block();
        let slots = (s.num_pin_outputs as usize).min(MAX_PHYSICAL_OUTPUTS);
        let starting: Vec<usize> = (0..slots).filter(|&i| target.uses(i) && !before.uses(i)).collect();
        let namer = self.pin_namer();
        let pins = |i: usize| -> Vec<u8> {
            if s.output_types[i] == OUTPUT_TYPE_PWM { vec![s.output_pins[i], s.output_pins_r[i]] } else { vec![s.output_pins[i]] }
        };

        let mut problems = Vec::new();
        for (n, &slot) in starting.iter().enumerate() {
            for pin in pins(slot) {
                let text = if let Some(who) = namer.owner_of(claims, pin, Some((function::OUTPUT, slot as u8))) {
                    format!("GPIO {pin} is held by {who}")
                } else if let Some(other) = starting[..n].iter().find(|&&o| pins(o).contains(&pin)) {
                    format!("GPIO {pin} is also set on Output {}", other + 1)
                } else {
                    continue;
                };
                problems.push(StartProblem { slot: Some(slot), text });
            }
            if s.output_types[slot] == OUTPUT_TYPE_PWM {
                if let Some(text) = self.pwm_start_problem(slot, target, &starting[..n], claims) {
                    problems.push(StartProblem { slot: Some(slot), text });
                }
            }
        }

        // The first I2S slot brings the clock pair up, unless something runs it already.
        let is_i2s = |i: &usize| s.output_types[*i] == OUTPUT_TYPE_I2S;
        let runs = s.input_enable_mask & INPUT_ENABLE_I2S != 0 || (0..slots).any(|i| before.uses(i) && is_i2s(&i));
        if !runs && starting.iter().any(is_i2s) {
            let slave = s.i2s_clock_pin_mode == 1 && s.i2s_clock_mode == 1;
            let bck = if slave { s.i2s_bck_pin_slave } else { s.i2s_bck_pin };
            for pin in [bck, bck.wrapping_add(1)] {
                let others: Vec<PinClaim> = claims.iter().filter(|c| c.function != function::I2S_CLOCK).copied().collect();
                let text = if let Some(who) = namer.owner_of(&others, pin, None) {
                    format!("I2S clock pin GPIO {pin} is held by {who}")
                } else if let Some(slot) = starting.iter().find(|&&o| pins(o).contains(&pin)) {
                    format!("I2S clock pin GPIO {pin} is also set on Output {}", slot + 1)
                } else {
                    continue;
                };
                problems.push(StartProblem { slot: None, text });
            }
        }
        problems
    }

    /// The rules only a PWM slot has: a legal pair, a PWM slice of its own,
    /// and a latency PWM can run at.
    fn pwm_start_problem(&self, slot: usize, target: OutputBlock, starting: &[usize], claims: &[PinClaim]) -> Option<String> {
        let s = &self.state;
        let (l, r) = (s.output_pins[slot], s.output_pins_r[slot]);
        if !pwm_pins_pair(l, r) {
            return Some(format!("GPIO {l} and GPIO {r} are not a PWM pair"));
        }
        let slice = pwm_slice(l);
        // Two outputs on one slice are named only when they share no pin, which is reported already.
        let other = (0..(s.num_pin_outputs as usize).min(MAX_PHYSICAL_OUTPUTS)).find(|&o| {
            let theirs = [s.output_pins[o], s.output_pins_r[o]];
            o != slot && target.uses(o) && s.output_types[o] == OUTPUT_TYPE_PWM
                && (self.eventual_output_block().uses(o) || starting.contains(&o))
                && !theirs.contains(&l) && !theirs.contains(&r) && pwm_slice(theirs[0]) == slice
        });
        if let Some(o) = other {
            return Some(format!("GPIO {l}/{r} use the same PWM hardware as Output {}", o + 1));
        }
        let dimmer = claims.iter().find(|c| {
            c.active && c.function == function::CONTROL_SURFACE && [ty::LED_PWM, ty::AUX_PWM].contains(&c.cs_type)
                && c.gpio != l && c.gpio != r && pwm_slice(c.gpio) == slice
        });
        if let Some(c) = dimmer {
            return Some(format!("GPIO {l}/{r} use the same PWM hardware as {} on GPIO {}", self.pin_namer().owner_name(c), c.gpio));
        }
        s.latency_options.iter().any(|o| o.id != 0 && o.id == s.latency.requested_id && o.flags & LATENCY_FLAG_NOT_PWM != 0)
            .then(|| "PWM needs an output latency of 3 ms or more".into())
    }

    /// Why the device plays nothing, or will at a high rate, while the main
    /// outputs are off. The flag is false when it is only a limit to know about.
    pub fn no_main_output_notice(&self, rate_hz: u32) -> Option<(String, bool)> {
        let s = &self.state;
        if s.outputs_on {
            return None;
        }
        let adat = s.platform_id == 1;
        if !adat || !s.adat_out_enabled {
            return Some((if adat { "The main outputs and ADAT are both off, so nothing plays." }
                         else { "The main outputs are off, so nothing plays." }.into(), true));
        }
        if rate_hz > 48_000 {
            return Some((format!("Only ADAT is on, and it pauses above 48 kHz, so nothing plays at {} kHz.", rate_hz as f64 / 1000.0), true));
        }
        Some(("Only ADAT is on. It pauses above 48 kHz, so nothing plays at 88.2 or 96 kHz.".into(), false))
    }
}

/// The message for a refused switch or count, naming pins and their holders.
pub fn output_refusal_message(status: u8, target: OutputBlock, enabling: bool, problems: &[StartProblem]) -> String {
    let what = if enabling {
        "enable the main outputs".to_string()
    } else {
        format!("use {} output{}", target.count, if target.count == 1 { "" } else { "s" })
    };
    match status {
        PIN_CONFIG_WIRED_ONLY => return "Main outputs not changed. Available over USB only.".into(),
        PIN_CONFIG_INVALID_OUTPUT => return "This device doesn't support that number of outputs".into(),
        0xFF => return "Main outputs not changed: the device did not answer".into(),
        _ => {}
    }
    if !problems.is_empty() {
        return format!("Can't {what}. {}", problems.iter().map(StartProblem::named).collect::<Vec<_>>().join("; "));
    }
    let why = match status {
        PIN_CONFIG_PIN_IN_USE => "a pin it needs is in use",
        PIN_CONFIG_INVALID_PIN => "the pins of an output are invalid",
        PIN_CONFIG_OUTPUT_ACTIVE => "a PWM output needs an output latency of 3 ms or more, at a sample rate PWM supports",
        _ => "the device refused the change",
    };
    format!("Can't {what}: {why}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::MockTransport;

    fn claim(gpio: u8, function: u8, index: u8, cs_type: u8) -> PinClaim {
        PinClaim { gpio, function, index, active: true, role: 0, cs_type }
    }

    fn board(on: bool, count: u8) -> DspiCore {
        let mut c = DspiCore::new();
        let s = &mut c.state;
        (s.platform_id, s.num_pin_outputs, s.outputs_on, s.output_slot_count) = (1, 4, on, count);
        (s.outputs_on_live, s.output_slot_count_live) = (on, count);
        s.output_types = [0; 4];
        s.output_pins = [6, 7, 8, 9];
        s.output_pins_r = [7, 6, 9, 8];
        (s.i2s_bck_pin, s.i2s_clock_pin_mode, s.i2s_clock_mode, s.input_enable_mask) = (14, 0, 0, 0);
        c
    }

    fn texts(c: &DspiCore, claims: &[PinClaim], on: bool, count: u8) -> Vec<String> {
        c.start_problems(OutputBlock { on, count }, claims).iter().map(StartProblem::named).collect()
    }

    #[test]
    fn start_problems_name_pin_and_holder() {
        let c = board(true, 2);
        let claims = [claim(6, function::OUTPUT, 0, 0), claim(7, function::OUTPUT, 1, 0), claim(8, function::ADAT_TX, 0, 0),
                      claim(9, function::UART_CTRL, 0, 0)];
        assert_eq!(texts(&c, &claims, true, 3), ["Output 3: GPIO 8 is held by ADAT Output"]);
        assert_eq!(texts(&c, &claims, true, 4).len(), 2);
        assert!(texts(&c, &claims, true, 1).is_empty(), "lowering is never refused");
        assert!(texts(&c, &claims, false, 4).is_empty(), "nothing starts");
    }

    #[test]
    fn starting_slots_are_checked_as_one_unit() {
        let mut c = board(false, 4);
        c.state.output_pins = [6, 6, 8, 9];
        assert_eq!(texts(&c, &[], true, 4), ["Output 2: GPIO 6 is also set on Output 1"]);
        assert!(texts(&c, &[], true, 1).is_empty());
    }

    #[test]
    fn the_i2s_clock_pair_is_checked_when_a_slot_brings_it_up() {
        let mut c = board(false, 4);
        c.state.output_types[0] = OUTPUT_TYPE_I2S;
        let held = [claim(15, function::CONTROL_SURFACE, 2, 1)];
        assert_eq!(texts(&c, &held, true, 1), ["I2S clock pin GPIO 15 is held by Control Surface 3"]);
        c.state.input_enable_mask = INPUT_ENABLE_I2S;
        assert!(texts(&c, &held, true, 1).is_empty(), "the I2S input runs the pair already");
        c.state.input_enable_mask = 0;
        c.state.output_pins[1] = 14;
        assert_eq!(texts(&c, &[], true, 2), ["I2S clock pin GPIO 14 is also set on Output 2"]);
    }

    #[test]
    fn pwm_rules() {
        let mut c = board(false, 4);
        c.state.output_types = [OUTPUT_TYPE_PWM, OUTPUT_TYPE_PWM, 0, 0];
        assert!(texts(&c, &[], true, 1).is_empty(), "a count of 1 leaves GPIO 7 free");
        assert!(!texts(&c, &[], true, 2).is_empty());
        (c.state.output_pins, c.state.output_pins_r) = ([6, 8, 8, 9], [7, 9, 9, 8]);
        assert!(texts(&c, &[], true, 2).is_empty(), "GPIO 8 and 9 are free at a count of 2");
        (c.state.output_pins, c.state.output_pins_r) = ([6, 22, 8, 9], [7, 23, 9, 8]);
        assert_eq!(texts(&c, &[], true, 2), ["Output 2: GPIO 22/23 use the same PWM hardware as Output 1"]);
        assert_eq!(texts(&c, &[claim(22, function::CONTROL_SURFACE, 0, ty::LED_PWM)], true, 1),
                   ["Output 1: GPIO 6/7 use the same PWM hardware as Control Surface 1 on GPIO 22"]);
        c.state.latency_options[0] = LatencyOption { id: 3, flags: LATENCY_FLAG_NOT_PWM, ..Default::default() };
        c.state.latency.requested_id = 3;
        assert_eq!(texts(&c, &[], true, 1), ["Output 1: PWM needs an output latency of 3 ms or more"]);
        c.state.output_pins_r[0] = 9;
        assert_eq!(texts(&c, &[], true, 1), ["Output 1: GPIO 6 and GPIO 9 are not a PWM pair"]);
    }

    /// The refusal is described from a fresh claim list, not the cached map.
    #[test]
    fn a_refusal_names_pin_and_holder() {
        let mut c = board(false, 2);
        let t = MockTransport::new(|r| {
            Ok(if r.id() == vc::SYS::PIN_CLAIMS.id { vec![1, 0, 0, 0, 1, 0, 0, 0, 6, function::ADAT_TX, 0, 0] } else { vec![0; r.w_length as usize] })
        });
        c.device_manager.attach_for_test(t);
        let target = OutputBlock { on: true, count: 2 };
        let problems = c.describe_output_refusal(target);
        assert_eq!(output_refusal_message(PIN_CONFIG_PIN_IN_USE, target, true, &problems),
                   "Can't enable the main outputs. Output 1: GPIO 6 is held by ADAT Output");
        assert_eq!(output_refusal_message(PIN_CONFIG_PIN_IN_USE, OutputBlock { on: true, count: 3 }, false, &[]),
                   "Can't use 3 outputs: a pin it needs is in use");
        assert!(output_refusal_message(PIN_CONFIG_OUTPUT_ACTIVE, target, true, &[]).contains("3 ms"));
        assert!(output_refusal_message(0xFF, target, true, &problems).contains("did not answer"));
    }

    #[test]
    fn the_notice_when_nothing_plays() {
        let mut c = board(true, 4);
        assert_eq!(c.no_main_output_notice(96_000), None);
        c.state.outputs_on = false;
        assert!(c.no_main_output_notice(48_000).unwrap().1);
        c.state.adat_out_enabled = true;
        assert!(!c.no_main_output_notice(48_000).unwrap().1);
        let (text, silent) = c.no_main_output_notice(88_200).unwrap();
        assert!(silent && text.contains("88.2 kHz"), "{text}");
    }
}
