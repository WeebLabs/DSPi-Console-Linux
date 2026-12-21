//! The backup's Control Surfaces, control interface and wireless sections:
//! the file, and the restore decisions that need no device. A port of the
//! Windows Console's `DeviceBackupSectionsTests.cs`, test for test.
//! Restoring onto older firmware rests on these: what the target can't hold
//! must be left out and named, never sent.

use serde_json::{json, Value};

use super::cs_plan::{self, CsDeviceTables, CsTargetInfo};
use super::cs_wire::{self as w, action, aux_extras, flags, ir_proto, kind, noun, page_flags, target, ty, unit};
use super::cs_wire::{Binding, CapsHeader, DisplayCfg, DisplayPage, Group, IrCommand, Macro, MacroStep, NounDesc, TypeDesc};
use super::document::*;
use super::radio_plan::{self, BluetoothConfig, IfaceDecision, Link, WifiControlConfig, WirelessPart, WirelessTarget,
                        WirelessWriteKind};

const ALL_ACTIONS: u16 = 0x0FFF;

fn bits(actions: &[u8]) -> u16 {
    actions.iter().fold(0, |m, &a| m | (1 << a))
}

struct T {
    caps_version: u8,
    type_count: u8,
    slots: u8,
    groups: u8,
    macros: u8,
    steps: u8,
    ir_count: u8,
    delay_unit: u8,
    outputs: u8,
    noun_count: usize,
}

impl Default for T {
    fn default() -> Self {
        T {
            caps_version: 24,
            type_count: 11,
            slots: 16,
            groups: 8,
            macros: 8,
            steps: 8,
            ir_count: 16,
            delay_unit: unit::MS,
            outputs: 4,
            noun_count: 80,
        }
    }
}

/// A target with every type up to `type_count` taking every action, and a
/// handful of nouns.
fn target_with(t: T) -> CsTargetInfo {
    let mut nouns: Vec<Option<NounDesc>> = vec![None; t.noun_count];
    let mut put = |n: u8, k: u8, u: u8, actions: u16, tk: u8, count: u8, enum_count: u8| {
        if (n as usize) < t.noun_count {
            nouns[n as usize] = Some(NounDesc {
                kind: k,
                unit: u,
                actions,
                target_kind: tk,
                target_count: count,
                enum_count,
                min_q: -32000,
                max_q: 32000,
                dflags: 0,
            });
        }
    };
    use action::*;
    put(noun::MASTER_VOLUME, kind::CONTINUOUS, unit::DB, bits(&[ADJUST, STEP, INC, DEC, SET, IND_ABOVE, IND_LEVEL]), target::NONE, 0, 0);
    put(noun::USER_MUTE, kind::BOOL, unit::NONE, bits(&[TOGGLE, FOLLOW, IND_EQUALS, MOMENTARY]), target::NONE, 0, 0);
    put(noun::INPUT_SOURCE, kind::ENUM, unit::NONE, bits(&[STEP, SET, IND_EQUALS]), target::NONE, 0, 3);
    put(noun::OUTPUT_GAIN, kind::CONTINUOUS, unit::DB, bits(&[ADJUST, INC, DEC, SET]), target::OUTPUT_CH, t.outputs, 0);
    put(noun::OUTPUT_MUTE, kind::BOOL, unit::NONE, bits(&[TOGGLE, IND_EQUALS]), target::OUTPUT_CH, t.outputs, 0);
    put(noun::OUTPUT_DELAY, kind::CONTINUOUS, t.delay_unit, bits(&[ADJUST, INC, SET]), target::OUTPUT_CH, t.outputs, 0);
    put(noun::AUX, kind::BOOL, unit::NONE, bits(&[TOGGLE, IND_EQUALS]), target::AUX, 16, 0);
    put(noun::AUX_LEVEL, kind::CONTINUOUS, unit::PERCENT, bits(&[ADJUST, INC]), target::AUX, 16, 0);

    let types = (0..t.type_count).map(|_| TypeDesc { actions: ALL_ACTIONS, pin_count: 1, pin_class: 0 }).collect();
    let caps = CapsHeader {
        caps_version: t.caps_version,
        max_bindings: t.slots,
        type_count: t.type_count,
        noun_count: t.noun_count as u8,
        types,
        max_ir_commands: t.ir_count,
        max_groups: t.groups,
        max_macros: t.macros,
        max_macro_steps: t.steps,
    };
    CsTargetInfo { caps, nouns, display_max_pages: 16, current_display_cfg: None }
}

fn target_v(caps_version: u8) -> CsTargetInfo {
    target_with(T { caps_version, ..Default::default() })
}

struct Fill<'a> {
    b: &'a mut Vec<Binding>,
    n: &'a mut Vec<String>,
    ir: &'a mut Vec<IrCommand>,
    g: &'a mut Vec<Group>,
    m: &'a mut Vec<Macro>,
    p: &'a mut Vec<DisplayPage>,
}

fn tables(t: &CsTargetInfo, fill: impl FnOnce(Fill), cfg: Option<DisplayCfg>, dirty: bool) -> CsDeviceTables {
    let mut b = vec![Binding::cleared(); t.slot_count()];
    let mut n = vec![String::new(); t.slot_count()];
    let mut ir = vec![IrCommand::default(); t.ir_count()];
    let mut g = vec![Group::cleared(); t.group_count()];
    let mut m = vec![Macro::default(); t.macro_count()];
    let mut p = vec![DisplayPage::default(); t.page_count()];
    fill(Fill { b: &mut b, n: &mut n, ir: &mut ir, g: &mut g, m: &mut m, p: &mut p });
    CsDeviceTables {
        caps: t.caps.clone(),
        nouns: t.nouns.clone(),
        bindings: b,
        names: n,
        ir_commands: t.ir_supported().then_some(ir),
        groups: t.groups_supported().then(|| g),
        macros: t.groups_supported().then_some(m),
        display_cfg: t.display_supported().then(|| cfg.unwrap_or_default()),
        display_pages: t.display_supported().then_some(p),
        dirty,
    }
}

fn pot(pin: u8, n: u8, tg: u8, value: i16) -> Binding {
    Binding { ty: ty::POT, noun: n, action: action::ADJUST, gpio0: pin, gpio1: w::GPIO_UNUSED, target: tg, value, ..Binding::cleared() }
}

fn button(pin: u8, n: u8, a: u8, tg: u8, value: i16, fl: u8) -> Binding {
    Binding { ty: ty::BUTTON, noun: n, action: a, gpio0: pin, gpio1: w::GPIO_UNUSED, target: tg, value, flags: fl, ..Binding::cleared() }
}

/// A rich v24 config: two pots, a grouped button, an aux output and a button
/// switching it, a remote button, a group, a macro, a page.
fn rich(t: &CsTargetInfo) -> CsDeviceTables {
    tables(
        t,
        |f| {
            f.b[0] = pot(26, noun::MASTER_VOLUME, 0, 0);
            f.n[0] = "Volume".into();
            f.b[1] = pot(27, noun::OUTPUT_DELAY, 1, w::encode_value(12.5, unit::MS));
            f.b[1].on_delay = 15;
            f.b[2] = button(4, noun::OUTPUT_MUTE, action::TOGGLE, 0, 0, flags::GROUP);
            f.n[2] = "Mute subs".into();
            f.b[5] = Binding {
                ty: ty::AUX_PWM,
                gpio0: 10,
                gpio1: w::GPIO_UNUSED,
                value: 25 * 256,
                extras: aux_extras::BOOT_ON | aux_extras::BOOT_SAVED,
                base_bright: 50,
                ..Binding::cleared()
            };
            f.n[5] = "Amp".into();
            f.b[6] = button(11, noun::AUX, action::TOGGLE, 5, 0, 0);
            f.n[9] = "Spare".into();
            f.ir[0] = IrCommand {
                proto: ir_proto::NEC,
                code: 0x00FF10EF,
                noun: noun::MASTER_VOLUME,
                action: action::INC,
                step: 2 * 256,
                ..Default::default()
            };
            f.g[0] = Group { kind: target::OUTPUT_CH, member_mask: 0b1100, name: "Subs".into() };
            f.m[1] = Macro { name: "Movie".into(), step_count: 2, ..Default::default() };
            f.m[1].steps[0] = MacroStep { noun: noun::INPUT_SOURCE, action: action::SET, value: 2, ..Default::default() };
            f.m[1].steps[1] = MacroStep {
                noun: noun::MASTER_VOLUME,
                action: action::SET,
                value: w::encode_value(-20.0, unit::DB),
                pre_delay: 50,
                ..Default::default()
            };
            f.p[0] = DisplayPage { noun: noun::MASTER_VOLUME, ..Default::default() };
            f.p[0].set_flag(page_flags::ACTIVE, true);
            f.p[0].set_flag(page_flags::BAR, true);
        },
        None,
        true,
    )
}

fn slot<'a>(cs: &'a BackupControlSurfaces, s: i64) -> &'a BackupCsSlot {
    cs.slots.as_ref().unwrap().iter().find(|x| x.slot == s).unwrap()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-3
}

// ── File ────────────────────────────────────────────────────────────

#[test]
fn control_surfaces_round_trip_through_the_file() {
    let t = target_v(24);
    let doc = BackupDocument { control_surfaces: Some(cs_plan::capture(&rich(&t))), ..Default::default() };
    let back = deserialize(&serialize(&doc)).unwrap().control_surfaces.unwrap();

    assert!(back.had_unsaved_changes);
    assert_eq!(back.caps_version, 24);
    assert_eq!(back.slots.as_ref().unwrap().iter().map(|s| s.slot).collect::<Vec<_>>(), vec![0, 1, 2, 5, 6, 9]);
    let delay = slot(&back, 1).control.as_ref().unwrap();
    assert_eq!(delay.act.unit, unit::MS as i64);
    assert!(close(delay.act.value, 12.5));
    assert!(close(delay.on_delay_seconds, 1.5));
    assert!(delay.pin2.is_none());
    assert!(slot(&back, 9).control.is_none());
    let aux = slot(&back, 5).control.as_ref().unwrap();
    assert!(close(aux.act.value, 25.0));
    assert_eq!(aux.act.unit, unit::PERCENT as i64);
    let ir = back.ir_commands.as_ref().unwrap();
    assert_eq!(ir.len(), 1);
    assert_eq!(ir[0].act.step, Some(2.0));
    assert_eq!(ir[0].code, 0x00FF10EF);
    assert_eq!(back.groups.as_ref().unwrap()[0].channels, Some(vec![2, 3]));
    assert!(close(back.macros.as_ref().unwrap()[0].steps.as_ref().unwrap()[1].delay_seconds, 0.5));
    assert!(back.display.as_ref().unwrap().pages.as_ref().unwrap()[0].bar);

    // And back onto the same firmware, unchanged and with nothing skipped.
    let plan = cs_plan::build(&back, &t);
    assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
    let source = rich(&t);
    for s in 0..t.slot_count() {
        assert!(source.bindings[s].wire_equals(&plan.bindings.as_ref().unwrap()[s]), "slot {s}");
        assert_eq!(source.names[s], plan.names.as_ref().unwrap()[s]);
    }
    assert!(source.ir_commands.as_ref().unwrap()[0].wire_equals(&plan.ir_commands.as_ref().unwrap()[0]));
    assert!(source.groups.as_ref().unwrap()[0].wire_equals(&plan.groups.as_ref().unwrap()[0]));
    assert!(source.macros.as_ref().unwrap()[1].wire_equals(&plan.macros.as_ref().unwrap()[1]));
    assert!(source.display_pages.as_ref().unwrap()[0].wire_equals(&plan.display_pages.as_ref().unwrap()[0]));
}

#[test]
fn interfaces_and_wireless_round_trip_through_the_file() {
    let doc = BackupDocument {
        control_interfaces: Some(BackupControlInterfaces {
            uart: Some(BackupUart::from_cfg(&UartCfg { enabled: true, tx_pin: 0, rx_pin: 1, notify: true, baud: 115200 })),
            i2c: Some(BackupI2c::from_cfg(&I2cCfg { enabled: false, sda_pin: 4, scl_pin: 5, address: 0x42 })),
        }),
        wireless: Some(BackupWireless {
            wifi_enabled: Some(true),
            country: Some("GB".into()),
            ssid: Some("Home".into()),
            control: Some(BackupWifiControl { udp: Some(true), port: Some(5000), token_set: Some(true), ..Default::default() }),
            air_play_enabled: Some(false),
            bluetooth: Some(BackupBluetooth { sink: Some(true), connectable: Some(true), ..Default::default() }),
        }),
        ..Default::default()
    };
    let back = deserialize(&serialize(&doc)).unwrap();

    let ci = back.control_interfaces.as_ref().unwrap();
    let uart = ci.uart.as_ref().unwrap().to_cfg(None).unwrap();
    assert!(uart.enabled && uart.notify);
    assert_eq!(uart.baud, 115200);
    assert_eq!(ci.i2c.as_ref().unwrap().to_cfg(None).unwrap().address, 0x42);
    let wl = back.wireless.as_ref().unwrap();
    assert_eq!(wl.country.as_deref(), Some("GB"));
    assert_eq!(wl.ssid.as_deref(), Some("Home"));
    assert_eq!(wl.control.as_ref().unwrap().bits_over(0), WIFI_UDP_BIT);
    assert_eq!(wl.control.as_ref().unwrap().port, Some(5000));
    assert_eq!(wl.air_play_enabled, Some(false));
    assert_eq!(wl.bluetooth.as_ref().unwrap().sink, Some(true));
}

#[test]
fn sections_load_with_unknown_and_missing_properties() {
    let doc = BackupDocument {
        control_surfaces: Some(BackupControlSurfaces {
            slots: Some(vec![BackupCsSlot { slot: 0, name: Some("A".into()), control: None }]),
            ..Default::default()
        }),
        wireless: Some(BackupWireless { country: Some("US".into()), ..Default::default() }),
        ..Default::default()
    };
    let mut node: Value = serde_json::from_str(&serialize(&doc)).unwrap();
    node["controlSurfaces"]["futureTable"] = json!([1, 2]);
    node["controlSurfaces"]["slots"][0]["futureField"] = json!("x");
    node["wireless"]["futureRadio"] = json!({ "on": true });
    node["controlInterfaces"] = json!({ "can": {} });

    let back = deserialize(&node.to_string()).unwrap();
    let cs = back.control_surfaces.as_ref().unwrap();
    assert_eq!(cs.slots.as_ref().unwrap()[0].name.as_deref(), Some("A"));
    assert!(cs.groups.is_none());
    assert_eq!(back.wireless.as_ref().unwrap().country.as_deref(), Some("US"));
    assert!(back.wireless.as_ref().unwrap().wifi_enabled.is_none());
    assert!(back.control_interfaces.as_ref().unwrap().uart.is_none());
}

#[test]
fn missing_sections_stay_null_and_plan_nothing() {
    let back = deserialize(&serialize(&BackupDocument {
        device_settings: Some(BackupDeviceSettings { device_name: Some("Lounge".into()), ..Default::default() }),
        ..Default::default()
    }))
    .unwrap();
    assert!(back.control_surfaces.is_none());
    assert!(back.control_interfaces.is_none());
    assert!(back.wireless.is_none());

    // A section with no tables leaves every table alone.
    let plan = cs_plan::build(&BackupControlSurfaces::default(), &target_v(24));
    assert!(plan.bindings.is_none());
    assert!(plan.names.is_none());
    assert!(plan.ir_commands.is_none());
    assert!(plan.groups.is_none());
    assert!(plan.macros.is_none());
    assert!(plan.display_pages.is_none());
    assert!(plan.skipped.is_empty());
}

// ── Control Surfaces onto other firmware ────────────────────────────

#[test]
fn older_firmware_keeps_what_it_can_hold_and_names_the_rest() {
    let backup = cs_plan::capture(&rich(&target_v(24)));
    // v8: no aux types (type count 7 stops before Display), no groups or
    // macros, no display; delays are there, brightness limits are not.
    let old = target_with(T { caps_version: 8, type_count: 7, groups: 0, macros: 0, steps: 0, ..Default::default() });
    let plan = cs_plan::build(&backup, &old);
    let b = plan.bindings.as_ref().unwrap();

    // The plain pots survive, the delay pot with its on delay.
    assert_eq!(b[0].ty, ty::POT);
    assert_eq!(b[1].ty, ty::POT);
    assert_eq!(b[1].on_delay, 15);
    // The grouped button, the aux output and the button switching it don't.
    assert!(!b[2].is_configured());
    assert!(!b[5].is_configured());
    assert!(!b[6].is_configured());
    // Names stay, even on a slot whose control was skipped.
    assert_eq!(plan.names.as_ref().unwrap()[2], "Mute subs");
    assert_eq!(plan.names.as_ref().unwrap()[9], "Spare");
    assert!(plan.groups.is_none());
    assert!(plan.macros.is_none());
    assert!(plan.display_pages.is_none());

    let s = &plan.skipped;
    assert!(s.iter().any(|l| l.contains("control 3 \"Mute subs\"") && l.contains("groups are not supported")), "{s:?}");
    assert!(s.iter().any(|l| l.contains("aux output 6 \"Amp\"") && l.contains("not supported by this firmware")), "{s:?}");
    assert!(s.iter().any(|l| l.contains("control 7") && l.contains("(slot 6)")), "{s:?}");
    assert!(s.iter().any(|l| l == "Control Surfaces, target groups (not supported by this firmware)"), "{s:?}");
    assert!(s.iter().any(|l| l == "Control Surfaces, macros (not supported by this firmware)"), "{s:?}");
    assert!(s.iter().any(|l| l.contains("display pages")), "{s:?}");
    assert!(s.iter().all(|l| !l.contains('\u{2014}')));
}

#[test]
fn fields_an_older_caps_version_lacks_are_dropped_and_reported() {
    let t = target_v(24);
    let backup = cs_plan::capture(&tables(
        &t,
        |f| {
            f.b[0] = Binding {
                ty: ty::LED_PWM,
                noun: noun::USER_MUTE,
                action: action::IND_EQUALS,
                gpio0: 3,
                gpio1: w::GPIO_UNUSED,
                value: 1,
                base_bright: 40,
                on_delay: 5,
                ..Binding::cleared()
            };
        },
        None,
        false,
    ));
    let plan = cs_plan::build(&backup, &target_v(7));
    let b = &plan.bindings.as_ref().unwrap()[0];

    assert_eq!(b.ty, ty::LED_PWM);
    assert_eq!(b.base_bright, 0);
    assert_eq!(b.on_delay, 0);
    assert!(plan.skipped.iter().any(|l| l.contains("control 1") && l.contains("delays")), "{:?}", plan.skipped);
    assert!(plan.skipped.iter().any(|l| l.contains("control 1") && l.contains("brightness")), "{:?}", plan.skipped);
}

#[test]
fn limits_are_clamped_and_the_overflow_reported() {
    let t = target_v(24);
    let backup = cs_plan::capture(&tables(
        &t,
        |f| {
            for s in 0..16 {
                f.b[s] = button(s as u8, noun::USER_MUTE, action::TOGGLE, 0, 0, 0);
            }
            f.m[0] = Macro { name: "Long".into(), step_count: 8, ..Default::default() };
            for s in 0..8 {
                f.m[0].steps[s] = MacroStep { noun: noun::USER_MUTE, action: action::TOGGLE, ..Default::default() };
            }
            f.m[7] = Macro { name: "Last".into(), step_count: 1, ..Default::default() };
            f.m[7].steps[0] = MacroStep { noun: noun::USER_MUTE, action: action::TOGGLE, ..Default::default() };
            f.g[6] = Group { kind: target::OUTPUT_CH, member_mask: 0b11, name: "Pair".into() };
        },
        None,
        false,
    ));
    let plan = cs_plan::build(&backup, &target_with(T { slots: 12, groups: 4, macros: 4, steps: 6, ..Default::default() }));

    let b = plan.bindings.as_ref().unwrap();
    assert_eq!(b.len(), 12);
    assert!(b.iter().all(Binding::is_configured));
    let s = &plan.skipped;
    assert_eq!(s.iter().filter(|l| l.contains("this firmware has 12 control slots")).count(), 4, "{s:?}");
    assert_eq!(plan.macros.as_ref().unwrap()[0].step_count, 6);
    assert_eq!(s.iter().filter(|l| l.contains("macro 1 \"Long\"") && l.contains("6 steps a macro")).count(), 2, "{s:?}");
    assert!(s.iter().any(|l| l.contains("macro 8 \"Last\"") && l.contains("holds 4 macros")), "{s:?}");
    assert!(s.iter().any(|l| l.contains("group 7 \"Pair\"") && l.contains("holds 4 groups")), "{s:?}");
}

#[test]
fn channels_the_target_lacks_are_left_out() {
    let t = target_with(T { outputs: 8, ..Default::default() });
    let backup = cs_plan::capture(&tables(
        &t,
        |f| {
            f.b[0] = pot(26, noun::OUTPUT_GAIN, 6, 0);
            f.b[1] = pot(27, noun::OUTPUT_GAIN, 1, 0);
            f.g[0] = Group { kind: target::OUTPUT_CH, member_mask: 0b1100_0011, name: "Mixed".into() };
            f.g[1] = Group { kind: target::OUTPUT_CH, member_mask: 0b1100_0000, name: "Far".into() };
        },
        None,
        false,
    ));
    let plan = cs_plan::build(&backup, &target_with(T { outputs: 4, ..Default::default() }));

    assert!(!plan.bindings.as_ref().unwrap()[0].is_configured());
    assert!(plan.bindings.as_ref().unwrap()[1].is_configured());
    assert_eq!(plan.groups.as_ref().unwrap()[0].member_mask, 0b0011);
    assert!(!plan.groups.as_ref().unwrap()[1].is_configured());
    let s = &plan.skipped;
    assert!(s.iter().any(|l| l.contains("control 1") && l.contains("channel 7 is not on this device")), "{s:?}");
    assert!(s.iter().any(|l| l.contains("group 1 \"Mixed\"") && l.contains("channels 7, 8")), "{s:?}");
    assert!(s.iter().any(|l| l.contains("group 2 \"Far\"") && l.contains("none of its channels")), "{s:?}");
}

#[test]
fn a_delay_in_eight_eight_ms_restores_onto_the_log_unit() {
    let backup = cs_plan::capture(&tables(
        &target_v(19),
        |f| {
            f.b[0] = button(4, noun::OUTPUT_DELAY, action::INC, 0, 0, 0);
            f.b[0].step = w::encode_value(0.5, unit::MS);
            f.b[1] = button(5, noun::OUTPUT_DELAY, action::SET, 0, w::encode_value(20.4, unit::MS), 0);
        },
        None,
        false,
    ));
    let plan = cs_plan::build(&backup, &target_with(T { caps_version: 20, delay_unit: unit::MS_LOG, ..Default::default() }));
    let b = plan.bindings.as_ref().unwrap();

    assert!(b[0].is_configured());
    assert_eq!(b[0].step, 0);
    assert!(plan.skipped.iter().any(|l| l.contains("control 1") && l.contains("step size")), "{:?}", plan.skipped);
    assert_eq!(b[1].value, 20);
}

#[test]
fn a_unit_change_or_a_missing_noun_skips_the_control() {
    let backup = cs_plan::capture(&tables(
        &target_v(24),
        |f| {
            f.b[0] = pot(26, noun::OUTPUT_DELAY, 0, 0);
            f.b[1] = button(4, noun::INPUT_SOURCE, action::SET, 0, 2, 0);
        },
        None,
        false,
    ));
    let mut other = target_with(T { delay_unit: unit::PERCENT, ..Default::default() });
    // This target offers two input sources.
    other.nouns[noun::INPUT_SOURCE as usize].as_mut().unwrap().enum_count = 2;
    let plan = cs_plan::build(&backup, &other);

    assert!(!plan.bindings.as_ref().unwrap()[0].is_configured());
    assert!(!plan.bindings.as_ref().unwrap()[1].is_configured());
    let s = &plan.skipped;
    assert!(s.iter().any(|l| l.contains("control 1") && l.contains("different unit")), "{s:?}");
    assert!(s.iter().any(|l| l.contains("control 2") && l.contains("not offered")), "{s:?}");

    let no_noun = cs_plan::build(&backup, &target_with(T { noun_count: 40, ..Default::default() }));
    assert!(no_noun.skipped.iter().any(|l| l.contains("control 1") && l.contains("not available on this firmware")));
}

#[test]
fn aux_controls_need_their_aux_output_restored() {
    let t = target_v(24);
    let backup = cs_plan::capture(&tables(
        &t,
        |f| {
            f.b[3] = button(11, noun::AUX, action::TOGGLE, 9, 0, 0); // slot 10 is restored below
            f.b[4] = button(12, noun::AUX_LEVEL, action::INC, 9, 0, 0); // needs a dimmable one
            f.b[9] = Binding { ty: ty::AUX_OUT, gpio0: 20, gpio1: w::GPIO_UNUSED, ..Binding::cleared() };
        },
        None,
        false,
    ));
    let plan = cs_plan::build(&backup, &t);
    let b = plan.bindings.as_ref().unwrap();

    assert!(b[3].is_configured());
    assert!(!b[4].is_configured());
    assert!(plan.skipped.iter().any(|l| l.contains("control 5") && l.contains("slot 10")), "{:?}", plan.skipped);

    // Aux outputs go first, then the other containers, then the rest.
    assert_eq!(cs_plan::binding_write_order(b)[0], 9);
}

#[test]
fn only_slots_that_change_are_cleared_first() {
    let keep = pot(26, noun::MASTER_VOLUME, 0, 0);
    let current = [keep.clone(), pot(27, noun::MASTER_VOLUME, 0, 0), Binding::cleared(), pot(28, noun::MASTER_VOLUME, 0, 0)];
    let planned = [keep, pot(28, noun::MASTER_VOLUME, 0, 0), pot(27, noun::MASTER_VOLUME, 0, 0), Binding::cleared()];
    assert_eq!(cs_plan::slots_to_clear(&current, &planned), vec![1, 3]);
}

#[test]
fn display_cfg_fields_newer_than_the_target_are_left_out() {
    let backup = BackupControlSurfaces {
        display: Some(BackupCsDisplay {
            mode: Some(1),
            home_page: Some(2),
            dwell_seconds: Some(5.0),
            label_align: Some(1),
            scroll_step_ms: Some(300),
            pages: Some(Vec::new()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let v10 = cs_plan::build(&backup, &target_v(10));
    let cfg = v10.display_cfg.as_ref().unwrap();
    assert_eq!(cfg.label_align(), 0); // left
    assert_eq!(cfg.scroll_step, 0);
    assert_eq!(cfg.dwell, 50);
    assert!(v10.skipped.iter().any(|l| l.contains("alignment")), "{:?}", v10.skipped);
    assert!(v10.skipped.iter().any(|l| l.contains("scroll speed")), "{:?}", v10.skipped);

    let v24 = cs_plan::build(&backup, &target_v(24));
    let cfg = v24.display_cfg.as_ref().unwrap();
    assert_eq!(cfg.label_align(), 1); // centre
    assert_eq!(cfg.scroll_step, 30);
    assert!(v24.skipped.is_empty(), "{:?}", v24.skipped);
}

#[test]
fn read_back_matching_the_plan_reports_nothing_and_each_difference_by_name() {
    let t = target_v(24);
    let plan = cs_plan::build(&cs_plan::capture(&rich(&t)), &t);
    assert!(cs_plan::mismatches(&plan, &rich(&t)).is_empty(), "{:?}", cs_plan::mismatches(&plan, &rich(&t)));

    let after = tables(
        &t,
        |f| {
            let r = rich(&t);
            for s in 0..f.b.len() {
                f.b[s] = r.bindings[s].clone();
                f.n[s] = r.names[s].clone();
            }
            for i in 0..f.ir.len() {
                f.ir[i] = r.ir_commands.as_ref().unwrap()[i].clone();
            }
            for x in 0..f.g.len() {
                f.g[x] = r.groups.as_ref().unwrap()[x].clone();
            }
            for x in 0..f.m.len() {
                f.m[x] = r.macros.as_ref().unwrap()[x].clone();
            }
            for x in 0..f.p.len() {
                f.p[x] = r.display_pages.as_ref().unwrap()[x].clone();
            }
            f.b[0] = Binding::cleared(); // the device dropped a control
            f.n[2] = "Mute all".into(); // and holds another name
            f.g[0] = Group::cleared(); // and lost a group
        },
        None,
        false,
    );
    let differ = cs_plan::mismatches(&plan, &after);
    assert_eq!(differ.len(), 3, "{differ:?}");
    assert!(differ.iter().any(|d| *d == plan.slot_labels[0]));
    assert!(differ.iter().any(|d| d.starts_with("the name of ")));
    assert!(differ.iter().any(|d| d.starts_with("group 1 \"Subs\"")));
}

#[test]
fn a_long_name_is_planned_as_the_device_will_hold_it() {
    let t = target_v(24);
    let cs = BackupControlSurfaces {
        slots: Some(vec![BackupCsSlot { slot: 0, name: Some("x".repeat(40)), control: None }]),
        ..Default::default()
    };
    assert_eq!(cs_plan::build(&cs, &t).names.unwrap()[0].len(), 31);
}

#[test]
fn a_display_setting_the_file_leaves_out_keeps_the_devices_value() {
    let t = target_v(24);
    let current = DisplayCfg { mode: w::display_mode::CYCLE_ALL, brightness: 40, dwell: 30, ..Default::default() };
    let with_current = CsTargetInfo { current_display_cfg: Some(current.clone()), ..t };
    let cs = BackupControlSurfaces {
        display: Some(BackupCsDisplay { brightness: Some(200), ..Default::default() }),
        ..Default::default()
    };

    let cfg = cs_plan::build(&cs, &with_current).display_cfg.unwrap();
    assert_eq!(cfg.brightness, 200);
    assert_eq!(cfg.mode, w::display_mode::CYCLE_ALL);
    assert_eq!(cfg.dwell, current.dwell);
    assert_eq!(with_current.current_display_cfg.as_ref().unwrap().brightness, 40); // the device's own copy is not changed
}

#[test]
fn leaving_a_table_alone_is_told_apart() {
    let t = target_v(24);
    let full = cs_plan::build(&cs_plan::capture(&rich(&t)), &t);
    assert!(!cs_plan::leaves_tables_alone(&full, &t));

    // A backup from firmware without groups, macros or a display.
    let older = BackupControlSurfaces {
        slots: Some(vec![BackupCsSlot { slot: 0, name: Some("A".into()), control: None }]),
        ..Default::default()
    };
    assert!(cs_plan::leaves_tables_alone(&cs_plan::build(&older, &t), &t));
}

// ── Control interfaces ──────────────────────────────────────────────

#[test]
fn control_interface_writes_only_what_differs_and_can_be_sent() {
    use IfaceDecision::*;
    for (backed_up, differs, supported, can_write, expected) in [
        (false, true, true, true, None),
        (true, false, true, true, None),
        (true, true, true, true, Write),
        (true, true, false, true, Skip),
        (true, false, false, true, Skip),
        (true, true, true, false, Skip),
    ] {
        assert_eq!(
            radio_plan::decide_iface(backed_up, differs, supported, can_write, Link::Usb).0,
            expected,
            "{backed_up} {differs} {supported} {can_write}"
        );
    }
}

#[test]
fn a_hand_edited_interface_record_is_rejected() {
    let uart = UartCfg { enabled: true, tx_pin: 0, rx_pin: 1, baud: 115200, notify: false };
    assert!(BackupUart { tx_pin: Some(300), ..Default::default() }.to_cfg(Some(&uart)).is_none());
    assert!(BackupUart { baud: Some(-1), ..Default::default() }.to_cfg(Some(&uart)).is_none());
    assert!(BackupI2c { address: Some(999), ..Default::default() }.to_cfg(Some(&I2cCfg::default())).is_none());
}

#[test]
fn interfaces_are_not_written_through_a_hub_or_over_wifi() {
    // The firmware takes UART/I2C config SETs from its own USB port only.
    for (link, reason) in [(Link::Hub, "DSPi Link hub"), (Link::Wifi, "USB only")] {
        let (decision, why) = radio_plan::decide_iface(true, true, true, true, link);
        assert_eq!(decision, IfaceDecision::Skip);
        let why = why.unwrap();
        assert!(why.contains(reason), "{why}");
        assert!(why.contains("restore over USB"), "{why}");
    }
    assert_eq!(radio_plan::decide_iface(true, true, true, true, Link::Usb).0, IfaceDecision::Write);
}

#[test]
fn an_interface_field_the_file_leaves_out_keeps_the_devices_value() {
    let current = UartCfg { enabled: false, tx_pin: 4, rx_pin: 5, notify: true, baud: 9600 };
    let want = BackupUart { enabled: Some(true), baud: Some(115200), ..Default::default() }.to_cfg(Some(&current)).unwrap();
    assert!(want.enabled);
    assert_eq!(want.baud, 115200);
    assert_eq!(want.tx_pin, 4);
    assert_eq!(want.rx_pin, 5);
    assert!(want.notify);

    // Nothing to fill the gaps from: not written.
    assert!(BackupUart { enabled: Some(true), ..Default::default() }.to_cfg(None).is_none());
    assert!(BackupI2c { address: Some(0x20), ..Default::default() }.to_cfg(None).is_none());
    assert_eq!(
        BackupI2c { address: Some(0x20), ..Default::default() }
            .to_cfg(Some(&I2cCfg { sda_pin: 2, scl_pin: 3, ..Default::default() }))
            .unwrap()
            .address,
        0x20
    );
}

// ── Wireless ────────────────────────────────────────────────────────

fn radio(country: Option<&str>, join: bool, token: bool) -> WirelessTarget {
    WirelessTarget {
        radio_present: true,
        wifi_supported: true,
        wifi_enabled: Some(join),
        country: country.map(str::to_string),
        control: Some(WifiControlConfig {
            bits: 0,
            flags: if token { 0x01 } else { 0 },
            stored_port: 0,
            port_in_use: WifiControlConfig::DEFAULT_PORT,
            queued_bits: 0,
        }),
        air_play_supported: true,
        air_play_enabled: Some(false),
        bluetooth_supported: true,
        bluetooth: Some(BluetoothConfig::default()),
        auto_switch_supported: true,
    }
}

fn radio_default() -> WirelessTarget {
    radio(Some("US"), false, true)
}

fn everything() -> BackupWireless {
    BackupWireless {
        wifi_enabled: Some(true),
        country: Some("GB".into()),
        ssid: Some("Home".into()),
        control: Some(BackupWifiControl { udp: Some(true), port: Some(5000), ..Default::default() }),
        air_play_enabled: Some(true),
        bluetooth: Some(BackupBluetooth { sink: Some(true), connectable: Some(true), ..Default::default() }),
    }
}

fn build_all(b: &BackupWireless, t: &WirelessTarget, link: Link, skipped: &mut Vec<String>) -> Vec<radio_plan::WirelessWrite> {
    radio_plan::build_wireless(b, t, link, skipped, WirelessPart::All)
}

#[test]
fn over_usb_every_differing_setting_is_written_country_last() {
    let mut skipped = Vec::new();
    let writes = build_all(&everything(), &radio_default(), Link::Usb, &mut skipped);

    assert!(skipped.is_empty(), "{skipped:?}");
    use WirelessWriteKind::*;
    assert_eq!(writes.iter().map(|w| w.kind).collect::<Vec<_>>(), vec![Bluetooth, AirPlay, WifiEnabled, Control, Country]);
    assert_eq!(writes.last().unwrap().country.as_deref(), Some("GB"));
    assert_eq!(writes.iter().find(|w| w.kind == Control).unwrap().port, 5000);
}

#[test]
fn over_the_network_nothing_is_written_and_each_change_is_named() {
    for link in [Link::Wifi, Link::Hub] {
        let mut skipped = Vec::new();
        let writes = build_all(&everything(), &radio_default(), link, &mut skipped);

        assert!(writes.is_empty());
        for start in [
            "Wi-Fi \"Join This Network\" on (",
            "Wi-Fi country GB (",
            "Wi-Fi control settings (",
            "Bluetooth settings (",
            "AirPlay on (",
        ] {
            assert!(skipped.iter().any(|l| l.starts_with(start)), "{start} in {skipped:?}");
        }
        assert!(skipped.iter().all(|l| l.contains("restore over USB")), "{skipped:?}");
    }
}

#[test]
fn settings_that_already_match_are_not_written_or_reported() {
    let same = BackupWireless {
        wifi_enabled: Some(true),
        country: Some("us".into()),
        air_play_enabled: Some(false),
        ..Default::default()
    };
    for link in [Link::Usb, Link::Wifi] {
        let mut skipped = Vec::new();
        assert!(build_all(&same, &radio(Some("US"), true, true), link, &mut skipped).is_empty());
        assert!(skipped.is_empty(), "{skipped:?}");
    }
}

#[test]
fn control_is_not_switched_on_without_a_token() {
    let mut skipped = Vec::new();
    let backup = BackupWireless {
        control: Some(BackupWifiControl { udp: Some(true), ble: Some(true), ..Default::default() }),
        ..Default::default()
    };
    let writes = build_all(&backup, &radio(Some("US"), false, false), Link::Usb, &mut skipped);

    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].control_bits, WIFI_BLE_BIT);
    assert!(skipped.iter().any(|l| l.contains("no access token")), "{skipped:?}");
}

#[test]
fn a_board_without_a_radio_says_so_once_or_not_at_all() {
    let none = WirelessTarget { radio_present: false, ..Default::default() };
    let mut skipped = Vec::new();
    assert!(build_all(&everything(), &none, Link::Usb, &mut skipped).is_empty());
    assert_eq!(skipped.len(), 1);

    skipped.clear();
    let off = BackupWireless { wifi_enabled: Some(false), air_play_enabled: Some(false), ..Default::default() };
    assert!(build_all(&off, &none, Link::Usb, &mut skipped).is_empty());
    assert!(skipped.is_empty());
}

#[test]
fn auto_switch_is_dropped_where_the_firmware_lacks_it() {
    let mut skipped = Vec::new();
    let backup = BackupWireless {
        bluetooth: Some(BackupBluetooth { sink: Some(true), auto_switch: Some(true), ..Default::default() }),
        ..Default::default()
    };
    let writes = build_all(&backup, &WirelessTarget { auto_switch_supported: false, ..radio_default() }, Link::Usb, &mut skipped);

    assert_eq!(writes.len(), 1);
    let bt = writes[0].bluetooth.unwrap();
    assert!(!bt.auto_switch);
    assert!(bt.sink);
    assert!(skipped.iter().any(|l| l.contains("auto switch")), "{skipped:?}");
}

#[test]
fn the_inputs_part_writes_only_bluetooth_and_air_play_and_the_network_part_the_rest() {
    use WirelessWriteKind::*;
    let mut skipped = Vec::new();
    let inputs = radio_plan::build_wireless(&everything(), &radio_default(), Link::Usb, &mut skipped, WirelessPart::Inputs);
    assert_eq!(inputs.iter().map(|w| w.kind).collect::<Vec<_>>(), vec![Bluetooth, AirPlay]);

    let network = radio_plan::build_wireless(&everything(), &radio_default(), Link::Usb, &mut skipped, WirelessPart::Network);
    assert_eq!(network.iter().map(|w| w.kind).collect::<Vec<_>>(), vec![WifiEnabled, Control, Country]);
    assert!(skipped.is_empty(), "{skipped:?}");

    // A board without a radio is reported by the first part only.
    let none = WirelessTarget { radio_present: false, ..Default::default() };
    radio_plan::build_wireless(&everything(), &none, Link::Usb, &mut skipped, WirelessPart::Inputs);
    radio_plan::build_wireless(&everything(), &none, Link::Usb, &mut skipped, WirelessPart::Network);
    assert_eq!(skipped.len(), 1);
}

#[test]
fn a_radio_setting_the_file_leaves_out_keeps_the_devices_value() {
    let target = WirelessTarget {
        bluetooth: Some(BluetoothConfig { sink: false, discoverable: true, connectable: true, ..Default::default() }),
        control: Some(WifiControlConfig { bits: WIFI_BLE_BIT, flags: 0x01, stored_port: 6000, port_in_use: 6000, queued_bits: 0 }),
        ..radio_default()
    };
    let backup = BackupWireless {
        bluetooth: Some(BackupBluetooth { sink: Some(true), ..Default::default() }),
        control: Some(BackupWifiControl { udp: Some(true), ..Default::default() }),
        ..Default::default()
    };
    let writes = build_all(&backup, &target, Link::Usb, &mut Vec::new());

    let bt = writes.iter().find(|w| w.kind == WirelessWriteKind::Bluetooth).unwrap().bluetooth.unwrap();
    assert!(bt.sink && bt.discoverable && bt.connectable);
    let control = writes.iter().find(|w| w.kind == WirelessWriteKind::Control).unwrap();
    assert_eq!(control.control_bits, WIFI_UDP_BIT | WIFI_BLE_BIT);
    assert_eq!(control.port, 6000);

    // Partial Bluetooth and nothing read from the device: left alone, and said.
    let mut skipped = Vec::new();
    let bt_only = BackupWireless { bluetooth: Some(BackupBluetooth { sink: Some(true), ..Default::default() }), ..Default::default() };
    assert!(build_all(&bt_only, &WirelessTarget { bluetooth: None, ..radio_default() }, Link::Usb, &mut skipped).is_empty());
    assert!(skipped.iter().any(|l| l.starts_with("Bluetooth settings (")), "{skipped:?}");
}

#[test]
fn wifi_control_compares_with_a_queued_write_while_one_waits() {
    // Stored: off. Queued: UDP on. The device will hold UDP on, as the backup has it.
    let reply = [0x00, 0x01 | 0x02, 0, 0, 0, 0, WIFI_UDP_BIT, 0];
    let queued = WifiControlConfig::from_reply(&reply).unwrap();
    assert_eq!(queued.bits_to_hold(), WIFI_UDP_BIT);

    let backup = BackupWireless {
        control: Some(BackupWifiControl { udp: Some(true), port: Some(0), ..Default::default() }),
        ..Default::default()
    };
    assert!(build_all(&backup, &WirelessTarget { control: Some(queued), ..radio_default() }, Link::Usb, &mut Vec::new()).is_empty());
}

#[test]
fn the_secrets_note_names_the_network_and_no_dashes() {
    assert!(radio_plan::secrets_note(Some("Home")).contains("\"Home\""));
    assert!(!radio_plan::secrets_note(None).contains('\u{2014}'));
    assert_eq!(radio_plan::valid_country(Some(" gb ")).as_deref(), Some("GB"));
    assert_eq!(radio_plan::valid_country(Some("G1")), None);
}
