//! The wireless inputs of a backup: RADIO.WL_SOURCES rows and the VBAN stream
//! name (macOS `DeviceStateCapture.wirelessBlock`, `DeviceRestoreEngine.wireless`).

use crate::registry::vc;
use crate::transport::VcStatus;
use crate::types::*;
use crate::wifi::sources::{name, Row, Sources, VbanName, REPLY_LEN};

use super::devio::{Ctx, R};
use super::document::WirelessBlock;
use super::plan::RestoreReport;
use super::CoreAccess;

pub fn read<A: CoreAccess>(ctx: &Ctx<A>) -> Option<Sources> {
    if !ctx.implements(&vc::RADIO::WL_SOURCES, true) {
        return None;
    }
    Sources::decode(&ctx.read(&vc::RADIO::WL_SOURCES, 0, REPLY_LEN)?)
}

fn row(rows: &Sources, source: i64) -> Option<&Row> {
    rows.row(u8::try_from(source).ok()?).filter(|r| r.is_built())
}

/// The stream VBAN's auto switch takes, where the firmware has that input.
pub fn read_vban_name<A: CoreAccess>(ctx: &Ctx<A>, rows: &Sources) -> Option<String> {
    row(rows, WIRELESS_SOURCE_VBAN as i64)?;
    if !ctx.implements(&vc::RADIO::VBAN_NAME, true) {
        return None;
    }
    Some(VbanName::decode(&ctx.read(&vc::RADIO::VBAN_NAME, 0, VbanName::LEN as u16)?)?.in_effect)
}

pub fn block(rows: &Sources, vban_stream_name: Option<String>) -> Option<WirelessBlock> {
    let sources: Vec<(i64, i64)> = rows.rows.iter().filter(|r| r.is_built()).map(|r| (r.index as i64, r.in_effect as i64)).collect();
    if sources.is_empty() {
        return None;
    }
    let bluetooth_config = sources.iter().find(|s| s.0 == WIRELESS_SOURCE_BLUETOOTH as i64).map(|s| s.1);
    Some(WirelessBlock { bluetooth_config, sources: Some(sources), vban_stream_name })
}

fn label(source: i64) -> String {
    u8::try_from(source).map_or_else(|_| format!("Wireless source {source}"), name)
}

/// Write the block. Returns the rows to try again after the presets: turning
/// the current input off is refused, and the presets may change the input.
pub fn restore<A: CoreAccess>(ctx: &Ctx<A>, block: &WirelessBlock, report: &mut RestoreReport) -> R<Vec<(i64, i64)>> {
    let entries = block.restore_settings();
    let writable = ctx.implements(&vc::RADIO::WL_SOURCES, false);
    let Some(rows) = read(ctx).filter(|_| writable) else {
        ctx.ensure_connected()?;
        let why = if ctx.implements(&vc::RADIO::BT_AUDIO_STATUS, true) {
            "update the firmware to restore it"
        } else {
            "this device has no wireless inputs"
        };
        for (source, _) in entries.iter().filter(|e| e.1 as u8 & WIRELESS_ENABLED != 0) {
            report.skip(format!("{} input ({why})", label(*source)));
        }
        return Ok(vec![]);
    };
    if !ctx.local_usb {
        report.skip("Wireless input settings (can only be changed over USB)");
        return Ok(vec![]);
    }
    // The name first, so an auto switch the rows turn on already has its stream
    if let Some(stream) = &block.vban_stream_name {
        restore_vban_name(ctx, stream, &rows, report);
    }
    let retry = entries.into_iter().filter_map(|e| restore_row(ctx, e, &rows, false, report)).collect();
    refresh(ctx);
    Ok(retry)
}

/// The rows `restore` left, once the presets have run.
pub fn restore_rest<A: CoreAccess>(ctx: &Ctx<A>, rest: &[(i64, i64)], report: &mut RestoreReport) {
    if rest.is_empty() {
        return;
    }
    if let Some(rows) = read(ctx) {
        for e in rest {
            restore_row(ctx, *e, &rows, true, report);
        }
    }
    refresh(ctx);
}

/// The source picker, and a preset's wireless input, follow this.
fn refresh<A: CoreAccess>(ctx: &Ctx<A>) {
    ctx.a.with(|c| c.fetch_wireless_sources());
}

fn restore_vban_name<A: CoreAccess>(ctx: &Ctx<A>, stream: &str, rows: &Sources, report: &mut RestoreReport) {
    let cmd = &vc::RADIO::VBAN_NAME;
    if row(rows, WIRELESS_SOURCE_VBAN as i64).is_none() || !ctx.implements(cmd, false) {
        if !stream.is_empty() {
            report.skip("VBAN stream name (not in this firmware)");
        }
        return;
    }
    match ctx.set(cmd, 0, &VbanName::payload(stream)) {
        VcStatus::Ok => report.restored("VBAN stream name"),
        s => report.skip(format!("VBAN stream name ({})", s.reason())),
    }
}

/// One row, after dropping the bits this device's row does not take. Some: the
/// device refused it for now.
fn restore_row<A: CoreAccess>(
    ctx: &Ctx<A>, (source, settings): (i64, i64), rows: &Sources, last_try: bool, report: &mut RestoreReport,
) -> Option<(i64, i64)> {
    let label = label(source);
    let wanted = settings as u8;
    let Some(row) = row(rows, source) else {
        if wanted & WIRELESS_ENABLED != 0 {
            report.skip(format!("{label} input (not in this firmware)"));
        }
        return None;
    };
    let mut writable = WIRELESS_ENABLED;
    if row.has_auto_switch() {
        writable |= WIRELESS_AUTO_SWITCH;
    }
    if row.has_scan_modes() {
        writable |= WIRELESS_DISCOVERABLE | WIRELESS_CONNECTABLE;
    }
    if wanted & !writable & WIRELESS_AUTO_SWITCH != 0 {
        report.skip(format!("{label} auto switch (not supported by this firmware)"));
    }
    if wanted & !writable & !WIRELESS_AUTO_SWITCH != 0 {
        report.skip(format!("{label} settings this firmware does not know were left out"));
    }
    match ctx.set(&vc::RADIO::WL_SOURCES, 0, &[source as u8, wanted & writable]) {
        VcStatus::Ok => report.restored(format!("{label} input")),
        VcStatus::VcState if !last_try => return Some((source, (wanted & writable) as i64)),
        s => report.skip(format!("{label} input settings ({})", s.reason())),
    }
    None
}
