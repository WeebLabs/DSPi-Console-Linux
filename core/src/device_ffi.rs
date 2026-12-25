//! C ABI for the settings firmware 1.1.7 beta 4 brought: tone controls,
//! channel links, saving, the output block and the input source masks.
//!
//! As everywhere in the ABI, a live control calls the plain setter on every
//! step (the GUI throttles it and emits no state change) and once more on
//! release. `bool` results say the write was sent; `u8` results are the
//! status codes named at each function.

use std::ffi::c_char;

use crate::links;
use crate::protocol::PIN_CONFIG_SUCCESS;
use crate::saving::SavingState;
use crate::types::{ChannelLink, MAX_CHANNEL_LINKS};
use crate::{copy_text, with_core, with_core_const, FfiCore};

// ── Tone and loudness ──

/// Loudness compensates the treble too, not only the bass.
#[no_mangle]
pub extern "C" fn dspi_set_loudness_treble(core: *mut FfiCore, enabled: bool) -> bool {
    with_core(core, |c| c.set_loudness_treble(enabled).is_ok())
}

#[no_mangle]
pub extern "C" fn dspi_set_tone_enabled(core: *mut FfiCore, enabled: bool) -> bool {
    with_core(core, |c| c.set_tone_enabled(enabled).is_ok())
}

/// `TONE_MODE_*`.
#[no_mangle]
pub extern "C" fn dspi_set_tone_mode(core: *mut FfiCore, mode: u8) -> bool {
    with_core(core, |c| c.set_tone_mode(mode).is_ok())
}

/// Bit k: tone runs on output k.
#[no_mangle]
pub extern "C" fn dspi_set_tone_mask(core: *mut FfiCore, mask: u16) -> bool {
    with_core(core, |c| c.set_tone_mask(mask).is_ok())
}

/// One knob (`TONE_KNOB_*`: bass, treble, tilt), clamped to -12..+12 dB.
#[no_mangle]
pub extern "C" fn dspi_set_tone_knob(core: *mut FfiCore, knob: u8, db: f32) -> bool {
    with_core(core, |c| c.set_tone_knob(knob, db).is_ok())
}

/// The tone curve the device plays with these knobs, in dB at `n` points from
/// 20 Hz to 20 kHz, evenly spaced on a log axis. Returns the level the device
/// takes off so that the loudest frequency stays at 0 dB. `sample_rate` 0: not
/// known. No device access.
#[no_mangle]
pub extern "C" fn dspi_tone_curve(mode: u8, bass_db: f32, treble_db: f32, tilt_db: f32, sample_rate: f64, out: *mut f64, n: u32) -> f64 {
    let r = crate::tone_response::ToneResponse::new(mode, bass_db, treble_db, tilt_db, sample_rate);
    if !out.is_null() && n > 1 {
        for (i, v) in unsafe { std::slice::from_raw_parts_mut(out, n as usize) }.iter_mut().enumerate() {
            *v = r.db(20.0 * 1000f64.powf(i as f64 / (n - 1) as f64));
        }
    }
    r.level_db
}

/// What a Bass value plays in Quad 34 mode: "Step 170 Hz", "Lift +3 dB to
/// Lift +6 dB". Returns the length needed.
#[no_mangle]
pub extern "C" fn dspi_tone_bass_name(value: f32, buf: *mut c_char, len: u32) -> u32 {
    copy_text(&crate::tone_response::bass_name(value), buf, len)
}

// ── Channel links ──
//
// The table is `DspState.links`; an entry with `channels` 0 is empty. Writes
// to a linked setting (`dspi_set_filter`, `_crossover`, `_input_preamp`,
// `_output_gain`, `_output_mute`, `_output_delay`) already show the other
// linked channels in the state.

/// Store the whole table (`MAX_CHANNEL_LINKS` entries). `match_link` >= 0
/// then copies channel `match_from`'s shared settings to the rest of that
/// link. False when the table is not valid or the device refused it; the
/// state then shows what the device holds.
#[no_mangle]
pub extern "C" fn dspi_set_channel_links(core: *mut FfiCore, table: *const ChannelLink, match_link: i8, match_from: u8) -> bool {
    let Some(table) = read_table(table) else { return false };
    let matching = u8::try_from(match_link).ok().map(|i| (i, match_from));
    with_core(core, |c| c.set_channel_links(&table, matching).is_ok())
}

/// The settings a new link on `channels` would start with: the usual ones
/// that no other link holds there.
#[no_mangle]
pub extern "C" fn dspi_channel_link_starting(core: *const FfiCore, channels: u16, input: bool, out: *mut ChannelLink) {
    if !out.is_null() {
        let link = with_core_const(core, |c| links::starting(&c.state.links, channels, input));
        unsafe { *out = link };
    }
}

/// `table` with `link` as entry `index`, and what it claims taken off the
/// other links; `out` may be `table`. False when the result is not one the
/// device takes.
#[no_mangle]
pub extern "C" fn dspi_channel_links_place(core: *const FfiCore, table: *const ChannelLink, link: *const ChannelLink, index: u8,
                                           out: *mut ChannelLink) -> bool {
    let Some(table) = read_table(table) else { return false };
    if link.is_null() || out.is_null() || index as usize >= MAX_CHANNEL_LINKS {
        return false;
    }
    let placed = links::placing(&table, unsafe { *link }, index as usize);
    unsafe { std::slice::from_raw_parts_mut(out, MAX_CHANNEL_LINKS) }.copy_from_slice(&placed);
    let (inputs, channels) = with_core_const(core, |c| (c.state.num_input_channels, c.state.num_channels));
    (0..MAX_CHANNEL_LINKS).all(|i| links::check(&placed, i, &placed[i], inputs, channels) == links::LinkCheck::Ok)
}

/// What `link` as entry `index` (-1 a new one) would take from the others:
/// returns the `LINK_S_*` settings, and the entries that hold them as bits
/// in `owners` (may be NULL).
#[no_mangle]
pub extern "C" fn dspi_channel_link_conflicts(table: *const ChannelLink, link: *const ChannelLink, index: i8, owners: *mut u16) -> u8 {
    let Some(table) = read_table(table) else { return 0 };
    if link.is_null() {
        return 0;
    }
    let (settings, held) = links::conflicts(&table, unsafe { &*link }, usize::try_from(index).ok());
    if !owners.is_null() {
        unsafe { *owners = held.iter().fold(0, |m, &i| m | 1 << i) };
    }
    settings
}

/// What to ask before `link` is stored as entry `index` (`moving`: taking
/// settings from other links has been agreed to).
#[no_mangle]
pub extern "C" fn dspi_channel_link_question(core: *const FfiCore, link: *const ChannelLink, index: u8, moving: bool) -> links::LinkQuestion {
    if link.is_null() || index as usize >= MAX_CHANNEL_LINKS {
        return links::LinkQuestion::default();
    }
    with_core_const(core, |c| c.state.link_question(unsafe { &*link }, index as usize, moving))
}

/// One shown PEQ band of `link` on or off, its EQ setting with it.
#[no_mangle]
pub extern "C" fn dspi_channel_link_set_band(link: *mut ChannelLink, band: u8, on: bool) {
    if !link.is_null() && (band as usize) < crate::types::BANDS_PER_CHANNEL {
        unsafe { &mut *link }.set_band(band, on);
    }
}

/// Whether the links of wire channel `ch` share PEQ band `band`: 1 yes, 0 no,
/// -1 when none of them shares an EQ.
#[no_mangle]
pub extern "C" fn dspi_channel_band_link_state(core: *const FfiCore, ch: u8, band: u8) -> i8 {
    if ch >= 16 || band as usize >= crate::types::BANDS_PER_CHANNEL {
        return -1;
    }
    with_core_const(core, |c| links::band_state(&c.state.links, ch, band).map_or(-1, |on| on as i8))
}

/// Links or separates one band on wire channel `ch`. `out` is the table to
/// store and `index` the link in it that changes. The question says what to
/// ask first: `LINK_ASK_MATCH` when the bands differ, and then `ch` is the
/// channel to match. False when `ch` has no link to do it with.
#[no_mangle]
pub extern "C" fn dspi_channel_band_link(core: *const FfiCore, ch: u8, band: u8, linked: bool, out: *mut ChannelLink,
                                         index: *mut u8, question: *mut links::LinkQuestion) -> bool {
    if ch >= 16 || band as usize >= crate::types::BANDS_PER_CHANNEL || out.is_null() || index.is_null() || question.is_null() {
        return false;
    }
    let Some((table, i, q)) = with_core_const(core, |c| c.state.band_linked(ch, band, linked)) else { return false };
    unsafe {
        std::slice::from_raw_parts_mut(out, MAX_CHANNEL_LINKS).copy_from_slice(&table);
        *index = i as u8;
        *question = q;
    }
    true
}

/// The settings (`LINK_S_*`) `link`'s channels should hold alike but do not.
#[no_mangle]
pub extern "C" fn dspi_channel_link_mismatch(core: *const FfiCore, link: *const ChannelLink) -> u8 {
    if link.is_null() {
        return 0;
    }
    with_core_const(core, |c| c.state.link_mismatch(unsafe { &*link }))
}

/// The channels linked with `ch` in any setting (bit c = wire channel c),
/// without `ch` itself.
#[no_mangle]
pub extern "C" fn dspi_channel_link_partners(core: *const FfiCore, ch: u8) -> u16 {
    with_core_const(core, |c| if ch < 16 { links::partners(&c.state.links, ch) } else { 0 })
}

/// The trim or gain of wire channel `ch` alone, leaving its partners (Alt
/// drag). False where the link holds the gain identical.
#[no_mangle]
pub extern "C" fn dspi_set_channel_gain_alone(core: *mut FfiCore, ch: u8, db: f32) -> bool {
    with_core(core, |c| c.set_channel_gain_alone(ch, db).is_ok())
}

/// The delay of one output alone.
#[no_mangle]
pub extern "C" fn dspi_set_output_delay_alone(core: *mut FfiCore, output: u8, ms: f32) -> bool {
    with_core(core, |c| c.set_output_delay_alone(output, ms).is_ok())
}

/// A drag of a slider or graph point began, or was committed. In between, the
/// values the device announces for linked partners are held back.
#[no_mangle]
pub extern "C" fn dspi_note_link_drag(core: *mut FfiCore, active: bool) {
    with_core(core, |c| c.note_link_drag(active))
}

/// Bit p: input pair p (channels 2p and 2p + 1) shares its filters and trim.
#[no_mangle]
pub extern "C" fn dspi_input_pair_links(core: *const FfiCore) -> u8 {
    with_core_const(core, |c| links::input_pair_mask(&c.state.links, c.state.num_input_channels))
}

/// Link or unlink one input pair. Linking copies the filters and the trim of
/// channel `from` to the other one (macOS `setInputPairLinked`).
#[no_mangle]
pub extern "C" fn dspi_set_input_pair_link(core: *mut FfiCore, pair: u8, linked: bool, from: u8) -> bool {
    with_core(core, |c| c.set_input_pair_link(pair, linked, from).is_ok())
}

/// Take over the pair links older Consoles kept on the computer (bit p: pair
/// p), where both channels still hold the same values. Once per device.
#[no_mangle]
pub extern "C" fn dspi_adopt_input_pair_links(core: *mut FfiCore, pairs: u8) -> bool {
    with_core(core, |c| c.adopt_input_pair_links(pairs).is_ok())
}

fn read_table(table: *const ChannelLink) -> Option<links::LinkTable> {
    if table.is_null() {
        return None;
    }
    let mut out = links::LinkTable::default();
    out.copy_from_slice(unsafe { std::slice::from_raw_parts(table, MAX_CHANNEL_LINKS) });
    Some(out)
}

// ── Saving ──

/// What the device is doing with its settings, as last heard. Every change
/// but the countdown is announced (`NOTIFY_SAVING`).
#[no_mangle]
pub extern "C" fn dspi_saving_get(core: *const FfiCore, out: *mut SavingState) {
    if !out.is_null() {
        let s = with_core_const(core, |c| *c.saving());
        unsafe { *out = s };
    }
}

/// Whether `dspi_saving_poll` is worth calling: a save is due in a known time.
#[no_mangle]
pub extern "C" fn dspi_saving_counts_down(core: *const FfiCore) -> bool {
    with_core_const(core, |c| c.saving_counts_down())
}

/// Read STORE.SAVE_STATE again (every 0.5 s while `dspi_saving_counts_down`,
/// and only while something shows the countdown). True when the snapshot changed.
#[no_mangle]
pub extern "C" fn dspi_saving_poll(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.poll_save_state())
}

/// "An automation changed X. ..." while one did, else empty. Returns the
/// length needed.
#[no_mangle]
pub extern "C" fn dspi_saving_automatic_text(core: *const FfiCore, buf: *mut c_char, len: u32) -> u32 {
    copy_text(&with_core_const(core, |c| c.automatic_changes_text()), buf, len)
}

/// "Limiter of Woofer L and output latency" for what lasts only until the
/// device restarts, else empty. Returns the length needed.
#[no_mangle]
pub extern "C" fn dspi_saving_temporary_text(core: *const FfiCore, buf: *mut c_char, len: u32) -> u32 {
    copy_text(&with_core_const(core, |c| c.temporary_subject()), buf, len)
}

/// Store the pending settings now; the audio mutes for a moment.
#[no_mangle]
pub extern "C" fn dspi_save_now(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.save_now().is_ok())
}

/// When the device stores a change: `SAVE_POLICY_DELAY` after `seconds`
/// (1..60), or `SAVE_POLICY_AT_SILENCE`.
#[no_mangle]
pub extern "C" fn dspi_set_save_policy(core: *mut FfiCore, mode: u8, seconds: u8) -> bool {
    with_core(core, |c| c.set_save_policy(mode, seconds).is_ok())
}

/// The master volume the device starts with: mode 0 the last used, 1 `db`.
#[no_mangle]
pub extern "C" fn dspi_set_startup_volume(core: *mut FfiCore, mode: u8, db: f32) -> bool {
    with_core(core, |c| c.set_startup_volume(mode, db).is_ok())
}

/// Store what a control or an automation changed until the next restart, or
/// go back to the stored settings.
#[no_mangle]
pub extern "C" fn dspi_resolve_temporary(core: *mut FfiCore, keep: bool) -> bool {
    with_core(core, |c| c.resolve_temporary(keep).is_ok())
}

/// The board's LED: 0 blink, 1 solid, 2 off.
#[no_mangle]
pub extern "C" fn dspi_set_led_mode(core: *mut FfiCore, mode: u8) -> bool {
    with_core(core, |c| c.set_led_mode(mode).is_ok())
}

/// Empty `parts` (`ERASE_*`) of the device, which restarts. USB only. False
/// when it was refused, with the `reason` ("not allowed in the current state").
#[no_mangle]
pub extern "C" fn dspi_erase_device(core: *mut FfiCore, parts: u8, reason: *mut c_char, len: u32) -> bool {
    let result = with_core(core, |c| c.erase_device(parts));
    copy_text(&result.as_ref().err().map_or("", |e| e.reason()), reason, len);
    result.is_ok()
}

// ── Output block ──

/// How many output slots run (1..slots). PIN_CONFIG_* status, 0xFF on error.
/// An accepted change is live once `dspi_fetch_output_block` says so; only
/// then are the pins of a stopped slot free.
#[no_mangle]
pub extern "C" fn dspi_set_output_slot_count(core: *mut FfiCore, count: u8) -> u8 {
    with_core(core, |c| c.set_output_slot_count(count).unwrap_or(0xFF))
}

/// The main outputs' switch (RP2350, `dspi_has_output_switch`). As above.
#[no_mangle]
pub extern "C" fn dspi_set_outputs_enabled(core: *mut FfiCore, enabled: bool) -> u8 {
    with_core(core, |c| c.set_outputs_enabled(enabled).unwrap_or(0xFF))
}

#[no_mangle]
pub extern "C" fn dspi_has_output_switch(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.has_output_switch())
}

/// Read what runs now into `output_slot_count_live` and `outputs_on_live`.
/// True once that is what was last accepted (after NOTIFY_OUTPUT_BLOCK or a
/// setter: ask again every 50 ms until then, 3 s at most).
#[no_mangle]
pub extern "C" fn dspi_fetch_output_block(core: *mut FfiCore) -> bool {
    with_core(core, |c| c.fetch_output_block().unwrap_or(false))
}

/// The last wait ran out: the state goes back to what runs.
#[no_mangle]
pub extern "C" fn dspi_give_up_output_block(core: *mut FfiCore) {
    with_core(core, |c| c.give_up_output_block())
}

// ── Input sources ──

/// Read the inputs the radio provides (`DspState.wireless_sources`, and the
/// Bluetooth flags) and the source masks.
#[no_mangle]
pub extern "C" fn dspi_fetch_wireless_sources(core: *mut FfiCore) -> bool {
    with_core(core, |c| {
        c.fetch_wireless_sources();
        let _ = c.fetch_input_sources();
        c.state.wireless_sources_supported
    })
}

/// Store one wireless input's settings (`WIRELESS_SOURCE_*`, `WIRELESS_*`
/// bits). USB only. PIN_CONFIG_SUCCESS, or the vendor status as a byte.
#[no_mangle]
pub extern "C" fn dspi_set_wireless_source(core: *mut FfiCore, source: u8, settings: u8) -> u8 {
    with_core(core, |c| match c.set_wireless_source(source, settings) {
        Ok(()) => PIN_CONFIG_SUCCESS,
        Err(e) => e.status().map_or(0xFF, |s| s as u8),
    })
}
