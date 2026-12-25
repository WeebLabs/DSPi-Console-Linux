//! C ABI for the Settings window: undo, and why the main outputs won't start.

use std::ffi::c_char;

use crate::outputblock::{output_refusal_message, OutputBlock};
use crate::{copy_text, with_core, with_core_const, FfiCore};

// ── Undo ──

/// An edit of `kind` (`HISTORY_*`) is about to land: note what the device
/// holds now. Edits of one kind within a second are one step.
#[no_mangle]
pub extern "C" fn dspi_history_record(core: *mut FfiCore, kind: u8) {
    with_core(core, |c| c.history_record(kind));
}

/// Drop the last steps that would change nothing (about 2 s after an edit: the
/// device refused it, or it was put back by hand).
#[no_mangle]
pub extern "C" fn dspi_history_drop_unchanged(core: *mut FfiCore) {
    with_core(core, |c| c.history_drop_unchanged());
}

/// The kind (`HISTORY_*`) the next undo puts back, -1 for none.
#[no_mangle]
pub extern "C" fn dspi_history_last(core: *const FfiCore) -> i8 {
    with_core_const(core, |c| c.history_last().map_or(-1, |k| k as i8))
}

/// Forget every step, or those that hold wiring: they belong to another
/// device or wiring owner, or what they describe was replaced.
#[no_mangle]
pub extern "C" fn dspi_history_forget(core: *mut FfiCore, wiring_only: bool) {
    with_core(core, |c| c.history_forget(wiring_only));
}

// ── The main outputs ──

/// Why the device would refuse to run `count` outputs with the switch `on`, as
/// JSON `[{slot, text, named}]` (slot -1: all of them share it). Returns the
/// length needed.
#[no_mangle]
pub extern "C" fn dspi_output_start_problems(core: *const FfiCore, on: bool, count: u8, buf: *mut c_char, len: u32) -> u32 {
    let list: Vec<_> = with_core_const(core, |c| c.output_start_problems(OutputBlock { on, count }))
        .iter()
        .map(|p| serde_json::json!({ "slot": p.slot.map_or(-1, |s| s as i32), "text": p.text, "named": p.named() }))
        .collect();
    copy_text(&serde_json::Value::from(list).to_string(), buf, len)
}

/// The message for a switch (`enabling`) or count change the device refused
/// with `status`, from a fresh claim list. Returns the length needed.
#[no_mangle]
pub extern "C" fn dspi_output_refusal_text(core: *const FfiCore, status: u8, on: bool, count: u8, enabling: bool,
                                           buf: *mut c_char, len: u32) -> u32 {
    let target = OutputBlock { on, count };
    let text = with_core_const(core, |c| output_refusal_message(status, target, enabling, &c.describe_output_refusal(target)));
    copy_text(&text, buf, len)
}

/// Why nothing plays while the main outputs are off, at the running rate; empty
/// while they are on. `silent` is false when it is only a limit to know about.
#[no_mangle]
pub extern "C" fn dspi_no_main_output_text(core: *const FfiCore, rate_hz: u32, silent: *mut bool, buf: *mut c_char, len: u32) -> u32 {
    let (text, now) = with_core_const(core, |c| c.no_main_output_notice(rate_hz)).unwrap_or_default();
    if !silent.is_null() {
        unsafe { *silent = now };
    }
    copy_text(&text, buf, len)
}
