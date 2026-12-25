//! What of a backup's control surfaces a device takes (macOS
//! `DeviceBackupTests`, "Control-surface filtering" onwards).

use super::cs_plan::{build, is_empty, is_readable, CsCaps, CHANNEL_MASK_CAPS};
use super::document::*;
use crate::cs::automation::{Term, Trigger};
use crate::cs::catalog::{noun, KIND_CONTINUOUS, KIND_ENUM};
use crate::cs::{target, ty, Binding, DisplayPage, IrCommand, Macro, MacroStep, NounDesc, AUTOMATION_CAPS};

const BUTTON: u8 = 1;
const GROUP: u8 = 0x20;
const REQUIRE_ALL: u8 = 0x80;
const MATCH_ABS: u8 = 0x40;
const WRAP: u8 = 0x01;
const REPEAT: u8 = 0x02;
const SET: u8 = 5;

fn caps(types: usize, nouns: usize) -> CsCaps {
    CsCaps {
        caps_version: CHANNEL_MASK_CAPS as u8,
        max_bindings: 16,
        type_actions: vec![0x0FFF; types],
        nouns: vec![NounDesc { actions: 0x0FFF, dflags: 1 << 1, max: 1, ..Default::default() }; nouns],
        max_ir: 16,
        max_macros: 8,
        max_steps: 8,
        display_pages: 16,
        inputs: 8,
        outputs: 8,
    }
}

/// One noun per target kind, at the same index as the device's own.
pub fn targeted_caps(inputs: usize, outputs: usize) -> CsCaps {
    let mut c = CsCaps { inputs, outputs, ..caps(11, 107) };
    for (n, kind, count) in [
        (noun::PREAMP, target::INPUT_CH, inputs), (noun::OUTPUT_GAIN, target::OUTPUT_CH, outputs),
        (noun::OUTPUT_MUTE, target::OUTPUT_CH, outputs), (noun::LEVEL, target::DSP_CH, inputs + outputs),
        (noun::FILTER_FREQ, target::DSP_BAND, inputs + outputs), (noun::AUX, target::AUX, 16),
    ] {
        c.nouns[n as usize].target_kind = kind;
        c.nouns[n as usize].target_count = count as u8;
    }
    c
}

fn new_block() -> ControlSurfacesBlock {
    ControlSurfacesBlock { caps_version: CHANNEL_MASK_CAPS, ..Default::default() }
}

fn old_block(groups: Vec<String>) -> ControlSurfacesBlock {
    ControlSurfacesBlock { caps_version: 26, groups: Some(groups), ..Default::default() }
}

fn button(noun: u8) -> Binding {
    Binding { kind: BUTTON, noun, action: 1, gpio: [5, 0xFF], ..Default::default() }
}

fn hexes(b: &[Binding]) -> Vec<String> {
    b.iter().map(|b| hex(&b.encode())).collect()
}

/// The 40-byte group: kind, three reserved, u32 mask, 32-byte name.
fn old_group(kind: u8, mask: u32, name: &str) -> String {
    let mut d = [0u8; 40];
    d[0] = kind;
    d[4..8].copy_from_slice(&mask.to_le_bytes());
    d[8..8 + name.len()].copy_from_slice(name.as_bytes());
    hex(&d)
}

/// The old binding, byte for byte: event 6, target 7, index 8, bright 9,
/// value 10, step 12, range 14 and 16, delays 18 and 20, extras 22.
fn old_binding(noun: u8, flags: u8, target: u8, index: u8) -> String {
    hex(&[BUTTON, noun, 1, flags, 5, 0xFF, 2, target, index, 0,
          0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B, 0x1C, 0, 0])
}

fn has(skipped: &[String], parts: &[&str]) -> bool {
    skipped.iter().any(|s| parts.iter().all(|p| s.contains(p)))
}

const NOTHING: Vec<String> = vec![];

#[test]
fn everything_fits_an_equal_device() {
    let block = ControlSurfacesBlock { bindings: hexes(&[button(1), Binding { action: 8, kind: 5, ..button(1) }]), ..new_block() };
    let plan = build(&block, &caps(11, 107), None);
    assert_eq!(plan.skipped, NOTHING);
    assert_eq!(plan.config.bindings.len(), 16);
    assert_eq!(plan.config.bindings.iter().filter(|b| b.kind != 0).count(), 2);
}

#[test]
fn smaller_caps_drop_what_does_not_fit() {
    let mut slots = vec![Binding::default(); 16];
    slots[0] = button(50); // noun past a 40-noun table
    slots[1] = Binding { kind: ty::AUX_OUT, ..button(0) }; // type past 8 types
    slots[2] = button(1);
    slots[12] = button(1); // slot past 8 bindings
    let ir = IrCommand { protocol: 1, noun: 1, action: 4, ..Default::default() };
    let block = ControlSurfacesBlock { bindings: hexes(&slots), ir_commands: vec![hex(&ir.encode()); 16], ..new_block() };
    let small = CsCaps { max_bindings: 8, max_ir: 8, max_macros: 0, ..caps(8, 40) };
    let plan = build(&block, &small, None);
    let kinds: Vec<u8> = plan.config.bindings.iter().map(|b| b.kind).collect();
    assert_eq!(kinds, [0, 0, BUTTON, 0, 0, 0, 0, 0]);
    assert!(plan.config.ir.len() == 8 && plan.config.ir.iter().all(|c| c.protocol == 1));
    for parts in [&["slot 1 ", "function"][..], &["slot 2 ", "component type"], &["slot 13"], &["IR remote command 9"]] {
        assert!(has(&plan.skipped, parts), "{parts:?}: {:?}", plan.skipped);
    }
}

// ── Backups from before caps 27 ─────────────────────────────────────

#[test]
fn old_binding_fields_move_to_their_new_places() {
    let block = ControlSurfacesBlock { bindings: vec![old_binding(noun::OUTPUT_GAIN, WRAP, 3, 0)], ..old_block(vec![]) };
    let plan = build(&block, &targeted_caps(8, 8), None);
    assert_eq!(plan.skipped, NOTHING);
    assert_eq!(plan.config.bindings[0], Binding {
        kind: BUTTON, noun: noun::OUTPUT_GAIN, action: 1, flags: WRAP, gpio: [5, 0xFF], targets: 1 << 3, event: 2,
        value: 0x1211, step: 0x1413, range_min: 0x1615, range_max: 0x1817, on_delay: 0x1A19, off_delay: 0x1C1B,
        ..Default::default()
    });
}

/// Every row of the migration table, through a binding.
#[test]
fn old_targets_convert() {
    let groups = vec![old_group(target::OUTPUT_CH, 0b1010, "Subs"), old_group(target::INPUT_CH, 0b11, "USB"),
                      old_group(target::DSP_CH, 0x0301, "Mixed"), old_group(target::OUTPUT_CH, 0, ""), old_group(0, 0, "")];
    let g = GROUP;
    let cases: [(&str, u8, u8, u8, u8, Option<u16>); 15] = [
        ("untargeted", noun::MASTER_VOLUME, 0, 0, 0, Some(0)),
        ("single input", noun::PREAMP, 0, 7, 0, Some(1 << 7)),
        ("single output", noun::OUTPUT_GAIN, 0, 1, 0, Some(1 << 1)),
        ("single DSP channel", noun::LEVEL, 0, 15, 0, Some(1 << 15)),
        ("single band", noun::FILTER_FREQ, 0, 9, 20, Some(1 << 9)),
        ("aux slot", noun::AUX, 0, 4, 0, Some(1 << 4)),
        ("output group", noun::OUTPUT_GAIN, g, 0, 0, Some(0b1010)),
        ("input group", noun::PREAMP, g, 1, 0, Some(0b11)),
        ("DSP group", noun::LEVEL, g, 2, 0, Some(0x0301)),
        ("DSP group on a band", noun::FILTER_FREQ, g, 2, 3, Some(0x0301)),
        ("crossover band keeps its outputs", noun::FILTER_FREQ, g, 2, 20, Some(0x0300)),
        ("wrong kind of group", noun::OUTPUT_GAIN, g, 1, 0, None),
        ("empty group", noun::OUTPUT_GAIN, g, 3, 0, None),
        ("unset group", noun::OUTPUT_GAIN, g, 4, 0, None),
        ("missing group", noun::OUTPUT_GAIN, g, 7, 0, None),
    ];
    for (label, noun, flags, target, index, expected) in cases {
        let block = ControlSurfacesBlock { bindings: vec![old_binding(noun, flags, target, index)], ..old_block(groups.clone()) };
        let plan = build(&block, &targeted_caps(8, 8), None);
        let b = plan.config.bindings[0];
        assert_eq!((b.kind != 0, b.targets, b.flags & g), (expected.is_some(), expected.unwrap_or(0), 0), "{label}");
        let clean = expected.is_some() && label != "crossover band keeps its outputs";
        assert_eq!(plan.skipped.is_empty(), clean, "{label}: {:?}", plan.skipped);
    }
}

/// Containers have noun and target zero, which must not become channel 1.
#[test]
fn old_containers_keep_no_targets() {
    let mut c = targeted_caps(8, 8);
    c.nouns[0].target_kind = target::OUTPUT_CH;
    c.nouns[0].target_count = 8;
    for kind in [ty::IR, ty::DISPLAY, ty::AUX_OUT, ty::AUX_PWM] {
        let record = [kind, 0, 0, 0, 6, 0xFF, 0, 0, 3, 80, 0, 50, 0, 0, 0, 0, 0, 0, 5, 0, 20, 0, 2, 0];
        let block = ControlSurfacesBlock { bindings: vec![hex(&record)], ..old_block(vec![]) };
        let b = build(&block, &c, None).config.bindings[0];
        let extras = if kind == ty::AUX_OUT || kind == ty::AUX_PWM { 2 } else { 0 };
        assert_eq!((b.kind, b.targets, b.index, b.base_bright), (kind, 0, 3, 80));
        assert_eq!((b.value, b.on_delay, b.off_delay, b.extras), (12800, 5, 20, extras));
    }
}

#[test]
fn old_ir_commands_macros_and_pages_convert() {
    let (gain, freq) = (noun::OUTPUT_GAIN, noun::FILTER_FREQ);
    let mut m = [0u8; 132];
    m[..5].copy_from_slice(b"Night");
    m[32] = 2;
    m[36..48].copy_from_slice(&[gain, SET, GROUP, 0, 0, 0, 1, 0, 2, 0, 150, 0]);
    m[48..60].copy_from_slice(&[freq, SET, 0, 9, 21, 0, 80, 0, 0, 0, 0, 0]);
    let block = ControlSurfacesBlock {
        ir_commands: vec![hex(&[gain, 2, GROUP | REPEAT, 0, 0, 1, 7, 0, 0, 1, 0, 0, 0xD, 0xC, 0xB, 0xA])],
        macros: vec![hex(&m)],
        display_pages: vec![hex(&[gain, 0, 0, 1 | 2 | 8]),  // named group
                            hex(&[gain, 1, 0, 1 | 2]),      // unnamed group
                            hex(&[freq, 9, 4, 1 | 4]),      // one channel, a band
                            hex(&[noun::MASTER_VOLUME, 0, 0, 1])],
        ..old_block(vec![old_group(target::OUTPUT_CH, 0b11, "Fronts"), old_group(target::OUTPUT_CH, 0b100, "")])
    };
    let plan = build(&block, &targeted_caps(8, 8), None);
    assert_eq!(plan.skipped, NOTHING);
    let c = plan.config;
    assert_eq!(c.ir[0], IrCommand { noun: gain, action: 2, flags: REPEAT, targets: 0b11, value: 7, step: 256, protocol: 1,
                                    code: 0x0A0B_0C0D, ..Default::default() });
    assert_eq!(c.macros[0], Macro { name: "Night".into(), steps: vec![
        MacroStep { noun: gain, action: SET, targets: 0b11, value: 1, step: 2, pre_delay: 150, ..Default::default() },
        MacroStep { noun: freq, action: SET, index: 21, targets: 1 << 9, value: 80, ..Default::default() },
    ] });
    let page = |noun, index, targets, flags, label: &str| DisplayPage { noun, index, targets, flags, label: label.into() };
    assert_eq!(c.pages[..4], [page(gain, 0, 0b11, 1 | 8, "Fronts Gain"), page(gain, 0, 0b100, 1, ""),
                              page(freq, 4, 1 << 9, 1 | 4, ""), page(noun::MASTER_VOLUME, 0, 0, 1, "")]);
}

#[test]
fn a_label_made_from_a_long_group_name_is_cut() {
    let block = ControlSurfacesBlock {
        display_pages: vec![hex(&[noun::OUTPUT_GAIN, 0, 0, 3])],
        ..old_block(vec![old_group(target::OUTPUT_CH, 0b11, "Living Room Fronts")])
    };
    assert_eq!(build(&block, &targeted_caps(8, 8), None).config.pages[0].label, "Living Room Fronts");
}

/// An RP2350 backup on an RP2040: missing channels go and are reported, and
/// DSP channels move because outputs start after two inputs, not eight.
#[test]
fn channels_the_device_lacks_are_dropped_and_reported() {
    let block = ControlSurfacesBlock {
        bindings: vec![old_binding(noun::OUTPUT_GAIN, GROUP, 0, 0), old_binding(noun::PREAMP, 0, 5, 0),
                       old_binding(noun::LEVEL, 0, 9, 0), old_binding(noun::LEVEL, 0, 3, 0)],
        ..old_block(vec![old_group(target::OUTPUT_CH, 0b1001_0010, "")])
    };
    let plan = build(&block, &targeted_caps(2, 4), Some(8));
    let b = &plan.config.bindings;
    assert_eq!((b[0].targets, b[1].kind, b[2].targets, b[3].kind), (0b10, 0, 1 << 3, 0), "Out 2 follows the two inputs");
    assert!(has(&plan.skipped, &["slot 1 ", "Out 5, Out 8"]) || has(&plan.skipped, &["slot 1:", "Out 5, Out 8"]), "{:?}", plan.skipped);
    assert!(has(&plan.skipped, &["slot 2", "In 6"]), "{:?}", plan.skipped);
    assert_eq!((input_count(Some("RP2350")), input_count(Some("RP2040")), input_count(None)), (Some(8), Some(2), None));
}

// ── Backups at caps 27 ──────────────────────────────────────────────

#[test]
fn new_records_restore_losslessly() {
    let gain = noun::OUTPUT_GAIN;
    let pot = Binding { kind: ty::POT, noun: gain, action: 0, flags: MATCH_ABS, gpio: [26, 0xFF], targets: 0b1011,
                        range_min: -5120, ..Default::default() };
    let ir = IrCommand { noun: gain, action: 2, flags: REPEAT, targets: 0b110, step: 256, protocol: 1, code: 0xE718_FF00, ..Default::default() };
    let step = MacroStep { noun: gain, action: SET, targets: 0xFF, value: -256, pre_delay: 9, ..Default::default() };
    let night = Macro { name: "Night".into(), steps: vec![step] };
    let page = DisplayPage { noun: gain, targets: 0b11, flags: 1 | 8, label: "Fronts".into(), ..Default::default() };
    let block = ControlSurfacesBlock {
        bindings: hexes(&[pot]),
        ir_commands: vec![hex(&ir.encode())],
        macros: vec![hex(&night.encode())],
        display_pages: vec![hex(&page.encode())],
        ..new_block()
    };
    let plan = build(&block, &targeted_caps(8, 8), None);
    assert_eq!(plan.skipped, NOTHING);
    let c = plan.config;
    assert_eq!((c.bindings[0], c.ir[0], &c.macros[0], &c.pages[0]), (pot, ir, &night, &page));
    assert!(!is_empty(&block) && is_empty(&new_block()));
}

/// A flag that needs two channels goes when only one of them exists here.
#[test]
fn multi_channel_flags_go_with_one_channel_left() {
    let pot = Binding { kind: ty::POT, noun: noun::OUTPUT_GAIN, flags: MATCH_ABS, targets: 0b1000_0001, ..Default::default() };
    let block = ControlSurfacesBlock { bindings: hexes(&[pot]), ..new_block() };
    let b = build(&block, &targeted_caps(2, 4), None).config.bindings[0];
    assert_eq!((b.targets, b.flags), (1, 0));
}

#[test]
fn a_record_with_no_channels_is_skipped_with_a_reason() {
    let block = ControlSurfacesBlock { bindings: hexes(&[button(noun::OUTPUT_GAIN)]), ..new_block() };
    let plan = build(&block, &targeted_caps(8, 8), None);
    assert_eq!(plan.config.bindings[0].kind, 0);
    assert!(has(&plan.skipped, &["no channels selected"]), "{:?}", plan.skipped);
}

/// Caps 27 with a group list is the discarded format: old record layouts
/// under the new version number. It must be refused, never read.
#[test]
fn the_discarded_group_format_is_refused() {
    let block = ControlSurfacesBlock {
        groups: Some(vec!["00".repeat(36); 8]),
        bindings: vec![old_binding(noun::OUTPUT_GAIN, 0, 3, 0)],
        ..new_block()
    };
    assert!(!is_readable(&block));
    let plan = build(&block, &targeted_caps(8, 8), None);
    assert!(plan.config.bindings.is_empty() && !plan.skipped.is_empty());
}

#[test]
fn older_firmware_gets_no_records() {
    let block = ControlSurfacesBlock { bindings: hexes(&[button(1)]), ..new_block() };
    let plan = build(&block, &CsCaps { caps_version: 26, ..caps(11, 107) }, None);
    assert!(plan.config.bindings.is_empty() && !plan.skipped.is_empty());
}

#[test]
fn automations_are_cut_to_the_devices_limits() {
    let steps = (0..8).map(|i| MacroStep { noun: 1, action: 4, value: i, ..Default::default() }).collect();
    let long = hex(&Macro { name: "Long".into(), steps }.encode());
    let block = ControlSurfacesBlock { macros: vec![long.clone(), long], ..new_block() };
    let plan = build(&block, &CsCaps { max_macros: 1, max_steps: 4, ..caps(11, 107) }, None);
    assert_eq!((plan.config.macros.len(), plan.config.macros[0].steps.len()), (1, 4));
    assert!(has(&plan.skipped, &["Automation 2"]), "{:?}", plan.skipped);
}

// ── What starts an automation ───────────────────────────────────────

/// Mute as a switch, output level as a 16-channel level, S/PDIF format as a
/// four-way choice.
fn automation_caps(inputs: usize, outputs: usize) -> CsCaps {
    let mut c = CsCaps { caps_version: AUTOMATION_CAPS, inputs, outputs, ..caps(11, 111) };
    let level = &mut c.nouns[noun::LEVEL as usize];
    (level.kind, level.min, level.max) = (KIND_CONTINUOUS, -60 * 256, 0);
    (level.target_kind, level.target_count) = (target::DSP_CH, (inputs + outputs) as u8);
    let format = &mut c.nouns[noun::SPDIF_FORMAT as usize];
    (format.kind, format.enum_count) = (KIND_ENUM, 4);
    c
}

fn trigger(level: u16, format: i16) -> Trigger {
    let mut t = Trigger { flags: 1, ..Default::default() };
    t.events[0] = Term { noun: noun::SPDIF_FORMAT, op: 1, value: format, ..Default::default() };
    t.conditions[0] = Term { noun: noun::LEVEL, op: 4, flags: REQUIRE_ALL, targets: level, value: -40 * 256, ..Default::default() };
    t
}

fn with_triggers(t: &[Trigger]) -> ControlSurfacesBlock {
    ControlSurfacesBlock { automations: t.iter().map(|t| hex(&t.encode())).collect(), ..new_block() }
}

#[test]
fn triggers_survive_the_file_and_restore_losslessly() {
    let block = ControlSurfacesBlock {
        caps_version: AUTOMATION_CAPS as i64,
        automations_armed: Some(false),
        ..with_triggers(&[Trigger::default(), trigger(0x0300, 2)])
    };
    let doc = BackupDocument { schema: SCHEMA, control_surfaces: Some(block), ..Default::default() };
    let back = deserialize(&serialize(&doc)).unwrap().control_surfaces.unwrap();
    assert_eq!(back.automations_armed, Some(false));
    let plan = build(&back, &automation_caps(8, 8), None);
    assert_eq!(plan.skipped, NOTHING);
    assert_eq!(plan.config.triggers.len(), 8);
    assert_eq!(plan.config.triggers[..2], [Trigger::default(), trigger(0x0300, 2)]);
}

/// Output channels move with the input count, and "every channel" goes with
/// the second one.
#[test]
fn a_triggers_channels_follow_the_device() {
    let plan = build(&with_triggers(&[trigger(0x8100, 2)]), &automation_caps(2, 4), Some(8));
    let t = plan.config.triggers[0].conditions[0];
    assert_eq!((t.targets, t.flags), (1 << 2, 0));
    assert!(has(&plan.skipped, &["Out 8"]), "{:?}", plan.skipped);
}

#[test]
fn a_trigger_that_does_not_fit_is_left_out_whole() {
    for bad in [trigger(0, 2), trigger(0x0300, 4)] {
        let plan = build(&with_triggers(&[bad]), &automation_caps(8, 8), None);
        assert_eq!(plan.config.triggers[0], Trigger::default());
        assert_eq!(plan.skipped.len(), 1, "{:?}", plan.skipped);
    }
    let mut no_format = automation_caps(8, 8);
    no_format.nouns[noun::SPDIF_FORMAT as usize].actions = 0;
    assert_eq!(build(&with_triggers(&[trigger(0x0300, 2)]), &no_format, None).config.triggers[0], Trigger::default());
}

#[test]
fn triggers_and_older_firmware_or_files() {
    let old = CsCaps { caps_version: CHANNEL_MASK_CAPS as u8, ..automation_caps(8, 8) };
    let plan = build(&with_triggers(&[trigger(0x0300, 2)]), &old, None);
    assert!(plan.config.triggers.is_empty());
    assert_eq!(plan.skipped.len(), 1);
    // A file from before automations clears what the device has
    let cleared = build(&new_block(), &automation_caps(8, 8), None);
    assert_eq!((cleared.config.triggers, cleared.skipped), (vec![Trigger::default(); 8], NOTHING));
}

#[test]
fn a_device_without_displays_skips_the_display() {
    let page = DisplayPage { flags: 1, ..Default::default() };
    let block = ControlSurfacesBlock {
        bindings: hexes(&[Binding { kind: ty::DISPLAY, ..Default::default() }]),
        display_config: Some("00".repeat(12)),
        display_pages: vec![hex(&page.encode())],
        ..new_block()
    };
    let plan = build(&block, &CsCaps { display_pages: 0, ..caps(8, 107) }, None);
    assert_eq!(plan.config.bindings[0].kind, 0);
    assert!(plan.config.display.is_none() && plan.config.pages.is_empty());
    assert!(has(&plan.skipped, &["display"]), "{:?}", plan.skipped);
}
