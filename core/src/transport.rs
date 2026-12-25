//! The seam between the command layer and whatever carries vendor commands
//! to a DSPi: the USB device today (`usb::UsbTransport`), a DSPi Link hub
//! session, a Link client or a Wi-Fi UDP link later. Mirrors the macOS
//! Console's `DeviceTransport` (Link/DeviceTransport.swift) and
//! `DeviceProtocol.swift`.
//!
//! Every device access goes through a `Transport`: commands, the analyser,
//! statistics, the signal generator and control-surface polling alike. The
//! command layer uses the `Device` handle, which adds what macOS puts in its
//! `DeviceTransport` extension: registry checks before sending, the
//! implemented-command gate, busy retries (30/60/120 ms) that give way to a
//! newer write of the same control, and refusal reporting.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::protocol::parse_platform;
use crate::registry::{vc, VendorCommand};
use crate::types::PlatformInfo;

// ═══════════════════════════════════════════════════════════════════
// Status
// ═══════════════════════════════════════════════════════════════════

/// Status of one command. 0x00..0x07 are the firmware's CTRL_STATUS_* codes,
/// 0x10..0x1A the paged protocol's VC_ERR_* results, 0x80+ Link-level.
/// `Error` is a refusal whose reason is unknown (a STALL whose LAST_RESULT
/// could not be read or named another request).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VcStatus {
    Ok = 0x00,
    Busy = 0x01,
    Error = 0x02,
    Blocked = 0x03,
    BulkLocked = 0x04,
    CrcError = 0x05,
    Oversize = 0x06,
    FrameError = 0x07,
    VcUnknown = 0x10,
    VcDirection = 0x11,
    VcLength = 0x12,
    VcAddress = 0x13,
    VcValue = 0x14,
    VcUnsupported = 0x15,
    VcBlocked = 0x16,
    VcBusy = 0x17,
    VcState = 0x18,
    VcPinInvalid = 0x19,
    VcPinInUse = 0x1A,
    NoDevice = 0x80,
    Denied = 0x81,
    Timeout = 0x82,
    TooLarge = 0x83,
    RateLimited = 0x84,
    Locked = 0x85,
    Unsupported = 0x86,
    BadFrame = 0x87,
}

impl VcStatus {
    /// The status for a byte; unknown codes are a final refusal (`Error`).
    pub fn from_u8(b: u8) -> VcStatus {
        use VcStatus::*;
        match b {
            0x00 => Ok,
            0x01 => Busy,
            0x02 => Error,
            0x03 => Blocked,
            0x04 => BulkLocked,
            0x05 => CrcError,
            0x06 => Oversize,
            0x07 => FrameError,
            0x10 => VcUnknown,
            0x11 => VcDirection,
            0x12 => VcLength,
            0x13 => VcAddress,
            0x14 => VcValue,
            0x15 => VcUnsupported,
            0x16 => VcBlocked,
            0x17 => VcBusy,
            0x18 => VcState,
            0x19 => VcPinInvalid,
            0x1A => VcPinInUse,
            0x80 => NoDevice,
            0x81 => Denied,
            0x82 => Timeout,
            0x83 => TooLarge,
            0x84 => RateLimited,
            0x85 => Locked,
            0x86 => Unsupported,
            0x87 => BadFrame,
            _ => Error,
        }
    }

    /// Resent unchanged after a short wait: the device or hub did not run it.
    /// Not TIMEOUT, as the command may have run.
    pub fn is_retryable(self) -> bool {
        matches!(self, VcStatus::Busy | VcStatus::BulkLocked | VcStatus::CrcError
            | VcStatus::RateLimited | VcStatus::VcBusy)
    }

    /// A paged-protocol result code from the device.
    pub fn is_vendor_result(self) -> bool {
        (0x10..=0x1A).contains(&(self as u8))
    }

    /// Plain words for the reason a write was refused (macOS `VendorRefusal.reason`).
    pub fn reason(self) -> &'static str {
        use VcStatus::*;
        match self {
            VcValue => "value out of range",
            VcState => "not allowed in the current state",
            VcUnsupported => "not supported on this board",
            VcAddress => "no such channel, output or slot",
            VcUnknown => "not supported by this firmware",
            VcLength | VcDirection => "malformed request",
            VcBlocked => "available over USB only",
            VcPinInvalid => "that pin cannot be used for this",
            VcPinInUse => "that pin is already in use",
            VcBusy | Busy | BulkLocked => "the device stayed busy",
            RateLimited => "the hub was overloaded",
            Denied => "not permitted for this console",
            Unsupported => "not supported by this hub",
            TooLarge | Oversize => "too large for this connection",
            Blocked => "not allowed over this connection",
            Timeout => "no answer in time; it may not have been applied",
            CrcError | FrameError | BadFrame => "damaged in transit",
            _ => "reason unknown",
        }
    }
}

impl std::fmt::Display for VcStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} (0x{:02X})", self, *self as u8)
    }
}

/// Errors of the command layer.
#[derive(Debug, Clone, thiserror::Error)]
pub enum DeviceError {
    #[error("device answered {0}")]
    Status(VcStatus),
    #[error("Device not connected")]
    NotConnected,
    #[error("Short read: expected {expected}, got {actual}")]
    ShortRead { expected: usize, actual: usize },
    #[error("Invalid argument")]
    InvalidArgument,
}

impl From<VcStatus> for DeviceError {
    fn from(s: VcStatus) -> Self {
        if s == VcStatus::NoDevice { DeviceError::NotConnected } else { DeviceError::Status(s) }
    }
}

impl DeviceError {
    /// The device's status, when it gave one.
    pub fn status(&self) -> Option<VcStatus> {
        match self {
            DeviceError::Status(s) => Some(*s),
            DeviceError::NotConnected => Some(VcStatus::NoDevice),
            _ => None,
        }
    }

    /// Plain words, as `VcStatus::reason`.
    pub fn reason(&self) -> &'static str {
        match self {
            DeviceError::NotConnected => "not connected",
            e => e.status().map_or("reason unknown", VcStatus::reason),
        }
    }
}

pub type Result<T> = std::result::Result<T, DeviceError>;

// ═══════════════════════════════════════════════════════════════════
// Requests
// ═══════════════════════════════════════════════════════════════════

/// Direction of a vendor request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dir {
    /// Device to host (bmRequestType 0xC1).
    Get,
    /// Host to device (bmRequestType 0x41).
    Set,
}

/// One vendor request, exactly as a DSPi Link CMD frame carries it, so a hub
/// router and a network client can pass it on unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdRequest {
    pub dir: Dir,
    pub b_request: u8,
    pub w_value: u16,
    /// Page in the high byte, the vendor interface (2) in the low byte.
    pub w_index: u16,
    /// SET payload.
    pub payload: Vec<u8>,
    /// GET reply length asked for.
    pub w_length: u16,
}

impl CmdRequest {
    pub fn get(cmd: &VendorCommand, value: u16, len: u16) -> Self {
        Self { dir: Dir::Get, b_request: cmd.number(), w_value: value, w_index: cmd.usb_index(), payload: Vec::new(), w_length: len }
    }

    pub fn set(cmd: &VendorCommand, value: u16, data: &[u8]) -> Self {
        Self { dir: Dir::Set, b_request: cmd.number(), w_value: value, w_index: cmd.usb_index(), payload: data.to_vec(), w_length: data.len() as u16 }
    }

    /// An old 1.1.6 IN request (page 0, wIndex 2).
    pub fn legacy_get(opcode: u8, len: u16) -> Self {
        Self { dir: Dir::Get, b_request: opcode, w_value: 0, w_index: crate::protocol::VENDOR_INTERFACE as u16, payload: Vec::new(), w_length: len }
    }

    pub fn page(&self) -> u8 {
        (self.w_index >> 8) as u8
    }

    /// The paged command id this request addresses.
    pub fn id(&self) -> u16 {
        (self.w_index & 0xFF00) | self.b_request as u16
    }
}

// ═══════════════════════════════════════════════════════════════════
// Protocol generation: probe and gate
// ═══════════════════════════════════════════════════════════════════

/// The old 1.1.6 opcodes a legacy board may still receive.
pub mod legacy_opcode {
    pub const GET_PLATFORM: u8 = 0x7F;
    pub const ENTER_BOOTLOADER: u8 = 0xF0;
}

/// What the core knows about a board's vendor protocol (macOS `DeviceProtocolState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolState {
    /// Not probed on this connection.
    Unknown,
    /// Firmware 1.1.6 or older. Only the old GET_PLATFORM (0x7F) and
    /// ENTER_BOOTLOADER (0xF0) may be sent to it.
    Legacy(PlatformInfo),
    /// Speaks the paged protocol at this version.
    Paged { major: u8, minor: u8 },
    /// A paged major this core does not know. Nothing more is sent.
    Unsupported { major: u8 },
}

impl ProtocolState {
    pub fn is_paged(&self) -> bool {
        matches!(self, ProtocolState::Paged { .. })
    }
    pub fn is_legacy(&self) -> bool {
        matches!(self, ProtocolState::Legacy(_))
    }
}

/// What one probe found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    Paged { major: u8, minor: u8 },
    Unsupported { major: u8 },
    /// The probe STALLed and the old GET_PLATFORM answered this.
    Legacy(PlatformInfo),
    /// No verdict (a timeout, or a STALL GET_PLATFORM did not back up): a
    /// board still booting after a flash may STALL its first request.
    NotReady,
}

/// `SYS.PROTOCOL_INFO` magic, "DSPi".
pub const PROTOCOL_MAGIC: [u8; 4] = *b"DSPi";

/// Delays before each probe attempt after opening a board (about 1.5 s in all).
pub const OPEN_PROBE_DELAYS_MS: [u64; 5] = [0, 100, 200, 400, 800];

/// Wait `ms`, but no longer than the board is there. False when it is not.
pub fn pause_while_open(t: &dyn Transport, ms: u64) -> bool {
    let until = Instant::now() + Duration::from_millis(ms);
    while t.is_connected() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(20)));
    }
    false
}

/// Run the probe through `get`, which performs one raw GET. Sends the probe
/// and, only after a STALL, the old GET_PLATFORM. Never anything else.
pub fn run_probe(mut get: impl FnMut(&CmdRequest) -> std::result::Result<Vec<u8>, VcStatus>) -> ProbeOutcome {
    let probe = vc::SYS::PROTOCOL_INFO;
    match get(&CmdRequest::get(&probe, 0, 16)) {
        Ok(reply) => {
            if reply.len() < 6 || reply[..4] != PROTOCOL_MAGIC {
                return ProbeOutcome::NotReady;
            }
            let (major, minor) = (reply[4], reply[5]);
            if major == vc::PROTOCOL_MAJOR {
                ProbeOutcome::Paged { major, minor }
            } else {
                ProbeOutcome::Unsupported { major }
            }
        }
        // A STALL alone could be a board still booting; only a valid old
        // platform reply makes it legacy.
        Err(VcStatus::Error) => match get(&CmdRequest::legacy_get(legacy_opcode::GET_PLATFORM, 7)) {
            Ok(reply) => parse_platform(&reply).map(ProbeOutcome::Legacy).unwrap_or(ProbeOutcome::NotReady),
            Err(_) => ProbeOutcome::NotReady,
        },
        Err(_) => ProbeOutcome::NotReady,
    }
}

/// Whether a request may go to a board in `state` (macOS `ProtocolGate.admits`).
/// A refused request never reaches the bus.
pub fn gate_admits(req: &CmdRequest, state: &ProtocolState) -> bool {
    let probe = vc::SYS::PROTOCOL_INFO;
    let is_get = req.dir == Dir::Get;
    if is_get && req.page() == probe.page() && req.b_request == probe.number() {
        return true; // the probe, in any state
    }
    if req.page() != 0 {
        return state.is_paged();
    }
    // Page 0 holds no paged commands; only the two old opcodes go there.
    match state {
        ProtocolState::Unknown => is_get && req.b_request == legacy_opcode::GET_PLATFORM,
        ProtocolState::Legacy(_) => {
            is_get && (req.b_request == legacy_opcode::GET_PLATFORM || req.b_request == legacy_opcode::ENTER_BOOTLOADER)
        }
        ProtocolState::Paged { .. } | ProtocolState::Unsupported { .. } => false,
    }
}

/// The status for a request the gate refused (macOS `ProtocolGate.refusal`).
pub fn gate_refusal(state: &ProtocolState) -> VcStatus {
    match state {
        ProtocolState::Paged { .. } => VcStatus::VcUnknown,
        ProtocolState::Legacy(_) | ProtocolState::Unsupported { .. } => VcStatus::Unsupported,
        ProtocolState::Unknown => VcStatus::NoDevice,
    }
}

/// Which commands the board implements, from SYS.PAGE_COMMANDS (64 bytes per
/// page: GET bitmap, then SET bitmap; command n is bit n & 7 of byte n >> 3).
/// Features gate on this, not on the version.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandSet {
    bitmaps: HashMap<u8, [u8; 64]>,
    absent: Vec<u8>,
}

impl CommandSet {
    pub fn record(&mut self, page: u8, bitmap: &[u8]) {
        if bitmap.len() >= 64 {
            let mut b = [0u8; 64];
            b.copy_from_slice(&bitmap[..64]);
            self.bitmaps.insert(page, b);
        }
    }

    pub fn record_absent(&mut self, page: u8) {
        self.absent.push(page);
    }

    /// Some(true/false) when the board said, None when its page could not be read.
    pub fn implements(&self, cmd: &VendorCommand, set: bool) -> Option<bool> {
        if self.absent.contains(&cmd.page()) {
            return Some(false);
        }
        let map = self.bitmaps.get(&cmd.page())?;
        let n = cmd.number() as usize;
        Some(map[if set { 32 } else { 0 } + (n >> 3)] & (1 << (n & 7)) != 0)
    }

    /// Read every page of the registry through `get(page)`.
    pub fn read(mut get: impl FnMut(u8) -> std::result::Result<Vec<u8>, VcStatus>) -> CommandSet {
        let mut set = CommandSet::default();
        for page in vc::PAGES {
            match get(page.number) {
                Ok(d) => set.record(page.number, &d),
                // A page this build lacks STALLs with VC_ERR_ADDRESS.
                Err(VcStatus::VcAddress) | Err(VcStatus::VcUnknown) => set.record_absent(page.number),
                Err(_) => {}
            }
        }
        set
    }
}

/// `SYS.LAST_RESULT` (8 bytes: u16 id, u8 dir 1 GET / 0 SET, u8 code, u16
/// wValue, u16 reserved), read straight after a STALL. Trusted only when it
/// names the request just sent; otherwise `Error` (refused, reason unknown).
pub fn last_result_status(reply: &[u8], req: &CmdRequest) -> VcStatus {
    if reply.len() < 6 {
        return VcStatus::Error;
    }
    let id = u16::from_le_bytes([reply[0], reply[1]]);
    let value = u16::from_le_bytes([reply[4], reply[5]]);
    let dir = if req.dir == Dir::Get { 1 } else { 0 };
    let status = VcStatus::from_u8(reply[3]);
    if id != req.id() || reply[2] != dir || value != req.w_value || !status.is_vendor_result() {
        return VcStatus::Error;
    }
    status
}

/// The status byte a 1.1.6 write-as-read answered, recovered from the result
/// of the SET that replaced it (`legacy_map.json` `status_families`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyStatusFamily {
    /// PIN_CONFIG_*: 0 success.
    Pin,
    /// PRESET_*: 0 success.
    Preset,
    /// FLASH_OK: 0 success; 1.1.6 never refused these.
    Flash,
    /// A plain acknowledge byte, 1.
    Ack1,
}

/// `PIN_CONFIG_WIRED_ONLY`: a console-only code for VC_ERR_BLOCKED.
pub const PIN_CONFIG_WIRED_ONLY: u8 = 0xFE;

impl LegacyStatusFamily {
    pub fn success(self) -> u8 {
        if self == LegacyStatusFamily::Ack1 { 1 } else { 0 }
    }

    /// The old byte for `status`, or None when the device gave no verdict or
    /// refused for a reason the old protocol had no code for. `overrides` are
    /// the per-command entries of the legacy map.
    pub fn byte(self, status: VcStatus, overrides: &[(VcStatus, u8)]) -> Option<u8> {
        if status == VcStatus::Ok {
            return Some(self.success());
        }
        if let Some(&(_, b)) = overrides.iter().find(|(s, _)| *s == status) {
            return Some(b);
        }
        use VcStatus::*;
        match self {
            LegacyStatusFamily::Pin => match status {
                VcPinInvalid => Some(1),
                VcPinInUse => Some(2),
                VcAddress | VcUnknown | VcUnsupported => Some(3),
                VcState => Some(4),
                VcValue => Some(5),
                VcBlocked => Some(PIN_CONFIG_WIRED_ONLY),
                _ => None,
            },
            LegacyStatusFamily::Preset => match status {
                VcAddress => Some(1),
                VcState => Some(2),
                _ => None,
            },
            LegacyStatusFamily::Flash | LegacyStatusFamily::Ack1 => None,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// Notifications
// ═══════════════════════════════════════════════════════════════════

/// A DSPi Link session id. Notifications carry the session a change is
/// attributed to, so a client drops the echo of its own writes. 0 = unknown.
pub type SessionId = u16;

/// The session a USB host is on its own link (macOS `USBDevice.session`).
pub const USB_SESSION: SessionId = 1;

pub const PARAM_SRC_HOST_SET: u8 = 1;
pub const PARAM_SRC_BULK_SET: u8 = 2;
pub const PARAM_SRC_UDP: u8 = 10;
pub const PARAM_SRC_BLE: u8 = 11;

/// Where an event keeps its ParamSource byte, for the events that carry one.
pub fn attribution_source(packet: &[u8]) -> Option<u8> {
    if packet.len() < 5 {
        return None;
    }
    let off = match packet[1] {
        0x02 | 0x0C => 8, // PARAM_CHANGED, CS_AUX
        0x03 => 4,        // BULK_INVALIDATED
        0x0D => 16,       // RTA_CONFIG
        0x0F | 0x10 => 5, // INPUT_SOURCE_NAME, DEVICE_NAME
        _ => return None,
    };
    packet.get(off).copied()
}

/// The origin of a packet on a link where this host is the only one writing
/// with sources `own_sources`: on USB, HOST_SET and BULK_SET (macOS
/// `USBNotificationReader.attributedOrigin`); a Wi-Fi link would pass UDP and
/// BULK_SET instead. Everything else (GPIO, preset, UAC1, UART, I2C,
/// internal) is someone else's: origin 0.
pub fn attributed_origin(packet: &[u8], session: SessionId, own_sources: &[u8]) -> SessionId {
    match attribution_source(packet) {
        Some(src) if own_sources.contains(&src) => session,
        _ => 0,
    }
}

/// True when `origin` names this transport's own session: the change is the
/// echo of a write already applied locally. Origin 0 is never ours.
pub fn is_own_write(origin: SessionId, session: SessionId) -> bool {
    origin != 0 && origin == session
}

/// Receives the transport's notification packets (verbatim v2 packets,
/// byte 0 = 0x02) with their attributed origin. Implemented by `notify::NotifyHub`.
pub trait NotificationSink: Send + Sync {
    fn deliver(&self, packet: &[u8], origin: SessionId);
    /// Every packet but keep-alives, for the Interrupt Monitor (v1 included).
    fn record(&self, packet: &[u8]);
    /// The endpoint can't be read (None: it can again), for the Interrupt Monitor.
    fn reader_error(&self, _error: Option<&str>) {}
}

/// What the local UI's direct command to a shared board may do (the hub
/// router's checks for session 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalAdmission {
    Run,
    /// Another console holds the hub's device lock.
    Locked,
    /// Answered OK without reaching the board (an analyser STOP while
    /// another console watches).
    AnswerOk,
}

/// The DSPi Link hub sharing a USB board, as the board's transport sees it
/// (macOS: the local UI is session 1 on its own hub). The local UI keeps
/// its direct path to the board; the hub gets every notification with the
/// session that caused it, and has its say over the local UI's commands and
/// lock.
pub trait LinkTap: Send + Sync {
    /// One v2 notification packet and its origin (0: nobody's write).
    fn notification(&self, packet: &[u8], origin: SessionId);
    /// Checks a command of the local UI before it goes to the board.
    fn admit_local(&self, req: &CmdRequest) -> LocalAdmission;
    /// Takes / releases the hub's device lock as the local UI.
    fn acquire_local_lock(&self, timeout: Duration) -> bool;
    fn release_local_lock(&self);
}

// ═══════════════════════════════════════════════════════════════════
// The transport
// ═══════════════════════════════════════════════════════════════════

thread_local! {
    static READS_CAPPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Let this thread's remote reads wait as the UI thread's do (a second at
/// most), for a worker that reads on the UI's behalf: the state read on
/// connecting to a hub or Wi-Fi board, the statistics polls.
pub fn set_reads_capped(on: bool) {
    READS_CAPPED.with(|c| c.set(on));
}

/// Whether this thread's remote reads wait a second at most.
pub fn reads_capped() -> bool {
    READS_CAPPED.with(|c| c.get())
}

/// How the board is reached.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LinkKind {
    /// The board's own USB port, on this machine.
    #[default]
    Usb,
    /// Through a DSPi Link hub (another Console or a bridge).
    Hub,
    /// The board's own Wi-Fi control service.
    Wifi,
    /// The board's own Bluetooth LE control service.
    Ble,
}

/// What a transport can do beyond the basics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransportCaps {
    /// Reached through a hub or over a network.
    pub is_remote: bool,
    /// USB, a hub or Wi-Fi: what a wired-only write may go over.
    pub link: LinkKind,
    /// Retry a timed-out read once after 150 ms (a Link hop may be slow; a
    /// USB timeout means the board is not answering).
    pub retries_timed_out_reads: bool,
}

/// What the command layer needs from a link to one DSPi.
pub trait Transport: Send + Sync {
    /// This transport's own session id, for echo suppression.
    fn session(&self) -> SessionId;

    /// Changes whenever the underlying connection is replaced, so work queued
    /// for one device is not delivered to the next.
    fn generation(&self) -> u64;

    fn is_connected(&self) -> bool;

    /// One request, one attempt, through the protocol gate. A refusal comes
    /// back as its result code (the reason read from SYS.LAST_RESULT under the
    /// same device lock on USB).
    fn exec(&self, req: &CmdRequest) -> std::result::Result<Vec<u8>, VcStatus>;

    /// The whole bulk parameter image (`STORE.ALL_PARAMS`). On USB a chunked
    /// `STORE.ALL_PARAMS_CHUNK` session held under the device lock.
    fn read_bulk(&self, len: usize) -> std::result::Result<Vec<u8>, VcStatus>;

    /// Write a whole bulk image.
    fn write_bulk(&self, blob: &[u8]) -> VcStatus;

    /// [`Transport::exec`] for a DSPi Link hub session reaching this board
    /// through the hub. A link that attributes its own notifications (USB)
    /// records the session as the writer of a SET; others ignore it.
    fn exec_as(&self, req: &CmdRequest, _session: SessionId) -> std::result::Result<Vec<u8>, VcStatus> {
        self.exec(req)
    }

    /// [`Transport::read_bulk`] for a hub session (no local-UI checks).
    fn read_bulk_as(&self, len: usize, _session: SessionId) -> std::result::Result<Vec<u8>, VcStatus> {
        self.read_bulk(len)
    }

    /// [`Transport::write_bulk`] for a hub session, as [`Transport::exec_as`].
    fn write_bulk_as(&self, blob: &[u8], _session: SessionId) -> VcStatus {
        self.write_bulk(blob)
    }

    /// Hand this board's notifications and the local UI's commands to a
    /// DSPi Link hub that shares it (`None` stops). Only a USB board takes
    /// one; others ignore it.
    fn set_link_tap(&self, _tap: Option<Arc<dyn LinkTap>>) {}

    /// Whether this link records writers and attributes notifications
    /// itself (`set_link_tap` then carries each packet's origin).
    fn attributes_writes(&self) -> bool {
        false
    }

    /// The board's protocol generation on this connection.
    fn protocol(&self) -> ProtocolState;

    /// Whether the board implements `cmd` (SYS.PAGE_COMMANDS); None when not known.
    fn implements(&self, cmd: &VendorCommand, set: bool) -> Option<bool>;

    fn caps(&self) -> TransportCaps {
        TransportCaps::default()
    }

    /// Take the hub's exclusive device lock so other sessions' commands
    /// answer LOCKED until `release_lock`. With no hub there is nobody to
    /// lock out (USB).
    fn acquire_lock(&self, _reason: &str, _timeout: Duration) -> bool {
        true
    }
    fn release_lock(&self) {}

    /// Send the old 1.1.6 ENTER_BOOTLOADER to a board classified legacy on
    /// this connection (only a local USB board). `Unsupported` otherwise.
    fn enter_legacy_bootloader(&self) -> VcStatus {
        VcStatus::Unsupported
    }

    /// Re-run the probe on a board whose protocol is still unknown (one
    /// attempt). Transports that learn the protocol elsewhere do nothing.
    fn reprobe(&self) -> ProtocolState {
        self.protocol()
    }

    /// A periodic display read: one attempt the transport may drop rather
    /// than delay. The Wi-Fi link sends it once and gives up after 200 ms,
    /// beside any write it is resending; elsewhere it is `exec`.
    fn exec_poll(&self, req: &CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> {
        self.exec(req)
    }

    /// [`Transport::exec_poll`] for a hub session (no local-UI checks).
    fn exec_poll_as(&self, req: &CmdRequest, session: SessionId) -> std::result::Result<Vec<u8>, VcStatus> {
        self.exec_as(req, session)
    }

    /// Whether `exec_queued` takes writes without blocking the caller (the
    /// Wi-Fi link, whose resends of a lost write take up to ~2.25 s).
    fn queues_writes(&self) -> bool {
        false
    }

    /// Queue a SET and return at once; `done` gets its status later, on
    /// another thread. Writes keep their order. Used only when
    /// `queues_writes` is true.
    fn exec_queued(&self, req: &CmdRequest, done: Box<dyn FnOnce(VcStatus) + Send>) {
        done(status_of(self.exec(req)))
    }
}

// ═══════════════════════════════════════════════════════════════════
// Retry timing, write sequencing, refusals
// ═══════════════════════════════════════════════════════════════════

/// Waits before each resend of a command answered with a retryable status.
pub const RETRY_DELAYS_MS: [u64; 3] = [30, 60, 120];
/// Wait before the one retry of a timed-out read (Link transports only).
pub const TIMED_OUT_READ_DELAY_MS: u64 = 150;

/// Numbers every write per transport generation, command and address, so a
/// resend can tell whether a newer write to the same control has gone out
/// since: the old value must not land after it.
#[derive(Default)]
pub struct WriteSequence {
    latest: Mutex<HashMap<(u64, u16, u16), u64>>,
}

impl WriteSequence {
    pub fn begin(&self, key: (u64, u16, u16)) -> u64 {
        let mut m = self.latest.lock().unwrap();
        let next = m.get(&key).copied().unwrap_or(0).wrapping_add(1);
        m.insert(key, next);
        next
    }

    pub fn is_latest(&self, key: (u64, u16, u16), seq: u64) -> bool {
        self.latest.lock().unwrap().get(&key) == Some(&seq)
    }
}

/// A write the device turned down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorRefusal {
    pub command: u16,
    pub value: u16,
    pub status: VcStatus,
}

impl VendorRefusal {
    /// Worth telling the user: every final refusal, retryable codes included
    /// once their retries ran out. Not a lost link or a lock.
    pub fn is_reportable(&self) -> bool {
        !matches!(self.status, VcStatus::Ok | VcStatus::NoDevice | VcStatus::Locked)
    }

    /// "Device refused a change: <reason>".
    pub fn message(&self) -> String {
        format!("Device refused a change: {}", self.status.reason())
    }

    /// "`PAGE.NAME` (wValue n): <reason>".
    pub fn detail(&self) -> String {
        format!("{} (wValue {}): {}", crate::registry::name_of(self.command), self.value, self.status.reason())
    }
}

struct Waker(extern "C" fn(*mut c_void), *mut c_void);
// SAFETY: the callback is documented as thread-safe; user_data is only handed back.
unsafe impl Send for Waker {}

/// Refused writes waiting for the GUI, newest last. Bounded.
#[derive(Default)]
pub struct RefusalQueue {
    queue: Mutex<VecDeque<VendorRefusal>>,
    /// Where they go instead while a restore collects them for its result.
    collected: Mutex<Option<Vec<VendorRefusal>>>,
    waker: Mutex<Option<Waker>>,
}

impl RefusalQueue {
    const LIMIT: usize = 64;

    /// Record a refusal (only reportable ones are kept) and wake the GUI.
    pub fn post(&self, r: VendorRefusal) {
        if !r.is_reportable() {
            return;
        }
        log::warn!("[VENDOR] {} wValue {} refused: {}", crate::registry::name_of(r.command), r.value, r.status.reason());
        if let Some(list) = self.collected.lock().unwrap().as_mut() {
            list.push(r);
            return;
        }
        {
            let mut q = self.queue.lock().unwrap();
            if q.len() >= Self::LIMIT {
                q.pop_front();
            }
            q.push_back(r);
        }
        if let Some(Waker(cb, user)) = *self.waker.lock().unwrap() {
            cb(user);
        }
    }

    pub fn take(&self) -> Option<VendorRefusal> {
        self.queue.lock().unwrap().pop_front()
    }

    /// Keep refusals back for `take_collected`, or stop doing so.
    pub fn collect(&self, on: bool) {
        *self.collected.lock().unwrap() = on.then(Vec::new);
    }

    pub fn take_collected(&self) -> Vec<VendorRefusal> {
        self.collected.lock().unwrap().as_mut().map(std::mem::take).unwrap_or_default()
    }

    pub fn set_waker(&self, cb: Option<extern "C" fn(*mut c_void)>, user: *mut c_void) {
        *self.waker.lock().unwrap() = cb.map(|cb| Waker(cb, user));
    }
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// A fresh connection generation, unique in this process.
pub fn next_generation() -> u64 {
    NEXT_GENERATION.fetch_add(1, Ordering::SeqCst)
}

// ═══════════════════════════════════════════════════════════════════
// Device: the command layer's handle
// ═══════════════════════════════════════════════════════════════════

/// A cheap handle to the connected board's transport, with the paged
/// command helpers. Clone it into worker threads.
#[derive(Clone)]
pub struct Device {
    pub transport: Arc<dyn Transport>,
    refusals: Arc<RefusalQueue>,
    sequence: Arc<WriteSequence>,
}

impl Device {
    pub fn new(transport: Arc<dyn Transport>, refusals: Arc<RefusalQueue>, sequence: Arc<WriteSequence>) -> Self {
        Self { transport, refusals, sequence }
    }

    pub fn generation(&self) -> u64 {
        self.transport.generation()
    }

    pub fn protocol(&self) -> ProtocolState {
        self.transport.protocol()
    }

    /// Whether the board implements a command; None when not known.
    pub fn implements(&self, cmd: &VendorCommand) -> Option<bool> {
        self.transport.implements(cmd, false)
    }

    pub fn implements_set(&self, cmd: &VendorCommand) -> Option<bool> {
        self.transport.implements(cmd, true)
    }

    /// What the registry says the device would refuse, so a mistake never
    /// costs a bus round trip (macOS `localRefusal`). BULK commands take
    /// 1..bulk_cap bytes, which the registry does not express.
    pub fn local_refusal(cmd: &VendorCommand, dir: Dir, payload_len: usize) -> Option<VcStatus> {
        match crate::registry::lookup(cmd.id) {
            Some(c) if c == cmd => {}
            _ => return Some(VcStatus::VcUnknown),
        }
        match dir {
            Dir::Get => (!cmd.get).then_some(VcStatus::VcDirection),
            Dir::Set => {
                if !cmd.set {
                    return Some(VcStatus::VcDirection);
                }
                if cmd.is_bulk() {
                    return (payload_len == 0).then_some(VcStatus::VcLength);
                }
                (payload_len < cmd.set_min as usize || payload_len > cmd.set_max as usize).then_some(VcStatus::VcLength)
            }
        }
    }

    fn read(&self, cmd: &VendorCommand, value: u16, len: u16, poll: bool) -> std::result::Result<Vec<u8>, VcStatus> {
        if let Some(r) = Self::local_refusal(cmd, Dir::Get, 0) {
            return Err(r);
        }
        // A command this build lacks: answer as the board would, without a transfer.
        if self.transport.implements(cmd, false) == Some(false) {
            return Err(VcStatus::VcUnknown);
        }
        let req = CmdRequest::get(cmd, value, len);
        let exec = |r: &CmdRequest| if poll { self.transport.exec_poll(r) } else { self.transport.exec(r) };
        let mut result = exec(&req);
        for delay in RETRY_DELAYS_MS {
            match result {
                Err(s) if s.is_retryable() => {
                    thread::sleep(Duration::from_millis(delay));
                    result = exec(&req);
                }
                _ => break,
            }
        }
        if !poll && self.transport.caps().retries_timed_out_reads && result == Err(VcStatus::Timeout) {
            thread::sleep(Duration::from_millis(TIMED_OUT_READ_DELAY_MS));
            result = self.transport.exec(&req);
        }
        result
    }

    /// GET a paged command with its registry reply length.
    pub fn get(&self, cmd: &VendorCommand, value: u16) -> Result<Vec<u8>> {
        self.get_len(cmd, value, cmd.reply_len())
    }

    /// GET asking for `len` bytes.
    pub fn get_len(&self, cmd: &VendorCommand, value: u16, len: u16) -> Result<Vec<u8>> {
        Ok(self.read(cmd, value, len, false)?)
    }

    /// GET that must answer at least `min` bytes.
    pub fn get_min(&self, cmd: &VendorCommand, value: u16, min: usize) -> Result<Vec<u8>> {
        let d = self.get(cmd, value)?;
        if d.len() < min {
            return Err(DeviceError::ShortRead { expected: min, actual: d.len() });
        }
        Ok(d)
    }

    pub fn get_u8(&self, cmd: &VendorCommand, value: u16) -> Result<u8> {
        Ok(self.get_min(cmd, value, 1)?[0])
    }

    pub fn get_f32(&self, cmd: &VendorCommand, value: u16) -> Result<f32> {
        let d = self.get_min(cmd, value, 4)?;
        Ok(f32::from_le_bytes([d[0], d[1], d[2], d[3]]))
    }

    /// A periodic display read: one attempt, no retries, the next is due anyway.
    pub fn poll(&self, cmd: &VendorCommand, value: u16, len: u16) -> Result<Vec<u8>> {
        Ok(self.read(cmd, value, len, true)?)
    }

    /// SET that reports its outcome. A write answered with a retryable status
    /// is resent unchanged (30/60/120 ms) unless a newer write to the same
    /// command and address has gone out since, which then carries the intent
    /// and this one reports Ok. `retry: false` is for a caller that resends
    /// itself (the band writer).
    pub fn set(&self, cmd: &VendorCommand, value: u16, data: &[u8], retry: bool) -> VcStatus {
        if let Some(r) = Self::local_refusal(cmd, Dir::Set, data.len()) {
            return r;
        }
        if self.transport.implements(cmd, true) == Some(false) {
            return VcStatus::VcUnknown;
        }
        let req = CmdRequest::set(cmd, value, data);
        if !retry {
            return status_of(self.transport.exec(&req));
        }
        let key = (self.transport.generation(), cmd.id, value);
        let seq = self.sequence.begin(key);
        let mut status = status_of(self.transport.exec(&req));
        for delay in RETRY_DELAYS_MS {
            if !status.is_retryable() {
                break;
            }
            thread::sleep(Duration::from_millis(delay));
            if !self.sequence.is_latest(key, seq) {
                return VcStatus::Ok;
            }
            status = status_of(self.transport.exec(&req));
        }
        status
    }

    /// SET whose refusal is reported to the user (and makes the GUI re-read
    /// the device), for writes the UI has already shown. Returns the status.
    pub fn send(&self, cmd: &VendorCommand, value: u16, data: &[u8]) -> VcStatus {
        if self.transport.queues_writes() {
            return self.send_queued(cmd, value, data);
        }
        let status = self.set(cmd, value, data, true);
        self.report(cmd, value, status);
        status
    }

    /// `send` on a transport that queues writes: Ok once queued; a refusal
    /// is reported when it arrives, and busy answers are resent like `set`
    /// does, unless a newer write to the same control went out meanwhile.
    fn send_queued(&self, cmd: &VendorCommand, value: u16, data: &[u8]) -> VcStatus {
        let refused = Self::local_refusal(cmd, Dir::Set, data.len())
            .or((self.transport.implements(cmd, true) == Some(false)).then_some(VcStatus::VcUnknown));
        if let Some(r) = refused {
            self.report(cmd, value, r);
            return r;
        }
        let key = (self.transport.generation(), cmd.id, value);
        let seq = self.sequence.begin(key);
        queue_write(self.clone(), *cmd, CmdRequest::set(cmd, value, data), key, seq, 0);
        VcStatus::Ok
    }

    /// `send` as a Result, for setters that return one.
    pub fn send_ok(&self, cmd: &VendorCommand, value: u16, data: &[u8]) -> Result<()> {
        match self.send(cmd, value, data) {
            VcStatus::Ok => Ok(()),
            s => Err(s.into()),
        }
    }

    /// Post a refusal of `cmd` to the user.
    pub fn report(&self, cmd: &VendorCommand, value: u16, status: VcStatus) {
        if status != VcStatus::Ok {
            self.refusals.post(VendorRefusal { command: cmd.id, value, status });
        }
    }

    /// The SET that replaced a 1.1.6 write-as-read, answering the old status
    /// byte (None when the device gave no verdict the old protocol could say).
    pub fn legacy_action(&self, cmd: &VendorCommand, value: u16, payload: &[u8], family: LegacyStatusFamily,
                         overrides: &[(VcStatus, u8)]) -> Result<u8> {
        let status = self.set(cmd, value, payload, true);
        match family.byte(status, overrides) {
            Some(b) => Ok(b),
            None => Err(status.into()),
        }
    }

    pub fn read_bulk(&self, len: usize) -> Result<Vec<u8>> {
        Ok(self.transport.read_bulk(len)?)
    }

    pub fn write_bulk(&self, blob: &[u8]) -> Result<()> {
        match self.transport.write_bulk(blob) {
            VcStatus::Ok => Ok(()),
            s => {
                self.report(&vc::STORE::ALL_PARAMS, 0, s);
                Err(s.into())
            }
        }
    }
}

fn queue_write(dev: Device, cmd: VendorCommand, req: CmdRequest, key: (u64, u16, u16), seq: u64, attempt: usize) {
    let transport = Arc::clone(&dev.transport);
    transport.exec_queued(&req.clone(), Box::new(move |status| {
        if status.is_retryable() && attempt < RETRY_DELAYS_MS.len() {
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(RETRY_DELAYS_MS[attempt]));
                if dev.sequence.is_latest(key, seq) {
                    queue_write(dev, cmd, req, key, seq, attempt + 1);
                }
            });
            return;
        }
        dev.report(&cmd, req.w_value, status);
    }));
}

fn status_of(r: std::result::Result<Vec<u8>, VcStatus>) -> VcStatus {
    match r {
        Ok(_) => VcStatus::Ok,
        Err(s) => s,
    }
}

// ═══════════════════════════════════════════════════════════════════
// Tests (mock transports)
// ═══════════════════════════════════════════════════════════════════

#[cfg(test)]
pub(crate) mod mock {
    use super::*;

    /// A scripted transport: answers from a closure, logs every request.
    pub struct MockTransport {
        pub log: Mutex<Vec<CmdRequest>>,
        pub answer: Mutex<Box<dyn FnMut(&CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> + Send>>,
        pub state: Mutex<ProtocolState>,
        pub commands: Mutex<Option<CommandSet>>,
        pub generation: u64,
        pub bulk: Mutex<Vec<u8>>,
        /// What `caps()` answers (USB by default).
        pub caps: Mutex<TransportCaps>,
        /// The device lock: (granted, taken, released)
        pub lock: Mutex<(bool, u32, u32)>,
        /// Take writes like the Wi-Fi link (queued, verdict later)
        pub queues: std::sync::atomic::AtomicBool,
        /// Plugged in
        pub connected: std::sync::atomic::AtomicBool,
    }

    impl MockTransport {
        pub fn new(answer: impl FnMut(&CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> + Send + 'static) -> Arc<Self> {
            Arc::new(Self {
                log: Mutex::new(Vec::new()),
                answer: Mutex::new(Box::new(answer)),
                state: Mutex::new(ProtocolState::Paged { major: 1, minor: 0 }),
                commands: Mutex::new(None),
                generation: next_generation(),
                bulk: Mutex::new(Vec::new()),
                caps: Mutex::new(TransportCaps::default()),
                lock: Mutex::new((true, 0, 0)),
                queues: std::sync::atomic::AtomicBool::new(false),
                connected: std::sync::atomic::AtomicBool::new(true),
            })
        }

        pub fn requests(&self) -> Vec<CmdRequest> {
            self.log.lock().unwrap().clone()
        }
    }

    impl Transport for MockTransport {
        fn session(&self) -> SessionId {
            USB_SESSION
        }
        fn caps(&self) -> TransportCaps {
            *self.caps.lock().unwrap()
        }
        fn acquire_lock(&self, _reason: &str, _timeout: Duration) -> bool {
            let mut l = self.lock.lock().unwrap();
            if l.0 {
                l.1 += 1;
            }
            l.0
        }
        fn release_lock(&self) {
            self.lock.lock().unwrap().2 += 1;
        }
        fn generation(&self) -> u64 {
            self.generation
        }
        fn is_connected(&self) -> bool {
            self.connected.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn exec(&self, req: &CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> {
            if !self.is_connected() {
                return Err(VcStatus::NoDevice);
            }
            self.log.lock().unwrap().push(req.clone());
            let state = *self.state.lock().unwrap();
            if !gate_admits(req, &state) {
                return Err(gate_refusal(&state));
            }
            (self.answer.lock().unwrap())(req)
        }
        fn read_bulk(&self, _len: usize) -> std::result::Result<Vec<u8>, VcStatus> {
            Ok(self.bulk.lock().unwrap().clone())
        }
        /// As the firmware: without WIRE_FLAG_DEVICE only the sound changes.
        fn write_bulk(&self, blob: &[u8]) -> VcStatus {
            use crate::protocol::{BULK_PARAMS_SIZE, OFF_FLAGS, OFF_PRESET_OPTIONS, WIRE_FLAG_DEVICE};
            let mut bulk = self.bulk.lock().unwrap();
            let sound_only = blob.len() == BULK_PARAMS_SIZE && bulk.len() == blob.len() && blob[OFF_FLAGS] as u32 & WIRE_FLAG_DEVICE == 0;
            if sound_only {
                bulk[..OFF_PRESET_OPTIONS].copy_from_slice(&blob[..OFF_PRESET_OPTIONS]);
            } else {
                *bulk = blob.to_vec();
            }
            VcStatus::Ok
        }
        fn protocol(&self) -> ProtocolState {
            *self.state.lock().unwrap()
        }
        fn implements(&self, cmd: &VendorCommand, set: bool) -> Option<bool> {
            self.commands.lock().unwrap().as_ref().and_then(|c| c.implements(cmd, set))
        }
        fn queues_writes(&self) -> bool {
            self.queues.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    pub fn device(t: Arc<MockTransport>) -> (Device, Arc<RefusalQueue>) {
        let q = Arc::new(RefusalQueue::default());
        (Device::new(t, Arc::clone(&q), Arc::new(WriteSequence::default())), q)
    }
}

#[cfg(test)]
mod tests {
    use super::mock::*;
    use super::*;

    fn platform_reply() -> Vec<u8> {
        vec![1, 1, 0x16, 9, 1, 6, 4] // RP2350 1.1.6-beta4
    }

    #[test]
    fn probe_paged_board() {
        let out = run_probe(|r| {
            assert_eq!((r.b_request, r.w_index, r.w_length), (0x10, 0x0102, 16));
            Ok(b"DSPi\x01\x00\x0e\x00\x40\x00\x00\x01\x00\x00\x00\x00".to_vec())
        });
        assert_eq!(out, ProbeOutcome::Paged { major: 1, minor: 0 });
    }

    #[test]
    fn probe_newer_major_is_unsupported() {
        assert_eq!(run_probe(|_| Ok(b"DSPi\x02\x00".to_vec())), ProbeOutcome::Unsupported { major: 2 });
    }

    #[test]
    fn probe_legacy_board_sends_only_the_probe_and_0x7f() {
        let mut seen = Vec::new();
        let out = run_probe(|r| {
            seen.push((r.dir, r.b_request, r.w_index));
            if r.b_request == 0x10 { Err(VcStatus::Error) } else { Ok(platform_reply()) }
        });
        assert!(matches!(out, ProbeOutcome::Legacy(p) if (p.fw_minor, p.fw_patch, p.fw_beta) == (1, 6, 4)));
        assert_eq!(seen, vec![(Dir::Get, 0x10, 0x0102), (Dir::Get, 0x7F, 0x0002)]);
    }

    #[test]
    fn probe_timeout_or_unbacked_stall_is_not_ready() {
        assert_eq!(run_probe(|_| Err(VcStatus::Timeout)), ProbeOutcome::NotReady);
        assert_eq!(run_probe(|_| Err(VcStatus::Error)), ProbeOutcome::NotReady);
        assert_eq!(run_probe(|r| if r.b_request == 0x10 { Err(VcStatus::Error) } else { Ok(vec![1, 2]) }), ProbeOutcome::NotReady);
        assert_eq!(run_probe(|_| Ok(b"XXXX\x01\x00".to_vec())), ProbeOutcome::NotReady);
    }

    #[test]
    fn gate_keeps_paged_requests_off_unprobed_and_legacy_boards() {
        let legacy = ProtocolState::Legacy(PlatformInfo::default());
        let paged = ProtocolState::Paged { major: 1, minor: 0 };
        let probe = CmdRequest::get(&vc::SYS::PROTOCOL_INFO, 0, 16);
        let platform = CmdRequest::get(&vc::SYS::PLATFORM, 0, 7);
        let reset = CmdRequest::set(&vc::STORE::RESET_SOUND, 0, &[]);
        let old_platform = CmdRequest::legacy_get(0x7F, 7);
        let old_boot = CmdRequest::legacy_get(0xF0, 1);
        let old_other = CmdRequest::legacy_get(0x53, 1); // 1.1.6 FACTORY_RESET
        for s in [ProtocolState::Unknown, legacy, paged, ProtocolState::Unsupported { major: 2 }] {
            assert!(gate_admits(&probe, &s));
            assert!(!gate_admits(&old_other, &s));
        }
        assert!(!gate_admits(&platform, &ProtocolState::Unknown));
        assert!(!gate_admits(&platform, &legacy));
        assert!(!gate_admits(&reset, &legacy));
        assert!(gate_admits(&platform, &paged));
        assert!(gate_admits(&old_platform, &ProtocolState::Unknown));
        assert!(!gate_admits(&old_boot, &ProtocolState::Unknown));
        assert!(gate_admits(&old_boot, &legacy));
        assert!(!gate_admits(&old_platform, &paged));
        assert_eq!(gate_refusal(&legacy), VcStatus::Unsupported);
        assert_eq!(gate_refusal(&paged), VcStatus::VcUnknown);
        assert_eq!(gate_refusal(&ProtocolState::Unknown), VcStatus::NoDevice);
    }

    #[test]
    fn last_result_must_name_the_request() {
        let req = CmdRequest::set(&vc::ROUTE::OUTPUT_GAIN, 3, &[0, 0, 0, 0]);
        let rec = |id: u16, dir: u8, code: u8, val: u16| {
            let mut v = id.to_le_bytes().to_vec();
            v.extend([dir, code]);
            v.extend(val.to_le_bytes());
            v.extend([0, 0]);
            v
        };
        assert_eq!(last_result_status(&rec(0x0521, 0, 0x14, 3), &req), VcStatus::VcValue);
        assert_eq!(last_result_status(&rec(0x0521, 1, 0x14, 3), &req), VcStatus::Error);
        assert_eq!(last_result_status(&rec(0x0521, 0, 0x14, 4), &req), VcStatus::Error);
        assert_eq!(last_result_status(&rec(0x0522, 0, 0x14, 3), &req), VcStatus::Error);
        assert_eq!(last_result_status(&rec(0x0521, 0, 0x00, 3), &req), VcStatus::Error);
        assert_eq!(last_result_status(&[1, 2, 3], &req), VcStatus::Error);
    }

    #[test]
    fn command_set_bits() {
        let mut map = vec![0u8; 64];
        map[0x10 >> 3] |= 1 << (0x10 & 7); // GET of number 0x10
        map[32 + (0x21 >> 3)] |= 1 << (0x21 & 7); // SET of number 0x21
        let mut set = CommandSet::default();
        set.record(5, &map);
        set.record_absent(13);
        assert_eq!(set.implements(&vc::ROUTE::MATRIX_ROUTE, false), Some(true));
        assert_eq!(set.implements(&vc::ROUTE::MATRIX_ROUTE, true), Some(false));
        assert_eq!(set.implements(&vc::ROUTE::OUTPUT_GAIN, true), Some(true));
        assert_eq!(set.implements(&vc::RADIO::PRESENCE, false), Some(false));
        assert_eq!(set.implements(&vc::SYS::PLATFORM, false), None);
    }

    #[test]
    fn local_refusals_from_the_registry() {
        assert_eq!(Device::local_refusal(&vc::SYS::PLATFORM, Dir::Set, 1), Some(VcStatus::VcDirection));
        assert_eq!(Device::local_refusal(&vc::SYS::ENTER_BOOTLOADER, Dir::Get, 0), Some(VcStatus::VcDirection));
        assert_eq!(Device::local_refusal(&vc::FILTER::BAND, Dir::Set, 18), Some(VcStatus::VcLength));
        assert_eq!(Device::local_refusal(&vc::FILTER::BAND, Dir::Set, 16), None);
        assert_eq!(Device::local_refusal(&vc::SYS::DEVICE_NAME, Dir::Set, 0), Some(VcStatus::VcLength));
        assert_eq!(Device::local_refusal(&vc::STORE::ALL_PARAMS_CHUNK, Dir::Set, 2048), None);
        let mut fake = vc::SYS::PLATFORM;
        fake.id = 0x0199;
        assert_eq!(Device::local_refusal(&fake, Dir::Get, 0), Some(VcStatus::VcUnknown));
    }

    #[test]
    fn busy_writes_are_resent_then_reported() {
        let mut n = 0;
        let t = MockTransport::new(move |_| {
            n += 1;
            if n < 3 { Err(VcStatus::VcBusy) } else { Ok(vec![]) }
        });
        let (dev, q) = device(Arc::clone(&t));
        assert_eq!(dev.send(&vc::ROUTE::USER_MUTE, 0, &[1]), VcStatus::Ok);
        assert_eq!(t.requests().len(), 3);
        assert!(q.take().is_none());

        let t = MockTransport::new(|_| Err(VcStatus::VcBusy));
        let (dev, q) = device(Arc::clone(&t));
        assert_eq!(dev.send(&vc::ROUTE::USER_MUTE, 0, &[1]), VcStatus::VcBusy);
        assert_eq!(t.requests().len(), 4); // first try + 3 resends
        let r = q.take().unwrap();
        assert_eq!(r.message(), "Device refused a change: the device stayed busy");
        assert_eq!(r.detail(), "ROUTE.USER_MUTE (wValue 0): the device stayed busy");
    }

    #[test]
    fn refusals_are_reported_with_their_reason_and_not_retried() {
        let t = MockTransport::new(|_| Err(VcStatus::VcValue));
        let (dev, q) = device(Arc::clone(&t));
        assert_eq!(dev.send(&vc::ROUTE::OUTPUT_GAIN, 2, &1f32.to_le_bytes()), VcStatus::VcValue);
        assert_eq!(t.requests().len(), 1);
        assert_eq!(q.take().unwrap().message(), "Device refused a change: value out of range");
        // A lost link is not a refusal worth showing
        let t = MockTransport::new(|_| Err(VcStatus::NoDevice));
        let (dev, q) = device(t);
        dev.send(&vc::ROUTE::USER_MUTE, 0, &[0]);
        assert!(q.take().is_none());
    }

    #[test]
    fn a_superseded_retry_gives_way() {
        // The first write is busy; while it waits, a newer write to the same
        // control goes out, so the old one must not be resent.
        let seq = Arc::new(WriteSequence::default());
        let t = MockTransport::new(|r| if r.payload == [1] { Err(VcStatus::VcBusy) } else { Ok(vec![]) });
        let q = Arc::new(RefusalQueue::default());
        let dev = Device::new(Arc::clone(&t) as Arc<dyn Transport>, Arc::clone(&q), Arc::clone(&seq));
        let dev2 = dev.clone();
        let h = thread::spawn(move || dev2.set(&vc::ROUTE::USER_MUTE, 0, &[1], true));
        thread::sleep(Duration::from_millis(10));
        assert_eq!(dev.set(&vc::ROUTE::USER_MUTE, 0, &[0], true), VcStatus::Ok);
        assert_eq!(h.join().unwrap(), VcStatus::Ok);
        let sent: Vec<_> = t.requests().iter().map(|r| r.payload.clone()).collect();
        assert_eq!(sent, vec![vec![1], vec![0]]);
    }

    #[test]
    fn unimplemented_commands_are_refused_without_a_transfer() {
        let t = MockTransport::new(|_| Ok(vec![0]));
        let mut set = CommandSet::default();
        set.record_absent(vc::RADIO::PRESENCE.page());
        *t.commands.lock().unwrap() = Some(set);
        let (dev, _) = device(Arc::clone(&t));
        assert_eq!(dev.get(&vc::RADIO::PRESENCE, 0).unwrap_err().status(), Some(VcStatus::VcUnknown));
        assert!(t.requests().is_empty());
    }

    #[test]
    fn retryable_reads_are_retried_and_polls_are_not_retried_after_timeouts() {
        let mut n = 0;
        let t = MockTransport::new(move |_| {
            n += 1;
            if n == 1 { Err(VcStatus::VcBusy) } else { Ok(vec![7]) }
        });
        let (dev, _) = device(Arc::clone(&t));
        assert_eq!(dev.get_u8(&vc::SYS::CORE1_MODE, 0).unwrap(), 7);
        let t = MockTransport::new(|_| Err(VcStatus::Timeout));
        let (dev, _) = device(Arc::clone(&t));
        assert!(dev.poll(&vc::MEAS::LEVELS, 0, 39).is_err());
        assert_eq!(t.requests().len(), 1);
    }

    #[test]
    fn legacy_status_families() {
        use VcStatus::*;
        let pin = LegacyStatusFamily::Pin;
        assert_eq!(pin.byte(Ok, &[]), Some(0));
        assert_eq!(pin.byte(VcPinInUse, &[]), Some(2));
        assert_eq!(pin.byte(VcBlocked, &[]), Some(PIN_CONFIG_WIRED_ONLY));
        assert_eq!(pin.byte(VcState, &[(VcState, 3)]), Some(3));
        assert_eq!(pin.byte(Timeout, &[]), None);
        assert_eq!(LegacyStatusFamily::Preset.byte(VcAddress, &[]), Some(1));
        assert_eq!(LegacyStatusFamily::Ack1.byte(Ok, &[]), Some(1));
        assert_eq!(LegacyStatusFamily::Flash.byte(Error, &[]), None);
    }

    #[test]
    fn usb_origin_attribution() {
        let mut p = vec![2, 0x02, 0, 1, 0, 0, 4, 0, 1, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(attributed_origin(&p, USB_SESSION, &[1, 2]), USB_SESSION);
        p[8] = 2;
        assert_eq!(attributed_origin(&p, USB_SESSION, &[1, 2]), USB_SESSION);
        p[8] = 7; // UAC1: the OS volume slider
        assert_eq!(attributed_origin(&p, USB_SESSION, &[1, 2]), 0);
        p[8] = 10; // UDP: ours on a Wi-Fi link, someone else's on USB
        assert_eq!(attributed_origin(&p, USB_SESSION, &[1, 2]), 0);
        assert_eq!(attributed_origin(&p, 5, &[PARAM_SRC_UDP, 2]), 5);
        let bulk_inval = [2, 0x03, 0, 9, 1, 0, 0, 0];
        assert_eq!(attributed_origin(&bulk_inval, USB_SESSION, &[1, 2]), USB_SESSION);
        let preset_loaded = [2, 0x04, 0, 9, 1, 0, 0, 0];
        assert_eq!(attributed_origin(&preset_loaded, USB_SESSION, &[1, 2]), 0);
        assert!(!is_own_write(0, 0));
        assert!(is_own_write(1, 1));
    }
}
