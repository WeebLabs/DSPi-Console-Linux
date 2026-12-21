//! The device backup's Control Surfaces, control interface and wireless
//! sections (the Windows Console's `DeviceBackupService.Sections.cs`). The
//! decisions that need no device are in `cs_plan` and `radio_plan`.
//!
//! Capture only reads. Control Surfaces are read as the device runs them,
//! which is the saved config unless it has unsaved changes: no command reads
//! the stored config without a revert that would throw those away, so the
//! backup keeps the unsaved ones and says so (`hadUnsavedChanges`), and a
//! restore writes and saves them.
//!
//! Restore order: Bluetooth and AirPlay before any preset (a preset's input
//! may be one of them). Then, last, Control Surfaces slots that will change
//! are cleared, so their pins are free; then the control interfaces, which
//! may take those pins or give up ones a control needs; then the rest of
//! Control Surfaces, a strict read-back, and one CS.SAVE; then the rest of
//! the radio.

use std::thread;
use std::time::{Duration, Instant};

use crate::registry::{vc, VendorCommand};
use crate::transport::VcStatus;
use crate::types::{I2cConfig, UartConfig};

use super::cs_plan::{self, CsDeviceTables, CsTargetInfo};
use super::cs_wire::{self as w, aux_extras, status as cs_status, Binding, CapsHeader, DisplayCfg, DisplayCfgRead,
                     DisplayPage, Group, IrCommand, Macro, MacroStep, NounDesc, StatusPacket};
use super::devio::{Ctx, Stop, R};
use super::document::*;
use super::plan::{RestoreOptions, RestoreReport};
use super::radio_plan::{self, BluetoothConfig, IfaceDecision, Link, WifiControlConfig, WirelessPart, WirelessTarget,
                        WirelessWrite, WirelessWriteKind};
use super::CoreAccess;

const PIN_CONFIG_SUCCESS: u8 = 0;
/// `MainViewModel.CsAuxLevelMaxQ8`: 100 % in 8.8.
const CS_AUX_LEVEL_MAX_Q8: i32 = 25600;
const RADIO_WRITE_TIMEOUT: Duration = Duration::from_secs(8);

fn fail_unless_gone<A: CoreAccess>(ctx: &Ctx<A>, report: &mut RestoreReport, line: impl Into<String>) -> R<()> {
    ctx.ensure_connected()?;
    report.fail(line);
    Ok(())
}

/// How the app reaches the board: its own USB port, a DSPi Link hub, or the
/// board's Wi-Fi control service (Windows `DeviceBackupService.LinkOf`).
pub fn link_of<A: CoreAccess>(ctx: &Ctx<A>) -> Link {
    ctx.link
}

// ── Capture ─────────────────────────────────────────────────────────

pub fn capture_sections<A: CoreAccess>(ctx: &mut Ctx<A>, doc: &mut BackupDocument) -> R<()> {
    ctx.check()?;
    doc.control_surfaces = read_cs_tables(ctx)?.map(|t| cs_plan::capture(&t));
    ctx.check()?;
    ctx.keep_lock()?;
    doc.control_interfaces = capture_control_interfaces(ctx);
    ctx.check()?;
    doc.wireless = capture_wireless(ctx);
    ctx.keep_lock()?;
    Ok(())
}

fn read_caps<A: CoreAccess>(ctx: &Ctx<A>) -> Option<CapsHeader> {
    ctx.read(&vc::CS::CAPS, 0, 64).and_then(|d| CapsHeader::from_bytes(&d)).filter(CapsHeader::is_valid)
}

/// A read that must answer: tried twice, then the run stops.
fn require<A: CoreAccess, T>(ctx: &Ctx<A>, read: impl Fn() -> Option<T>, what: &str) -> R<T> {
    if let Some(v) = read() {
        return Ok(v);
    }
    if let Some(v) = read() {
        return Ok(v);
    }
    Err(Stop::Io(if ctx.connected() {
        format!("The device's Control Surfaces settings could not be read ({what}).")
    } else {
        "The device disconnected.".into()
    }))
}

fn read_binding<A: CoreAccess>(ctx: &Ctx<A>, s: usize) -> Option<Binding> {
    ctx.read(&vc::CS::BINDING, (s & 0xFF) as u16, Binding::WIRE_SIZE as u16).and_then(|d| Binding::from_bytes(&d))
}

/// A slot's name, None when the read failed ("" is also an unnamed slot).
fn read_cs_name<A: CoreAccess>(ctx: &Ctx<A>, s: usize) -> Option<String> {
    let d = ctx.read(&vc::CS::SLOT_NAME, (s & 0xFF) as u16, w::NAME_LEN as u16)?;
    let len = d.iter().position(|&b| b == 0).unwrap_or(d.len());
    Some(String::from_utf8_lossy(&d[..len]).into_owned())
}

fn read_ir<A: CoreAccess>(ctx: &Ctx<A>, i: usize) -> Option<IrCommand> {
    ctx.read(&vc::CS::IR_CMD, (i & 0xFF) as u16, 16).and_then(|d| IrCommand::from_bytes(&d))
}

fn read_group<A: CoreAccess>(ctx: &Ctx<A>, g: usize) -> Option<Group> {
    ctx.read(&vc::CS::GROUP, (g & 0xFF) as u16, 40).and_then(|d| Group::from_bytes(&d))
}

fn read_macro<A: CoreAccess>(ctx: &Ctx<A>, m: usize) -> Option<Macro> {
    ctx.read(&vc::CS::MACRO, (m & 0xFF) as u16, Macro::WIRE_SIZE as u16).and_then(|d| Macro::from_bytes(&d))
}

/// The display config with the device's own page and model limits: CS.DISPLAY_CAPS then CS.DISPLAY_CONFIG.
fn read_display_cfg<A: CoreAccess>(ctx: &Ctx<A>) -> Option<DisplayCfgRead> {
    let caps = ctx.read(&vc::CS::DISPLAY_CAPS, 0, 4).filter(|c| c.len() >= 4)?;
    let cfg = ctx.read(&vc::CS::DISPLAY_CONFIG, 0, (DisplayCfg::GET_WIRE_SIZE - 4) as u16)?;
    let mut all = caps[..4].to_vec();
    all.extend_from_slice(&cfg);
    DisplayCfgRead::from_bytes(&all)
}

fn read_page<A: CoreAccess>(ctx: &Ctx<A>, p: usize) -> Option<DisplayPage> {
    ctx.read(&vc::CS::DISPLAY_PAGE, (p & 0xFF) as u16, 4).and_then(|d| DisplayPage::from_bytes(&d))
}

fn read_status<A: CoreAccess>(ctx: &Ctx<A>) -> Option<StatusPacket> {
    ctx.read(&vc::CS::STATUS, 0, 41).and_then(|d| StatusPacket::from_bytes(&d))
}

/// Every Control Surfaces table, read straight from the device. None when
/// the firmware has no Control Surfaces. A table the firmware has but that
/// will not read stops the run: a restore clears what a backup lacks, so a
/// gap here would become a cleared slot there.
pub fn read_cs_tables<A: CoreAccess>(ctx: &Ctx<A>) -> R<Option<CsDeviceTables>> {
    let Some(caps) = read_caps(ctx) else { return Ok(None) };
    let mut nouns = Vec::with_capacity(caps.noun_count as usize);
    for n in 0..caps.noun_count as usize {
        let d = require(
            ctx,
            || ctx.read(&vc::CS::NOUN_DESC, (n & 0xFF) as u16, 12).and_then(|d| NounDesc::from_bytes(&d)),
            "a parameter description",
        )?;
        nouns.push(Some(d));
    }
    let slots = (caps.max_bindings as usize).min(w::MAX_BINDINGS);
    let mut bindings = Vec::with_capacity(slots);
    let mut names = Vec::with_capacity(slots);
    for s in 0..slots {
        bindings.push(require(ctx, || read_binding(ctx, s), "a control")?);
        names.push(require(ctx, || read_cs_name(ctx, s), "a control's name")?);
    }
    let mut ir_commands = None;
    if caps.max_ir_commands > 0 && caps.type_count > w::ty::IR {
        let n = (caps.max_ir_commands as usize).min(w::MAX_IR_COMMANDS);
        let mut ir = Vec::with_capacity(n);
        for i in 0..n {
            ir.push(require(ctx, || read_ir(ctx, i), "a remote button")?);
        }
        ir_commands = Some(ir);
    }
    let (mut groups, mut macros) = (None, None);
    if caps.has_groups_and_macros() {
        let mut g = Vec::new();
        for i in 0..(caps.max_groups as usize).min(w::MAX_GROUPS) {
            g.push(require(ctx, || read_group(ctx, i), "a target group")?);
        }
        let mut m = Vec::new();
        for i in 0..(caps.max_macros as usize).min(w::MAX_MACROS) {
            m.push(require(ctx, || read_macro(ctx, i), "a macro")?);
        }
        groups = Some(g);
        macros = Some(m);
    }
    let (mut display_cfg, mut display_pages) = (None, None);
    if caps.has_display() {
        let read = require(ctx, || read_display_cfg(ctx), "the display settings")?;
        let count = if read.max_pages > 0 { (read.max_pages as usize).min(w::MAX_DISPLAY_PAGES) } else { w::MAX_DISPLAY_PAGES };
        let mut pages = Vec::with_capacity(count);
        for p in 0..count {
            pages.push(require(ctx, || read_page(ctx, p), "a display page")?);
        }
        display_cfg = Some(read.cfg);
        display_pages = Some(pages);
    }
    let status = require(ctx, || read_status(ctx), "their status")?;
    Ok(Some(CsDeviceTables {
        caps,
        nouns,
        bindings,
        names,
        ir_commands,
        groups,
        macros,
        display_cfg,
        display_pages,
        dirty: status.dirty,
    }))
}

fn read_uart<A: CoreAccess>(ctx: &Ctx<A>) -> Option<UartCfg> {
    let u = ctx.read(&vc::XPORT::UART_CONFIG, 0, 8).filter(|u| u.len() >= 8)?;
    Some(UartCfg {
        enabled: u[0] != 0,
        tx_pin: u[1],
        rx_pin: u[2],
        notify: u[3] != 0,
        baud: u32::from_le_bytes([u[4], u[5], u[6], u[7]]),
    })
}

fn read_i2c<A: CoreAccess>(ctx: &Ctx<A>) -> Option<I2cCfg> {
    let i = ctx.read(&vc::XPORT::I2C_CONFIG, 0, 8).filter(|i| i.len() >= 4)?;
    Some(I2cCfg { enabled: i[0] != 0, sda_pin: i[1], scl_pin: i[2], address: i[3] })
}

/// XPORT.STATUS answers: the firmware has the control interfaces.
fn ctrl_iface_status<A: CoreAccess>(ctx: &Ctx<A>) -> Option<Vec<u8>> {
    ctx.read(&vc::XPORT::STATUS, 0, 8).filter(|d| d.len() >= 5)
}

fn capture_control_interfaces<A: CoreAccess>(ctx: &Ctx<A>) -> Option<BackupControlInterfaces> {
    ctrl_iface_status(ctx)?;
    let uart = read_uart(ctx);
    let i2c = read_i2c(ctx);
    if uart.is_none() && i2c.is_none() {
        return None;
    }
    Some(BackupControlInterfaces {
        uart: uart.as_ref().map(BackupUart::from_cfg),
        i2c: i2c.as_ref().map(BackupI2c::from_cfg),
    })
}

fn has_radio_page<A: CoreAccess>(ctx: &Ctx<A>) -> bool {
    ctx.implements(&vc::RADIO::WIFI_STATUS, true) || ctx.implements(&vc::RADIO::BT_CONFIG, true)
}

/// RADIO.PRESENCE byte 0: a radio is fitted (every 1.1.7 board has the page).
fn radio_present<A: CoreAccess>(ctx: &Ctx<A>) -> Option<bool> {
    ctx.read(&vc::RADIO::PRESENCE, 0, 8).filter(|r| !r.is_empty()).map(|r| r[0] != 1)
}

fn read_bluetooth<A: CoreAccess>(ctx: &Ctx<A>) -> Option<BluetoothConfig> {
    ctx.read(&vc::RADIO::BT_CONFIG, 0, 4).and_then(|d| BluetoothConfig::from_reply(&d))
}

fn read_wifi_enabled<A: CoreAccess>(ctx: &Ctx<A>) -> Option<bool> {
    ctx.read(&vc::RADIO::WIFI_ENABLE, 0, 1).filter(|d| !d.is_empty()).map(|d| d[0] != 0)
}

fn read_ssid<A: CoreAccess>(ctx: &Ctx<A>) -> Option<String> {
    let b = ctx.read(&vc::RADIO::WIFI_SSID, 0, 33)?;
    if b.is_empty() || b[0] == 0 {
        return None;
    }
    let n = (b[0] as usize).min(32);
    if b.len() < 1 + n {
        return None;
    }
    Some(String::from_utf8_lossy(&b[1..1 + n]).into_owned())
}

fn read_control<A: CoreAccess>(ctx: &Ctx<A>) -> Option<WifiControlConfig> {
    ctx.read(&vc::RADIO::CTRL_CONFIG, 0, WifiControlConfig::LENGTH as u16).and_then(|d| WifiControlConfig::from_reply(&d))
}

/// RADIO.WIFI_COUNTRY: the stored code, or None.
fn read_country<A: CoreAccess>(ctx: &Ctx<A>) -> Option<String> {
    let d = ctx.read(&vc::RADIO::WIFI_COUNTRY, 0, 6).filter(|d| d.len() >= 2)?;
    radio_plan::valid_country(Some(&String::from_utf8_lossy(&d[..2])))
}

/// RADIO.AIRPLAY_CONFIG: stored enable, flags (1 = a write queued), queued
/// enable. While a write is queued the queued value is what the device will hold.
fn read_airplay<A: CoreAccess>(ctx: &Ctx<A>) -> Option<bool> {
    let d = ctx.read(&vc::RADIO::AIRPLAY_CONFIG, 0, 4).filter(|d| !d.is_empty())?;
    Some((if d.len() >= 3 && d[1] & 0x01 != 0 { d[2] } else { d[0] }) != 0)
}

/// RADIO.WIFI_STATUS byte 3 bit 2: a radio settings flash write is queued.
fn radio_write_pending<A: CoreAccess>(ctx: &Ctx<A>) -> Option<bool> {
    ctx.read(&vc::RADIO::WIFI_STATUS, 0, 40).filter(|r| r.len() >= 4).map(|r| r[3] & 0x04 != 0)
}

/// The readable radio settings, each None when the firmware lacks it or it
/// would not read. None on a board with no radio.
fn capture_wireless<A: CoreAccess>(ctx: &Ctx<A>) -> Option<BackupWireless> {
    if !has_radio_page(ctx) || radio_present(ctx) == Some(false) {
        return None;
    }
    let mut w = BackupWireless::default();
    if ctx.implements(&vc::RADIO::WIFI_ENABLE, true) {
        w.wifi_enabled = read_wifi_enabled(ctx);
    }
    if ctx.implements(&vc::RADIO::WIFI_COUNTRY, true) {
        w.country = read_country(ctx);
    }
    if ctx.implements(&vc::RADIO::WIFI_SSID, true) {
        w.ssid = read_ssid(ctx).filter(|s| !s.is_empty());
    }
    if ctx.implements(&vc::RADIO::CTRL_CONFIG, true) {
        if let Some(ctrl) = read_control(ctx) {
            // What the device will hold: a queued write's switches while one
            // waits. The queued port is not readable, so it is the stored one.
            let bits = ctrl.bits_to_hold();
            w.control = Some(BackupWifiControl {
                udp: Some(bits & WIFI_UDP_BIT != 0),
                ble: Some(bits & WIFI_BLE_BIT != 0),
                open_mode: Some(bits & WIFI_OPEN_BIT != 0),
                port: Some(ctrl.stored_port as i64),
                token_set: Some(ctrl.token_provisioned()),
            });
        }
    }
    if ctx.implements(&vc::RADIO::AIRPLAY_CONFIG, true) {
        w.air_play_enabled = read_airplay(ctx);
    }
    if ctx.implements(&vc::RADIO::BT_CONFIG, true) {
        if let Some(bt) = read_bluetooth(ctx) {
            w.bluetooth = Some(BackupBluetooth {
                sink: Some(bt.sink),
                discoverable: Some(bt.discoverable),
                connectable: Some(bt.connectable),
                auto_switch: Some(bt.auto_switch),
            });
        }
    }
    let empty = w.wifi_enabled.is_none()
        && w.country.is_none()
        && w.ssid.is_none()
        && w.control.is_none()
        && w.air_play_enabled.is_none()
        && w.bluetooth.is_none();
    (!empty).then_some(w)
}

// ── Restore ─────────────────────────────────────────────────────────

pub fn restore_sections<A: CoreAccess>(
    ctx: &mut Ctx<A>, doc: &BackupDocument, options: &RestoreOptions, report: &mut RestoreReport,
) -> R<()> {
    let interfaces = doc.control_interfaces.as_ref().filter(|_| options.control_interfaces);
    match doc.control_surfaces.as_ref().filter(|_| options.control_surfaces) {
        Some(cs) => restore_control_surfaces(ctx, cs, report, interfaces)?,
        None => {
            if let Some(ci) = interfaces {
                restore_control_interfaces(ctx, ci, report)?;
            }
        }
    }
    // Bluetooth and AirPlay went before the presets (WirelessInputs).
    if let (true, Some(wireless)) = (options.wireless, &doc.wireless) {
        ctx.keep_lock()?;
        restore_wireless(ctx, wireless, report, WirelessPart::Network)?;
    }
    Ok(())
}

// ── Control Surfaces ──

fn has_control_surfaces(cs: &BackupControlSurfaces) -> bool {
    cs.slots.iter().flatten().any(|s| s.control.is_some() || s.name.as_deref().is_some_and(|n| !n.is_empty()))
        || cs.ir_commands.as_ref().is_some_and(|l| !l.is_empty())
        || cs.groups.as_ref().is_some_and(|l| !l.is_empty())
        || cs.macros.as_ref().is_some_and(|l| !l.is_empty())
        || cs.display.as_ref().and_then(|d| d.pages.as_ref()).is_some_and(|l| !l.is_empty())
}

/// A refused Control Surfaces write in words.
pub fn cs_refusal(status: u8) -> String {
    match status {
        cs_status::PENDING => "the device did not confirm it".into(),
        cs_status::BUSY => "the device stayed busy".into(),
        0xFF => "the device did not answer".into(),
        s => {
            let m = w::status_message(s).replace(" \u{2014} ", "; ");
            let mut c = m.chars();
            let lowered = match c.next() {
                Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
                None => String::new(),
            };
            format!("refused: {lowered}")
        }
    }
}

/// Poll CS.STATUS until the deferred op tagged `tag` resolves (about 600 ms):
/// its status, PENDING if it never settled, 0xFF if the status won't read.
fn poll_deferred<A: CoreAccess>(ctx: &Ctx<A>, tag: u8) -> u8 {
    for _ in 0..30 {
        let Some(st) = read_status(ctx) else { return 0xFF };
        if st.last_slot == tag && st.last_status != cs_status::PENDING {
            return st.last_status;
        }
        thread::sleep(Duration::from_millis(20));
    }
    cs_status::PENDING
}

fn cs_send<A: CoreAccess>(ctx: &Ctx<A>, cmd: &VendorCommand, value: u16, data: &[u8], tag: u8, failed: u8) -> u8 {
    if ctx.set(cmd, value, data) != VcStatus::Ok {
        return failed;
    }
    poll_deferred(ctx, tag)
}

/// A deferred SET retried on BUSY: a burst of same-key SETs (a macro) may
/// find the firmware's single pending slot still taken.
fn cs_send_with_retry<A: CoreAccess>(ctx: &Ctx<A>, cmd: &VendorCommand, value: u16, data: &[u8], tag: u8) -> u8 {
    let mut status = cs_status::BUSY;
    let mut attempt = 0;
    while attempt < 4 && status == cs_status::BUSY {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(10));
        }
        if ctx.set(cmd, value, data) != VcStatus::Ok {
            return 0xFF;
        }
        status = poll_deferred(ctx, tag);
        attempt += 1;
    }
    status
}

/// The tables as the device holds them now, kept current after each write
/// (the view model's copies, which the setters diff against).
struct Live {
    t: CsDeviceTables,
    step_max: usize,
}

impl Live {
    fn set_binding<A: CoreAccess>(&mut self, ctx: &Ctx<A>, s: usize, b: &Binding) -> u8 {
        let r = cs_send(ctx, &vc::CS::BINDING, (s & 0xFF) as u16, &b.to_bytes(), (s & 0xFF) as u8, 0xFF);
        self.t.bindings[s] = read_binding(ctx, s).unwrap_or_else(Binding::cleared);
        r
    }

    fn set_name<A: CoreAccess>(&mut self, ctx: &Ctx<A>, s: usize, name: &str) -> u8 {
        // Empty clears it (a single NUL); else at most 31 UTF-8 bytes and a NUL.
        let raw = name.as_bytes();
        let len = raw.len().min(w::NAME_LEN - 1);
        let mut payload = raw[..len].to_vec();
        payload.push(0);
        let r = cs_send(ctx, &vc::CS::SLOT_NAME, (s & 0xFF) as u16, &payload, (s & 0xFF) as u8, 0xFF);
        self.t.names[s] = read_cs_name(ctx, s).unwrap_or_default();
        r
    }

    fn set_ir<A: CoreAccess>(&mut self, ctx: &Ctx<A>, i: usize, c: &IrCommand) -> u8 {
        let tag = w::LAST_SLOT_IR_FLAG | (i as u8 & 0x7F);
        let r = cs_send(ctx, &vc::CS::IR_CMD, (i & 0xFF) as u16, &c.to_bytes(), tag, 0xFF);
        if let Some(ir) = self.t.ir_commands.as_mut() {
            ir[i] = read_ir(ctx, i).unwrap_or_default();
        }
        r
    }

    fn set_group<A: CoreAccess>(&mut self, ctx: &Ctx<A>, g: usize, grp: &Group) -> u8 {
        let tag = w::LAST_SLOT_GROUP_FLAG | (g as u8 & 0x3F);
        let r = cs_send(ctx, &vc::CS::GROUP, (g & 0xFF) as u16, &grp.to_bytes(), tag, 0xFF);
        if let Some(groups) = self.t.groups.as_mut() {
            groups[g] = read_group(ctx, g).unwrap_or_else(Group::cleared);
        }
        r
    }

    /// The changed steps first, then the header with the final step count,
    /// so a macro fired meanwhile never sees a count past its written steps.
    fn set_macro<A: CoreAccess>(&mut self, ctx: &Ctx<A>, m: usize, mac: &Macro) -> u8 {
        let tag = w::LAST_SLOT_MACRO_FLAG | (m as u8 & 0x1F);
        let live = self.t.macros.as_ref().and_then(|l| l.get(m)).cloned().unwrap_or_default();
        let empty = MacroStep::default();
        let mut result = cs_status::SUCCESS;
        for s in 0..self.step_max {
            // Steps past the new count are cleared, so no stale tail is left.
            let step = if s < mac.step_count as usize { mac.steps.get(s).cloned().unwrap_or_default() } else { empty.clone() };
            if s < live.steps.len() && step.wire_equals(&live.steps[s]) {
                continue;
            }
            let value = ((s as u16 & 0xFF) << 8) | (m as u16 & 0xFF);
            result = cs_send_with_retry(ctx, &vc::CS::MACRO_STEP, value, &step.to_bytes(), tag);
            if result != cs_status::SUCCESS {
                break;
            }
        }
        if result == cs_status::SUCCESS && (live.step_count != mac.step_count || live.name != mac.name) {
            result = cs_send_with_retry(ctx, &vc::CS::MACRO_HEADER, (m & 0xFF) as u16, &mac.header_to_bytes(), tag);
        }
        if let Some(macros) = self.t.macros.as_mut() {
            macros[m] = read_macro(ctx, m).unwrap_or_default();
        }
        result
    }

    fn set_page<A: CoreAccess>(&mut self, ctx: &Ctx<A>, p: usize, page: &DisplayPage) -> u8 {
        let tag = w::LAST_SLOT_DISPLAY_FLAG | (p as u8 & 0x0F);
        let r = cs_send(ctx, &vc::CS::DISPLAY_PAGE, (p & 0xFF) as u16, &page.to_bytes(), tag, cs_status::BUSY);
        if let Some(pages) = self.t.display_pages.as_mut() {
            pages[p] = read_page(ctx, p).unwrap_or_default();
        }
        r
    }

    fn set_display_cfg<A: CoreAccess>(&mut self, ctx: &Ctx<A>, cfg: &DisplayCfg) -> u8 {
        let r = cs_send(ctx, &vc::CS::DISPLAY_CONFIG, 0, &cfg.to_bytes(), w::LAST_SLOT_DISPLAY_FLAG, cs_status::BUSY);
        if let Some(read) = read_display_cfg(ctx) {
            self.t.display_cfg = Some(read.cfg);
        }
        r
    }

    /// The display config and page table again: a display binding seeds a
    /// fresh page table the first time it attaches.
    fn refresh_display<A: CoreAccess>(&mut self, ctx: &Ctx<A>) {
        if let Some(read) = read_display_cfg(ctx) {
            self.t.display_cfg = Some(read.cfg);
        }
        if let Some(pages) = self.t.display_pages.as_mut() {
            for (p, page) in pages.iter_mut().enumerate() {
                *page = read_page(ctx, p).unwrap_or_default();
            }
        }
    }
}

fn cs_save<A: CoreAccess>(ctx: &Ctx<A>) -> u8 {
    cs_send(ctx, &vc::CS::SAVE, 0, &[], w::LAST_SLOT_SAVE, 0xFF)
}

fn cs_revert<A: CoreAccess>(ctx: &Ctx<A>) -> u8 {
    cs_send(ctx, &vc::CS::REVERT, 0, &[], w::LAST_SLOT_SAVE, 0xFF)
}

/// One Control Surfaces write: true when the device took it, else reported.
fn cs_write<A: CoreAccess>(
    ctx: &mut Ctx<A>, touched: &mut bool, report: &mut RestoreReport, what: &str, send: impl FnOnce(&Ctx<A>) -> u8,
) -> R<bool> {
    ctx.check()?;
    ctx.keep_lock()?;
    *touched = true;
    let status = send(ctx);
    if status == cs_status::SUCCESS {
        return Ok(true);
    }
    fail_unless_gone(ctx, report, format!("Control Surfaces, {what} ({})", cs_refusal(status)))?;
    Ok(false)
}

/// Make the device's Control Surfaces config the backup's: what the target
/// firmware can't hold is reported by the plan, every entry that differs from
/// a strict read of the device is written (each confirmed), the tables are
/// read back strictly and compared with the plan, and the result is saved
/// once, only when something was written. Cancelled part way, the unsaved
/// writes are reverted so the device runs its stored config again. The
/// control interfaces are restored once the slots that change have let go of
/// their pins.
fn restore_control_surfaces<A: CoreAccess>(
    ctx: &mut Ctx<A>, cs: &BackupControlSurfaces, report: &mut RestoreReport, interfaces: Option<&BackupControlInterfaces>,
) -> R<()> {
    let between = |ctx: &mut Ctx<A>, report: &mut RestoreReport| -> R<bool> {
        match interfaces {
            Some(ci) => restore_control_interfaces(ctx, ci, report),
            None => Ok(false),
        }
    };
    if read_caps(ctx).is_none() {
        ctx.ensure_connected()?;
        if has_control_surfaces(cs) {
            report.skip("Control Surfaces (not supported by this firmware)");
        }
        between(ctx, report)?;
        return Ok(());
    }
    let before = match read_cs_tables(ctx) {
        Ok(t) => t,
        Err(Stop::Cancelled) => return Err(Stop::Cancelled),
        Err(Stop::Io(_)) => None, // reported below
    };
    ctx.ensure_connected()?;
    let Some(before) = before else {
        report.fail("Control Surfaces (their settings could not be read from the device, so none were written)");
        between(ctx, report)?;
        return Ok(());
    };
    let target = CsTargetInfo::from_tables(&before, 0);
    let plan = cs_plan::build(cs, &target);
    for line in &plan.skipped {
        report.skip(line.clone());
    }
    let mut live = Live { t: before.clone(), step_max: target.macro_step_count() };
    let mut touched = false;
    let mut interfaces_wrote = false;

    let result = (|| -> R<()> {
        let slots = plan.bindings.as_ref().map_or(0, Vec::len);
        if let Some(planned) = &plan.bindings {
            let current: Vec<Binding> = live.t.bindings.iter().take(slots).cloned().collect();
            for s in cs_plan::slots_to_clear(&current, planned) {
                cs_write(ctx, &mut touched, report, &format!("clearing control {}", s + 1), |c| {
                    live.set_binding(c, s, &Binding::cleared())
                })?;
            }
        }
        interfaces_wrote = between(ctx, report)?;

        let mut groups_changed = false;
        if let Some(groups) = &plan.groups {
            let n = groups.len().min(live.t.groups.as_ref().map_or(0, Vec::len));
            for (g, group) in groups.iter().enumerate().take(n) {
                let same = live.t.groups.as_ref().is_some_and(|l| group.wire_equals(&l[g]));
                if !same {
                    groups_changed = true;
                    cs_write(ctx, &mut touched, report, &cs_plan::group_label(g, group), |c| live.set_group(c, g, group))?;
                }
            }
        }
        // A group write makes the firmware re-check the controls that use
        // it, which can leave one inactive; applying those again checks them
        // against the restored group.
        if let Some(bindings) = &plan.bindings {
            for s in cs_plan::binding_write_order(bindings) {
                let b = &bindings[s];
                if b.is_configured() && (!b.wire_equals(&live.t.bindings[s]) || (groups_changed && b.flags & w::flags::GROUP != 0)) {
                    let label = plan.slot_labels.get(s).cloned().unwrap_or_default();
                    cs_write(ctx, &mut touched, report, &label, |c| live.set_binding(c, s, b))?;
                }
            }
        }
        if let Some(names) = &plan.names {
            let n = names.len().min(live.t.names.len());
            for (s, name) in names.iter().enumerate().take(n) {
                if *name != live.t.names[s] {
                    let what = format!("the name of {}", plan.slot_labels.get(s).cloned().unwrap_or_default());
                    cs_write(ctx, &mut touched, report, &what, |c| live.set_name(c, s, name))?;
                }
            }
        }
        if let Some(ir) = &plan.ir_commands {
            let n = ir.len().min(live.t.ir_commands.as_ref().map_or(0, Vec::len));
            for (i, cmd) in ir.iter().enumerate().take(n) {
                if !live.t.ir_commands.as_ref().is_some_and(|l| cmd.wire_equals(&l[i])) {
                    cs_write(ctx, &mut touched, report, &format!("remote button {}", i + 1), |c| live.set_ir(c, i, cmd))?;
                }
            }
        }
        if let Some(macros) = &plan.macros {
            let n = macros.len().min(live.t.macros.as_ref().map_or(0, Vec::len));
            for (m, mac) in macros.iter().enumerate().take(n) {
                if !live.t.macros.as_ref().is_some_and(|l| mac.wire_equals(&l[m])) {
                    cs_write(ctx, &mut touched, report, &cs_plan::macro_label(m, mac), |c| live.set_macro(c, m, mac))?;
                }
            }
        }
        if plan.display_pages.is_some() || plan.display_cfg.is_some() {
            // A display binding applied above seeds a fresh page table on its
            // first attach.
            live.refresh_display(ctx);
            if let Some(pages) = &plan.display_pages {
                let n = pages.len().min(live.t.display_pages.as_ref().map_or(0, Vec::len));
                for (p, page) in pages.iter().enumerate().take(n) {
                    if !live.t.display_pages.as_ref().is_some_and(|l| page.wire_equals(&l[p])) {
                        cs_write(ctx, &mut touched, report, &format!("display page {}", p + 1), |c| live.set_page(c, p, page))?;
                    }
                }
            }
            if let Some(cfg) = &plan.display_cfg {
                let cfg = cfg.for_caps_version(target.caps_version());
                if !live.t.display_cfg.as_ref().is_some_and(|l| cfg.wire_equals(l)) {
                    cs_write(ctx, &mut touched, report, "display settings", |c| live.set_display_cfg(c, &cfg))?;
                }
            }
        }
        if touched {
            if let Some(aux) = &plan.bindings {
                align_aux_boot_states(ctx, aux, &plan.slot_labels, &live, report)?;
            }
        }
        ctx.check()?;

        // Each write was confirmed on its own, but one can still end up other
        // than planned: read everything back strictly and say what differs.
        if touched {
            ctx.keep_lock()?;
            let after = match read_cs_tables(ctx) {
                Ok(t) => t,
                Err(Stop::Cancelled) => return Err(Stop::Cancelled),
                Err(Stop::Io(_)) => None,
            };
            ctx.ensure_connected()?;
            match after {
                None => report.fail("Control Surfaces (they could not be read back to check them before saving)"),
                Some(after) => {
                    for what in cs_plan::mismatches(&plan, &after) {
                        report.fail(format!(
                            "Control Surfaces, {what} (the device holds something else after the restore wrote it)"
                        ));
                    }
                }
            }
            ctx.check()?;
        }

        // A save stores everything running, including unsaved changes the
        // device had before. With nothing written those are left alone,
        // unless they are exactly the backup (every table covered and none
        // differed), when saving stores just the backup.
        let covers_all = !cs_plan::leaves_tables_alone(&plan, &target);
        let save = touched || (before.dirty && covers_all);
        if save {
            ctx.keep_lock()?;
            let saved = cs_save(ctx);
            if saved != cs_status::SUCCESS {
                fail_unless_gone(
                    ctx,
                    report,
                    format!(
                        "Control Surfaces, saving ({}); the restored settings last only until the device restarts",
                        cs_refusal(saved)
                    ),
                )?;
            } else {
                if cs.had_unsaved_changes {
                    report.note(
                        "The backup's Control Surfaces settings included changes that had not been saved on the device \
                         it came from; they were restored as they were then, and saved.",
                    );
                }
                if before.dirty {
                    report.note(if covers_all {
                        "This device had unsaved Control Surfaces changes when the restore began; the restore replaced \
                         them, and saved the result."
                    } else {
                        "This device had unsaved Control Surfaces changes when the restore began; those in parts the \
                         backup does not hold were saved along with the restore."
                    });
                }
            }
        } else if before.dirty {
            report.note(
                "This device had unsaved Control Surfaces changes when the restore began. The backup matched what it \
                 was running, so nothing was written, and they were left unsaved.",
            );
        }
        Ok(())
    })();

    if result == Err(Stop::Cancelled) && ctx.connected() && (touched || interfaces_wrote) {
        // Unsaved writes would vanish at the next restart anyway; put the
        // stored config back now so what runs matches what is stored.
        if touched {
            if cs_revert(ctx) == cs_status::SUCCESS {
                report.note(format!(
                    "Control Surfaces were put back as the device had them saved: the restore was cancelled before \
                     their changes were saved.{}",
                    if before.dirty { " Changes the device had not saved before the restore were discarded too." } else { "" }
                ));
            } else {
                report.note(
                    "Control Surfaces may still run some of the restore's changes: the restore was cancelled before \
                     they were saved, and the saved settings could not be put back. The changes last only until the \
                     device restarts.",
                );
            }
        }
        if interfaces_wrote {
            report.note(
                "The control interface changes already made were kept: the device stores those as soon as they are written.",
            );
        }
    }
    // Re-read everything for the editor, as on a reconnect.
    if ctx.connected() {
        let _ = ctx.a.with(|c| c.cs_fetch_all());
    }
    result
}

/// An aux output set to remember its state is saved with its live on/off and
/// level folded into its boot fields. Re-applying a slot of the same type
/// keeps the live state the device already had, so a save would store that
/// rather than the backup's boot state: switch the output to it first.
fn align_aux_boot_states<A: CoreAccess>(
    ctx: &Ctx<A>, planned: &[Binding], labels: &[String], live: &Live, report: &mut RestoreReport,
) -> R<()> {
    let saved = |b: &Binding| b.is_aux() && b.extras & aux_extras::BOOT_SAVED != 0;
    if !planned.iter().any(saved) {
        return Ok(());
    }
    let Some(aux) = ctx.read(&vc::CS::AUX_ALL, 0, 3 * w::MAX_BINDINGS as u16).filter(|r| r.len() >= 3 * w::MAX_BINDINGS) else {
        return Ok(());
    };
    let on_now = |s: usize| aux[s] != 0;
    let level_now = |s: usize| u16::from_le_bytes([aux[w::MAX_BINDINGS + 2 * s], aux[w::MAX_BINDINGS + 2 * s + 1]]);
    let status = read_status(ctx);
    for (s, b) in planned.iter().enumerate().take(w::MAX_BINDINGS) {
        if !saved(b) {
            continue;
        }
        if !status.as_ref().is_some_and(|st| st.is_slot_active(s)) || !live.t.bindings.get(s).is_some_and(|l| b.wire_equals(l)) {
            continue;
        }
        let on = b.extras & aux_extras::BOOT_ON != 0;
        let level = (b.value as i32).clamp(0, CS_AUX_LEVEL_MAX_Q8) as u16;
        let (mut moved, mut refused) = (false, false);
        if b.ty == w::ty::AUX_PWM && level_now(s) != level {
            if ctx.set(&vc::CS::AUX_LEVEL, s as u16, &level.to_le_bytes()) == VcStatus::Ok {
                moved = true;
            } else {
                refused = true;
            }
        }
        if on_now(s) != on {
            if ctx.set(&vc::CS::AUX_STATE, s as u16, &[on as u8]) == VcStatus::Ok {
                moved = true;
            } else {
                refused = true;
            }
        }
        let label = labels.get(s).cloned().unwrap_or_else(|| format!("control {}", s + 1));
        if refused {
            fail_unless_gone(
                ctx,
                report,
                format!(
                    "Control Surfaces, {label} (the device did not take its start-up state, so it starts up as it is \
                     now rather than as the backup has it)"
                ),
            )?;
        } else if moved {
            report.note(format!(
                "Control Surfaces, {label}: switched {} now, as the backup has it start up, so that saving kept that.",
                if on { "on" } else { "off" }
            ));
        }
    }
    Ok(())
}

// ── Control interfaces ──

/// Send one interface config and wait for its deferred apply: the
/// PIN_CONFIG_* outcome (XPORT.STATUS), 0xFF for none.
fn set_uart_cfg<A: CoreAccess>(ctx: &Ctx<A>, c: &UartCfg) -> u8 {
    let cfg = UartConfig { enabled: c.enabled, tx_pin: c.tx_pin, rx_pin: c.rx_pin, notify: c.notify, baud: c.baud };
    match ctx.a.with(|core| core.set_uart(cfg)) {
        Ok(PIN_CONFIG_SUCCESS) => {}
        Ok(refused) => return refused,
        Err(_) => return 0xFF,
    }
    thread::sleep(Duration::from_millis(250)); // deferred apply + flash blackout
    ctrl_iface_status(ctx).map_or(0xFF, |st| st[0])
}

fn set_i2c_cfg<A: CoreAccess>(ctx: &Ctx<A>, c: &I2cCfg) -> u8 {
    let cfg = I2cConfig { enabled: c.enabled, sda_pin: c.sda_pin, scl_pin: c.scl_pin, address: c.address };
    match ctx.a.with(|core| core.set_i2c(cfg)) {
        Ok(PIN_CONFIG_SUCCESS) => {}
        Ok(refused) => return refused,
        Err(_) => return 0xFF,
    }
    thread::sleep(Duration::from_millis(250));
    ctrl_iface_status(ctx).map_or(0xFF, |st| st[2])
}

enum IfaceWrite {
    Uart(UartCfg),
    I2c(I2cCfg),
}

/// Returns whether anything was written: the device stores these at once, so
/// a cancel after one has gone out cannot take it back.
fn restore_control_interfaces<A: CoreAccess>(ctx: &mut Ctx<A>, ci: &BackupControlInterfaces, report: &mut RestoreReport) -> R<bool> {
    let link = link_of(ctx);
    let supported = ctrl_iface_status(ctx).is_some();
    let current_uart = if supported { read_uart(ctx) } else { None };
    let current_i2c = if supported { read_i2c(ctx) } else { None };
    ctx.ensure_connected()?;
    // Linux reaches a board over USB or a hub only; the hub case is decided below.
    let can_write = link != Link::Wifi;
    let mut writes: Vec<(bool, IfaceWrite)> = Vec::new();
    if let Some(uart) = &ci.uart {
        match uart.to_cfg(current_uart.as_ref()) {
            None => report.skip(if supported {
                "UART control interface (the backup's record for it is not valid)"
            } else {
                "UART control interface (not supported by this firmware)"
            }),
            Some(want) => {
                let differs = current_uart.as_ref() != Some(&want);
                match radio_plan::decide_iface(true, differs, supported, can_write, link) {
                    (IfaceDecision::Skip, reason) => report.skip(format!("UART control interface ({})", reason.unwrap_or(""))),
                    (IfaceDecision::Write, _) => writes.push((want.enabled, IfaceWrite::Uart(want))),
                    (IfaceDecision::None, _) => {}
                }
            }
        }
    }
    if let Some(i2c) = &ci.i2c {
        match i2c.to_cfg(current_i2c.as_ref()) {
            None => report.skip(if supported {
                "I2C control interface (the backup's record for it is not valid)"
            } else {
                "I2C control interface (not supported by this firmware)"
            }),
            Some(want) => {
                let differs = current_i2c.as_ref() != Some(&want);
                match radio_plan::decide_iface(true, differs, supported, can_write, link) {
                    (IfaceDecision::Skip, reason) => report.skip(format!("I2C control interface ({})", reason.unwrap_or(""))),
                    (IfaceDecision::Write, _) => writes.push((want.enabled, IfaceWrite::I2c(want))),
                    (IfaceDecision::None, _) => {}
                }
            }
        }
    }
    // One being switched off goes first: it may hold pins the other is about to take.
    writes.sort_by_key(|(enabled, _)| *enabled);
    let mut wrote = false;
    for (_, write) in &writes {
        if ctx.cancel.is_cancelled() && wrote {
            report.note(
                "The control interface changes already made were kept: the device stores those as soon as they are written.",
            );
        }
        ctx.check()?;
        wrote = true;
        match write {
            IfaceWrite::Uart(want) => {
                let status = set_uart_cfg(ctx, want);
                if status != PIN_CONFIG_SUCCESS {
                    fail_unless_gone(ctx, report, format!("UART control interface ({})", radio_plan::iface_refusal(status, true)))?;
                } else if read_uart(ctx).as_ref() != Some(want) {
                    fail_unless_gone(ctx, report, "UART control interface (the device did not store it)")?;
                }
            }
            IfaceWrite::I2c(want) => {
                let status = set_i2c_cfg(ctx, want);
                if status != PIN_CONFIG_SUCCESS {
                    fail_unless_gone(ctx, report, format!("I2C control interface ({})", radio_plan::iface_refusal(status, false)))?;
                } else if read_i2c(ctx).as_ref() != Some(want) {
                    fail_unless_gone(ctx, report, "I2C control interface (the device did not store it)")?;
                }
            }
        }
    }
    if wrote {
        let _ = ctx.a.with(|c| c.fetch_ctrl_ifaces());
    }
    Ok(wrote)
}

// ── Wireless ──

/// One part of the radio restore: the inputs before the presets, the
/// network settings last.
pub fn restore_wireless<A: CoreAccess>(
    ctx: &mut Ctx<A>, wireless: &BackupWireless, report: &mut RestoreReport, part: WirelessPart,
) -> R<()> {
    let link = link_of(ctx);
    let target = read_wireless_target(ctx);
    ctx.ensure_connected()?;
    let mut skipped = Vec::new();
    let writes = radio_plan::build_wireless(wireless, &target, link, &mut skipped, part);
    for line in skipped {
        report.skip(line);
    }
    if target.radio_present && part != WirelessPart::Inputs {
        report.note(radio_plan::secrets_note(wireless.ssid.as_deref()));
    }
    for write in &writes {
        ctx.check()?;
        if let Some(problem) = run_radio_write(ctx, write) {
            fail_unless_gone(ctx, report, problem)?;
        }
    }
    Ok(())
}

fn read_wireless_target<A: CoreAccess>(ctx: &Ctx<A>) -> WirelessTarget {
    if !has_radio_page(ctx) || radio_present(ctx) == Some(false) {
        return WirelessTarget { radio_present: false, ..Default::default() };
    }
    let bt_supported = ctx.implements(&vc::RADIO::BT_CONFIG, false);
    let bt = if bt_supported { read_bluetooth(ctx) } else { None };
    // The auto switch bit came with Control Surfaces caps v23; a board already
    // holding it knows it.
    let caps_version = read_caps(ctx).map_or(0, |c| c.caps_version);
    WirelessTarget {
        radio_present: true,
        wifi_supported: ctx.implements(&vc::RADIO::WIFI_ENABLE, false),
        wifi_enabled: if ctx.implements(&vc::RADIO::WIFI_ENABLE, true) { read_wifi_enabled(ctx) } else { None },
        country: if ctx.implements(&vc::RADIO::WIFI_COUNTRY, true) { read_country(ctx) } else { None },
        control: if ctx.implements(&vc::RADIO::CTRL_CONFIG, true) { read_control(ctx) } else { None },
        air_play_supported: ctx.implements(&vc::RADIO::AIRPLAY_CONFIG, false),
        air_play_enabled: if ctx.implements(&vc::RADIO::AIRPLAY_CONFIG, true) { read_airplay(ctx) } else { None },
        bluetooth_supported: bt_supported,
        bluetooth: bt,
        auto_switch_supported: caps_version >= 23 || bt.is_some_and(|b| b.auto_switch),
    }
}

/// Send one radio setting, retrying while the device is busy with an earlier
/// settings write, then wait until it reads back. The report line when it
/// did not land, else None.
fn run_radio_write<A: CoreAccess>(ctx: &Ctx<A>, write: &WirelessWrite) -> Option<String> {
    let onoff = |on: bool| if on { "on" } else { "off" };
    let country = write.country.clone().unwrap_or_default();
    let (what, cmd): (String, &VendorCommand) = match write.kind {
        WirelessWriteKind::Bluetooth => ("Bluetooth settings".into(), &vc::RADIO::BT_CONFIG),
        WirelessWriteKind::AirPlay => (format!("AirPlay {}", onoff(write.on)), &vc::RADIO::AIRPLAY_CONFIG),
        WirelessWriteKind::WifiEnabled => {
            (format!("Wi-Fi \"Join This Network\" {}", onoff(write.on)), &vc::RADIO::WIFI_ENABLE)
        }
        WirelessWriteKind::Control => ("Wi-Fi control settings".into(), &vc::RADIO::CTRL_CONFIG),
        WirelessWriteKind::Country => (format!("Wi-Fi country {country}"), &vc::RADIO::WIFI_COUNTRY),
    };
    let send = || -> VcStatus {
        match write.kind {
            WirelessWriteKind::Bluetooth => ctx.set(cmd, 0, &[write.bluetooth.unwrap_or_default().raw()]),
            WirelessWriteKind::AirPlay | WirelessWriteKind::WifiEnabled => ctx.set(cmd, 0, &[write.on as u8]),
            WirelessWriteKind::Control => ctx.set(cmd, 0, &WifiControlConfig::payload(write.control_bits, write.port)),
            WirelessWriteKind::Country => {
                if country.len() == 2 && country.chars().all(|c| c.is_ascii_uppercase()) {
                    ctx.set(cmd, 0, country.as_bytes())
                } else {
                    VcStatus::VcValue // refused here, as the device would
                }
            }
        }
    };
    let landed = || -> bool {
        match write.kind {
            WirelessWriteKind::Bluetooth => read_bluetooth(ctx) == write.bluetooth,
            WirelessWriteKind::AirPlay => read_airplay(ctx) == Some(write.on),
            WirelessWriteKind::WifiEnabled => read_wifi_enabled(ctx) == Some(write.on),
            WirelessWriteKind::Control => {
                read_control(ctx).is_some_and(|c| c.bits == write.control_bits && c.stored_port == write.port)
            }
            // The radio restarts on a new country; reads may fail meanwhile.
            WirelessWriteKind::Country => read_country(ctx).as_deref() == Some(country.as_str()),
        }
    };
    let mut status = VcStatus::VcBusy;
    for attempt in 0..50 {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(100));
        }
        status = send();
        if !matches!(status, VcStatus::VcBusy | VcStatus::Busy) {
            break;
        }
    }
    if status != VcStatus::Ok {
        if write.kind == WirelessWriteKind::Bluetooth
            && status == VcStatus::VcState
            && write.bluetooth.is_some_and(|b| !b.sink)
        {
            return Some("Bluetooth settings (the Bluetooth input can't be switched off while it is the input source)".into());
        }
        return Some(format!("{what} (the device refused it: {})", status.reason()));
    }
    let deadline = Instant::now() + RADIO_WRITE_TIMEOUT;
    while Instant::now() < deadline {
        if !ctx.connected() {
            return None; // the caller reports the disconnect
        }
        if radio_write_pending(ctx) == Some(false) && landed() {
            return None;
        }
        thread::sleep(Duration::from_millis(100));
    }
    Some(format!("{what} (the device did not confirm it was saved)"))
}
