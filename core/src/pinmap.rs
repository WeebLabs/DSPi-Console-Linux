//! Pin availability reported by the board: a port of the macOS Console's
//! `PinAvailability.swift` (wire decoding), `PinMap.swift` (the per-connection
//! store), `PinOwnership.swift` (owner names and messages) and the row model
//! of `PinPicker.swift`.
//!
//! The device owns every pin rule (firmware pin_availability_query_spec.md).
//! `SYS.PIN_STATE` and `SYS.PIN_CLAIMS` are read whenever the pin generation
//! may have moved; the per-function availability GETs (about 23 on RP2350)
//! only while a pin view is on screen. The claim list is for display only:
//! which pins a function may take always comes from its availability reply.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::registry::{vc, VendorCommand};
use crate::transport::{DeviceError, VcStatus};
use crate::DspiCore;

// ═══════════════════════════════════════════════════════════════════
// Wire format (spec section 8)
// ═══════════════════════════════════════════════════════════════════

/// Wire-stable pin function IDs (spec 4.1, firmware `vendor/vc_pins.h`).
/// 2 is retired (the removed PDM output).
/// cbindgen:ignore
pub mod function {
    /// Index = output slot.
    pub const OUTPUT: u8 = 1;
    /// Index 0 master or unified pair, 1 slave pair; role 1 = LRCLK.
    pub const I2S_CLOCK: u8 = 3;
    pub const MCK: u8 = 4;
    pub const ADAT_TX: u8 = 5;
    pub const ADAT_RX: u8 = 6;
    /// Index = S/PDIF input.
    pub const SPDIF_RX: u8 = 7;
    /// Index = stereo pair.
    pub const I2S_RX: u8 = 8;
    pub const DAC_MUTE: u8 = 9;
    /// Role 0 TX, 1 RX.
    pub const UART_CTRL: u8 = 10;
    /// Role 0 SDA, 1 SCL.
    pub const I2C_CTRL: u8 = 11;
    /// Index = binding slot.
    pub const CONTROL_SURFACE: u8 = 12;
    /// Index = output slot; role 0 left, 1 right (one PWM slice).
    pub const PWM_OUT: u8 = 13;
    /// The Pico W's radio chip: fixed pins, no command.
    pub const RADIO: u8 = 14;

    /// Every function this console names, in id order.
    pub const ALL: [u8; 13] = [OUTPUT, I2S_CLOCK, MCK, ADAT_TX, ADAT_RX, SPDIF_RX, I2S_RX, DAC_MUTE,
                               UART_CTRL, I2C_CTRL, CONTROL_SURFACE, PWM_OUT, RADIO];
}

/// The Overview groups claims by this (macOS `PinFunction.role`).
pub fn function_group(f: u8) -> &'static str {
    use function::*;
    match f {
        OUTPUT | PWM_OUT | ADAT_TX => "output",
        I2S_CLOCK | MCK => "clock",
        ADAT_RX | SPDIF_RX | I2S_RX => "input",
        UART_CTRL | I2C_CTRL | CONTROL_SURFACE => "control",
        _ => "other",
    }
}

/// Flag bits of an availability reply header (spec 8.2).
/// cbindgen:ignore
pub mod flags {
    /// The function is in use, live or pending. CS: the slot's binding is active.
    pub const IN_USE: u8 = 0x01;
    /// Role 0 implies a second pin at +1 (the I2S clock pair: LRCLK = BCK + 1).
    pub const PAIR_PLUS_ONE: u8 = 0x02;
    /// No pin assigned. CS: the slot's current type is not the type asked about.
    pub const UNASSIGNED: u8 = 0x04;
    /// The current pins are all free, so a start would not be refused on pins.
    pub const START_OK: u8 = 0x08;
}

/// `VC_ERR_BUSY` as it appears in an availability reply's status byte.
/// cbindgen:ignore
pub const STATUS_BUSY: u8 = 0x17;
/// `VC_ERR_STATE`: the SET would be refused whatever pin is sent.
/// cbindgen:ignore
pub const STATUS_STATE: u8 = 0x18;
/// `CS_STATUS_BUSY` (firmware control_surfaces.h): a Control Surfaces
/// revert is running.
/// cbindgen:ignore
pub const CS_STATUS_BUSY: u8 = 0x1B;

const HEADER: usize = 8;
/// `CS.BINDING_PIN_AVAIL` is always this long: four mask pairs laid out for
/// G = 2, R = 2, then the button-shareable mask.
/// cbindgen:ignore
pub const CS_REPLY_SIZE: usize = 80;
/// Large enough for any reply (the XPORT ones are 72 bytes).
const MAX_REPLY: u16 = 80;
const PIN_STATE_SIZE: u16 = 24;
/// `VC_REPLY_MAX`; the claim list is shorter whenever there are fewer claims.
pub(crate) const CLAIMS_REQUEST: u16 = 256;

fn u16_at(d: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([d[o], d[o + 1]])
}
fn u32_at(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}
fn u64_at(d: &[u8], o: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&d[o..o + 8]);
    u64::from_le_bytes(b)
}

fn bit(pin: u8) -> u64 {
    if pin < 64 { 1u64 << pin } else { 0 }
}

/// The GPIOs of a mask, in pin order.
pub fn pins_in(mask: u64) -> Vec<u8> {
    (0..64u8).filter(|&p| mask & (1u64 << p) != 0).collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaskPair {
    /// GPIOs the function could ever use in this role.
    pub valid: u64,
    /// The subset of `valid` no other function claims now.
    pub free: u64,
}

/// One availability reply. `status` is a `VC_ERR_*` code for every family
/// except Control Surfaces, whose replies carry a `CS_STATUS_*` code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PinAvailability {
    pub status: u8,
    pub flags: u8,
    pub generation: u32,
    /// `masks[group][role]`.
    pub masks: Vec<Vec<MaskPair>>,
    /// Pins held only by other button bindings (Control Surfaces only).
    pub shareable: u64,
}

impl PinAvailability {
    /// Decode a non-CS reply; the length is checked against the header's own
    /// group and role counts, not a fixed size.
    pub fn decode(d: &[u8]) -> Option<Self> {
        Self::decode_layout(d, false)
    }

    /// Decode a `CS.BINDING_PIN_AVAIL` reply.
    pub fn decode_cs(d: &[u8]) -> Option<Self> {
        Self::decode_layout(d, true)
    }

    fn decode_layout(d: &[u8], cs: bool) -> Option<Self> {
        if d.len() < HEADER {
            return None;
        }
        let (groups, roles) = (d[2] as usize, d[3] as usize);
        if !(1..=2).contains(&groups) || roles > 2 {
            return None;
        }
        if cs {
            if d.len() < CS_REPLY_SIZE {
                return None;
            }
        } else if roles < 1 || d.len() < HEADER + 16 * groups * roles {
            return None;
        }
        // The CS layout always reserves two roles per group
        let stride = if cs { 2 } else { roles };
        let masks = (0..groups)
            .map(|g| {
                (0..roles)
                    .map(|r| {
                        let o = HEADER + 16 * (g * stride + r);
                        MaskPair { valid: u64_at(d, o), free: u64_at(d, o + 8) }
                    })
                    .collect()
            })
            .collect();
        Some(Self { status: d[0], flags: d[1], generation: u32_at(d, 4), masks,
                    shareable: if cs { u64_at(d, 72) } else { 0 } })
    }

    pub fn group_count(&self) -> usize {
        self.masks.len()
    }
    pub fn role_count(&self) -> usize {
        self.masks.first().map_or(0, |g| g.len())
    }
    pub fn has(&self, f: u8) -> bool {
        self.flags & f != 0
    }

    fn mask(&self, group: usize, role: usize) -> Option<MaskPair> {
        self.masks.get(group).and_then(|g| g.get(role)).copied()
    }

    fn union(&self, role: usize, free: bool) -> u64 {
        self.masks.iter().filter_map(|g| g.get(role)).fold(0, |m, p| m | if free { p.free } else { p.valid })
    }

    /// Whether `pin` is valid for `role` in any group.
    pub fn is_valid(&self, pin: u8, role: usize) -> bool {
        self.union(role, false) & bit(pin) != 0
    }
    /// Whether `pin` is free for `role` in any group.
    pub fn is_free(&self, pin: u8, role: usize) -> bool {
        self.union(role, true) & bit(pin) != 0
    }
    pub fn is_shareable(&self, pin: u8) -> bool {
        self.shareable & bit(pin) != 0
    }
    /// The group whose `role` mask holds `pin` as valid, if any.
    pub fn group_of(&self, pin: u8, role: usize) -> Option<usize> {
        (0..self.masks.len()).find(|&g| self.mask(g, role).is_some_and(|m| m.valid & bit(pin) != 0))
    }
    /// Valid pins for `role`, in pin order, across groups.
    pub fn valid_pins(&self, role: usize) -> Vec<u8> {
        pins_in(self.union(role, false))
    }
    /// Free pins for `role`, in pin order, across groups.
    pub fn free_pins(&self, role: usize) -> Vec<u8> {
        pins_in(self.union(role, true))
    }
    /// Free pins for `role` within one group.
    pub fn free_pins_in(&self, role: usize, group: usize) -> Vec<u8> {
        pins_in(self.mask(group, role).map_or(0, |m| m.free))
    }
    /// Whether `a` (role 0) and `b` (role 1) are both valid in one group.
    pub fn pair_valid(&self, a: u8, b: u8) -> bool {
        self.masks.iter().any(|g| g.len() >= 2 && g[0].valid & bit(a) != 0 && g[1].valid & bit(b) != 0)
    }
}

/// `SYS.PIN_STATE` (24 bytes, spec 8.3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PinStateReply {
    pub generation: u32,
    pub gpio_count: u8,
    pub claim_count: u8,
    /// Bit n set: the last restore replaced function n's pins or switched it off.
    pub substituted: u16,
    /// GPIOs that exist and are assignable to at least one function.
    pub gpio_mask: u64,
}

impl PinStateReply {
    pub fn decode(d: &[u8]) -> Option<Self> {
        (d.len() >= PIN_STATE_SIZE as usize).then(|| Self {
            generation: u32_at(d, 0),
            gpio_count: d[4],
            claim_count: d[5],
            substituted: u16_at(d, 6),
            gpio_mask: u64_at(d, 8),
        })
    }

    /// The known functions the last restore replaced, in id order.
    pub fn substituted_functions(&self) -> Vec<u8> {
        function::ALL.iter().copied().filter(|&f| self.substituted & (1u16 << f) != 0).collect()
    }

    pub fn gpios(&self) -> Vec<u8> {
        pins_in(self.gpio_mask)
    }
}

/// One entry of `SYS.PIN_CLAIMS` (spec 8.4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PinClaim {
    pub gpio: u8,
    /// Raw function ID; an ID this console does not know still lists.
    pub function: u8,
    pub index: u8,
    /// False for the stored pin of a function that is not in use (blocks nothing).
    pub active: bool,
    pub role: u8,
    /// Binding type for a Control Surfaces claim, 0 otherwise.
    pub cs_type: u8,
}

impl PinClaim {
    /// Whether this claim belongs to `function` at `index`. A slot's data pin
    /// and its PWM pair are one owner, as the device judges them.
    pub fn is_owned_by(&self, function: u8, index: u8) -> bool {
        if self.index != index {
            return false;
        }
        let slot = |f: u8| f == function::OUTPUT || f == function::PWM_OUT;
        if slot(function) {
            return slot(self.function);
        }
        self.function == function
    }
}

/// `SYS.PIN_CLAIMS`: (generation, claims).
pub fn decode_claims(d: &[u8]) -> Option<(u32, Vec<PinClaim>)> {
    if d.len() < 8 {
        return None;
    }
    let n = d[4] as usize;
    if d.len() < 8 + 4 * n {
        return None;
    }
    let claims = (0..n)
        .map(|i| {
            let o = 8 + 4 * i;
            let meta = d[o + 3];
            PinClaim { gpio: d[o], function: d[o + 1], index: d[o + 2], active: meta & 3 == 0,
                       role: (meta >> 2) & 3, cs_type: meta >> 4 }
        })
        .collect();
    Some((u32_at(d, 0), claims))
}

// ═══════════════════════════════════════════════════════════════════
// Queries and the store (macOS PinMap.swift)
// ═══════════════════════════════════════════════════════════════════

/// One availability query, by function and address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AvailKey {
    /// Output pin by `OUTPUT.PIN` index.
    Output(u8),
    /// PWM pair of an output slot.
    Pwm(u8),
    /// 0 master or unified pair, 1 slave pair.
    Bck(u8),
    Mck,
    SpdifRx(u8),
    I2sRx(u8),
    DacMute,
    AdatTx,
    AdatRx,
    Uart,
    I2c,
}

impl AvailKey {
    pub fn command(self) -> &'static VendorCommand {
        match self {
            AvailKey::Output(_) => &vc::OUTPUT::PIN_AVAIL,
            AvailKey::Pwm(_) => &vc::OUTPUT::PWM_PIN_AVAIL,
            AvailKey::Bck(_) => &vc::CLOCK::I2S_BCK_PIN_AVAIL,
            AvailKey::Mck => &vc::CLOCK::MCK_PIN_AVAIL,
            AvailKey::SpdifRx(_) => &vc::INPUT::SPDIF_RX_PIN_AVAIL,
            AvailKey::I2sRx(_) => &vc::INPUT::I2S_RX_PIN_AVAIL,
            AvailKey::DacMute => &vc::OUTPUT::DAC_MUTE_PIN_AVAIL,
            AvailKey::AdatTx => &vc::OUTPUT::ADAT_TX_PIN_AVAIL,
            AvailKey::AdatRx => &vc::INPUT::ADAT_RX_PIN_AVAIL,
            AvailKey::Uart => &vc::XPORT::UART_PIN_AVAIL,
            AvailKey::I2c => &vc::XPORT::I2C_PIN_AVAIL,
        }
    }

    pub fn address(self) -> u16 {
        match self {
            AvailKey::Output(i) | AvailKey::Pwm(i) | AvailKey::Bck(i) | AvailKey::SpdifRx(i) | AvailKey::I2sRx(i) => i as u16,
            _ => 0,
        }
    }

    /// The name the front end uses ("output:0", "mck", ...).
    pub fn name(self) -> String {
        match self {
            AvailKey::Output(i) => format!("output:{i}"),
            AvailKey::Pwm(i) => format!("pwm:{i}"),
            AvailKey::Bck(i) => format!("bck:{i}"),
            AvailKey::Mck => "mck".into(),
            AvailKey::SpdifRx(i) => format!("spdif:{i}"),
            AvailKey::I2sRx(i) => format!("i2s:{i}"),
            AvailKey::DacMute => "dac".into(),
            AvailKey::AdatTx => "adatTx".into(),
            AvailKey::AdatRx => "adatRx".into(),
            AvailKey::Uart => "uart".into(),
            AvailKey::I2c => "i2c".into(),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let (head, index) = match s.split_once(':') {
            Some((h, i)) => (h, Some(i.parse::<u8>().ok()?)),
            None => (s, None),
        };
        Some(match (head, index) {
            ("output", Some(i)) => AvailKey::Output(i),
            ("pwm", Some(i)) => AvailKey::Pwm(i),
            ("bck", Some(i)) => AvailKey::Bck(i),
            ("spdif", Some(i)) => AvailKey::SpdifRx(i),
            ("i2s", Some(i)) => AvailKey::I2sRx(i),
            ("mck", None) => AvailKey::Mck,
            ("dac", None) => AvailKey::DacMute,
            ("adatTx", None) => AvailKey::AdatTx,
            ("adatRx", None) => AvailKey::AdatRx,
            ("uart", None) => AvailKey::Uart,
            ("i2c", None) => AvailKey::I2c,
            _ => return None,
        })
    }
}

/// What the board shape says to sweep (macOS `PinMapShape`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PinMapShape {
    pub pin_outputs: u8,
    pub spdif_inputs: u8,
    pub i2s_pairs: u8,
    /// Binding types the caps table offers that take pins.
    pub cs_types: Vec<u8>,
}

impl PinMapShape {
    pub fn keys(&self) -> Vec<AvailKey> {
        let mut k: Vec<AvailKey> = (0..self.pin_outputs).map(AvailKey::Output).collect();
        k.extend((0..self.pin_outputs).map(AvailKey::Pwm));
        k.extend([AvailKey::Bck(0), AvailKey::Bck(1), AvailKey::Mck]);
        k.extend((0..self.spdif_inputs).map(AvailKey::SpdifRx));
        k.extend((0..self.i2s_pairs).map(AvailKey::I2sRx));
        k.extend([AvailKey::DacMute, AvailKey::AdatTx, AvailKey::AdatRx, AvailKey::Uart, AvailKey::I2c]);
        k
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PinSupport {
    #[default]
    Unknown,
    Supported,
    /// The firmware predates the queries: pin changes need a firmware update.
    Absent,
    /// A DSPi Link hub refused the reads.
    Denied,
    /// The device refused the read for another reason.
    Failed,
}

/// One consistent picture of the device's pin map.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PinMapSnapshot {
    pub support: PinSupport,
    pub state: Option<PinStateReply>,
    pub claims: Vec<PinClaim>,
    pub avail: BTreeMap<AvailKey, PinAvailability>,
    /// By (slot, type).
    pub cs: BTreeMap<(u8, u8), PinAvailability>,
    /// Pin generation the availability entries were read at; None when never swept.
    pub swept_generation: Option<u32>,
}

impl PinMapSnapshot {
    pub fn pin_generation(&self) -> Option<u32> {
        self.state.map(|s| s.generation)
    }
    pub fn claims_on(&self, pin: u8) -> impl Iterator<Item = &PinClaim> {
        self.claims.iter().filter(move |c| c.gpio == pin)
    }
}

/// The per-connection store. The front end counts watchers (pin views on
/// screen) and asks for refreshes; it schedules the retries this answers.
#[derive(Debug, Clone, Default)]
pub struct PinMapStore {
    pub snapshot: PinMapSnapshot,
    watchers: u32,
    cs_watchers: BTreeMap<u8, u32>,
    /// S/PDIF inputs this build has (INPUT.SPDIF_RX_CONFIG byte 0), read once
    /// per connection.
    pub(crate) spdif_limit: Option<u8>,
}

/// `dspi_pin_map_refresh` result bits.
pub const PINMAP_CHANGED: u32 = 1;
/// A BUSY answer: retry shortly (macOS: 0.25 s, at most 20 times).
pub const PINMAP_RETRY_SOON: u32 = 2;
/// A lock or timeout: keep the old data, retry later (macOS: 2 s, at most 5 times).
pub const PINMAP_RETRY_LATER: u32 = 4;

/// How many times a sweep reruns when the generation moves under it.
const MAX_RERUNS: u32 = 3;

enum Outcome {
    Updated(PinMapSnapshot, bool),
    Deferred,
    Gone,
    Unchanged,
}

/// Statuses that end a sweep early and keep the cached data.
fn is_transient(s: VcStatus) -> bool {
    matches!(s, VcStatus::Locked | VcStatus::Timeout | VcStatus::RateLimited | VcStatus::VcBusy | VcStatus::Busy)
}

fn status_of(e: &DeviceError) -> VcStatus {
    e.status().unwrap_or(VcStatus::Error)
}

impl PinMapStore {
    pub fn reset(&mut self) {
        self.snapshot = PinMapSnapshot::default();
        self.spdif_limit = None;
    }
    pub fn is_watched(&self) -> bool {
        self.watchers > 0 || !self.cs_watchers.is_empty()
    }
    pub fn watch(&mut self, on: bool) {
        self.watchers = if on { self.watchers + 1 } else { self.watchers.saturating_sub(1) };
    }
    pub fn watch_cs(&mut self, slot: u8, on: bool) {
        let n = self.cs_watchers.get(&slot).copied().unwrap_or(0);
        if on {
            self.cs_watchers.insert(slot, n + 1);
        } else if n <= 1 {
            self.cs_watchers.remove(&slot);
        } else {
            self.cs_watchers.insert(slot, n - 1);
        }
    }
}

impl DspiCore {
    /// The S/PDIF inputs this build has, as last read (4 before the first read).
    pub fn pin_spdif_limit(&self) -> u8 {
        self.pin_map.spdif_limit.unwrap_or(4)
    }

    /// Re-read what may have changed (macOS `PinMap.requestRefresh` and
    /// `run`). `force` re-reads even when the pin generation looks
    /// unchanged. Returns `PINMAP_*` bits.
    pub fn refresh_pin_map(&mut self, force: bool) -> u32 {
        let Some(read) = self.pin_map_read(force) else { return 0 };
        let done = read.run();
        self.adopt_pin_map(done)
    }

    /// The parts of a refresh, for a worker: `run` reads without the core,
    /// `adopt_pin_map` puts the answer in.
    pub(crate) fn pin_map_read(&self, force: bool) -> Option<PinMapRead> {
        let dev = self.dev().ok()?;
        Some(PinMapRead {
            connection: dev.generation(),
            dev,
            force,
            sweep: self.pin_map.watchers > 0,
            cs_slots: self.pin_map.cs_watchers.keys().copied().collect(),
            // macOS `pinMapShape`; the S/PDIF inputs are asked for once
            spdif_limit: self.pin_map.spdif_limit,
            shape: PinMapShape {
                pin_outputs: self.state.num_pin_outputs.min(crate::types::MAX_PHYSICAL_OUTPUTS as u8),
                spdif_inputs: 0,
                i2s_pairs: if self.state.platform_id == 1 { 4 } else { 1 },
                cs_types: (1..self.cs.types.len()).filter(|&t| self.cs.types[t].1 > 0).map(|t| t as u8).collect(),
            },
            previous: self.pin_map.snapshot.clone(),
        })
    }

    pub(crate) fn adopt_pin_map(&mut self, done: PinMapDone) -> u32 {
        if self.dev().map(|d| d.generation()).ok() != Some(done.connection) {
            return 0;
        }
        self.pin_map.spdif_limit = Some(done.spdif_limit);
        match done.outcome {
            Outcome::Updated(snap, busy) => {
                let mut r = 0;
                if snap != self.pin_map.snapshot {
                    self.pin_map.snapshot = snap;
                    r |= PINMAP_CHANGED;
                }
                if busy {
                    r |= PINMAP_RETRY_SOON;
                }
                r
            }
            Outcome::Deferred => PINMAP_RETRY_LATER,
            Outcome::Gone | Outcome::Unchanged => 0,
        }
    }
}

pub(crate) struct PinMapRead {
    dev: crate::transport::Device,
    connection: u64,
    force: bool,
    sweep: bool,
    cs_slots: Vec<u8>,
    spdif_limit: Option<u8>,
    shape: PinMapShape,
    previous: PinMapSnapshot,
}

pub(crate) struct PinMapDone {
    connection: u64,
    spdif_limit: u8,
    outcome: Outcome,
}

impl PinMapRead {
    pub(crate) fn run(mut self) -> PinMapDone {
        let spdif_limit = self.spdif_limit.unwrap_or_else(|| crate::pinio::spdif_input_limit(&self.dev) as u8);
        self.shape.spdif_inputs = spdif_limit.max(1);
        let outcome = run_refresh(&self.dev, self.force, self.sweep, &self.cs_slots, &self.shape, self.previous);
        PinMapDone { connection: self.connection, spdif_limit, outcome }
    }
}

/// One refresh (macOS `PinMap.run`), against `dev`.
fn run_refresh(dev: &crate::transport::Device, force: bool, sweep: bool, cs_slots: &[u8], shape: &PinMapShape,
               previous: PinMapSnapshot) -> Outcome {
    let mut snap = previous;
    let mut rerun = 0;
    loop {
        // 1. Generation, GPIO set and substitutions
        let state = match dev.get_len(&vc::SYS::PIN_STATE, 0, PIN_STATE_SIZE) {
            Ok(d) => match PinStateReply::decode(&d) {
                Some(s) => s,
                None => return Outcome::Deferred,
            },
            Err(e) => {
                let s = status_of(&e);
                return match s {
                    VcStatus::VcUnknown | VcStatus::VcDirection => {
                        Outcome::Updated(PinMapSnapshot { support: PinSupport::Absent, ..Default::default() }, false)
                    }
                    VcStatus::Denied => {
                        Outcome::Updated(PinMapSnapshot { support: PinSupport::Denied, ..Default::default() }, false)
                    }
                    VcStatus::NoDevice => Outcome::Gone,
                    s if is_transient(s) => Outcome::Deferred,
                    // Any other refusal: the pickers say the map is unavailable,
                    // and it is tried once more shortly
                    _ => Outcome::Updated(PinMapSnapshot { support: PinSupport::Failed, ..Default::default() }, true),
                };
            }
        };

        let moved = force || snap.pin_generation() != Some(state.generation);
        let need_sweep = sweep && (moved || snap.swept_generation != Some(state.generation));
        let need_cs = !cs_slots.is_empty()
            && (moved || cs_slots.iter().any(|&slot| !shape.cs_types.iter().all(|&t| snap.cs.contains_key(&(slot, t)))));
        if !moved && !need_sweep && !need_cs && snap.support == PinSupport::Supported {
            return Outcome::Unchanged;
        }
        snap.support = PinSupport::Supported;
        snap.state = Some(state);
        let mut busy = false;
        let mut mismatch = false;

        // 2. Owners. BUSY while a Control Surfaces revert holds two sets of
        // bindings: keep the old list and retry
        if moved || snap.claims.is_empty() {
            match dev.get_len(&vc::SYS::PIN_CLAIMS, 0, CLAIMS_REQUEST) {
                Ok(d) => {
                    if let Some((generation, claims)) = decode_claims(&d) {
                        snap.claims = claims;
                        if generation != state.generation {
                            mismatch = true;
                        }
                    }
                }
                Err(e) => match status_of(&e) {
                    VcStatus::VcBusy => busy = true,
                    VcStatus::NoDevice => return Outcome::Gone,
                    s if is_transient(s) => return Outcome::Deferred,
                    _ => {}
                },
            }
        }

        // 3. Availability, only while watched
        if need_sweep {
            let mut avail = BTreeMap::new();
            for key in shape.keys() {
                match dev.get_len(key.command(), key.address(), MAX_REPLY) {
                    Ok(d) => {
                        let Some(a) = PinAvailability::decode(&d) else { continue };
                        if a.status == STATUS_BUSY {
                            busy = true;
                        }
                        if a.generation != state.generation {
                            mismatch = true;
                        }
                        avail.insert(key, a);
                    }
                    Err(e) => match status_of(&e) {
                        VcStatus::NoDevice => return Outcome::Gone,
                        // A command or address this build lacks is simply absent
                        s if is_transient(s) => return Outcome::Deferred,
                        _ => {}
                    },
                }
            }
            snap.avail = avail;
            snap.swept_generation = Some(state.generation);
        } else if moved {
            // Stale answers must not outlive the generation they describe
            snap.avail.clear();
            snap.swept_generation = None;
        }

        // 4. Control Surfaces, every offered type of each watched slot
        if moved {
            snap.cs.clear();
        }
        for &slot in cs_slots {
            for &t in &shape.cs_types {
                let value = (t as u16) << 8 | slot as u16;
                match dev.get_len(&vc::CS::BINDING_PIN_AVAIL, value, CS_REPLY_SIZE as u16) {
                    Ok(d) => {
                        let Some(a) = PinAvailability::decode_cs(&d) else { continue };
                        if a.status == CS_STATUS_BUSY {
                            busy = true;
                        }
                        if a.generation != state.generation {
                            mismatch = true;
                        }
                        snap.cs.insert((slot, t), a);
                    }
                    Err(e) => match status_of(&e) {
                        VcStatus::NoDevice => return Outcome::Gone,
                        s if is_transient(s) => return Outcome::Deferred,
                        _ => {}
                    },
                }
            }
        }

        // The map moved mid-sweep: read it all again so one snapshot never
        // mixes two generations
        if mismatch {
            if rerun < MAX_RERUNS {
                rerun += 1;
                snap.swept_generation = None;
                // Forced: the claims and CS answers are re-read too
                return_if_rerun(&mut snap);
                continue;
            }
            snap.swept_generation = None;
            return Outcome::Updated(snap, true);
        }
        return Outcome::Updated(snap, busy);
    }
}

/// A rerun reads everything again: forget the generation so `moved` holds.
fn return_if_rerun(snap: &mut PinMapSnapshot) {
    snap.state = None;
}

// ═══════════════════════════════════════════════════════════════════
// Owners, picker rows and messages (macOS PinOwnership / PinPicker)
// ═══════════════════════════════════════════════════════════════════

/// How a picker treats pins another function holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerMode {
    /// The function is in use (or will be once applied): held pins are shown disabled.
    Claim,
    /// The function is off: any valid pin can be stored, held ones are marked.
    Store,
}

/// One row of a pin menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinChoice {
    pub pin: u8,
    /// False: shown, but it cannot be picked.
    pub enabled: bool,
    /// Who holds the pin, or why it is unavailable; None for a free pin.
    pub note: Option<String>,
}

/// Names for owners and functions; the board facts the names depend on.
#[derive(Debug, Clone, Copy)]
pub struct Namer {
    /// S/PDIF inputs this build has (macOS `spdifInputCount`).
    pub spdif_inputs: u8,
    /// I2S input pairs this build has (macOS `i2sMaxPairs`).
    pub i2s_pairs: u8,
}

impl Namer {
    /// The name pickers and messages use for a claim's owner (macOS `ownerName`).
    pub fn owner_name(&self, c: &PinClaim) -> String {
        use function::*;
        let i = c.index as u32 + 1;
        match c.function {
            OUTPUT => format!("Output {i}"),
            PWM_OUT => format!("Output {i} PWM {}", if c.role == 1 { "R" } else { "L" }),
            I2S_CLOCK => match (c.index, c.role == 1) {
                (0, false) => "I2S BCK".into(),
                (0, true) => "I2S LRCLK".into(),
                (_, false) => "I2S Slave BCK".into(),
                (_, true) => "I2S Slave LRCLK".into(),
            },
            MCK => "I2S MCK".into(),
            ADAT_TX => "ADAT Output".into(),
            ADAT_RX => "ADAT Input".into(),
            SPDIF_RX => if self.spdif_inputs > 1 { format!("S/PDIF {i} RX") } else { "S/PDIF RX".into() },
            I2S_RX => if self.i2s_pairs > 1 { format!("I2S RX {i}") } else { "I2S RX".into() },
            DAC_MUTE => "DAC Mute".into(),
            UART_CTRL => "UART Control".into(),
            I2C_CTRL => "I2C Control".into(),
            CONTROL_SURFACE => format!("Control Surface {i}"),
            RADIO => "Wireless Radio".into(),
            f => format!("Function {f}"),
        }
    }

    /// Active owners of `pin` in `claims`, other than `exclude` (function,
    /// index), joined for display (macOS `pinOwner`).
    pub fn owner_of(&self, claims: &[PinClaim], pin: u8, exclude: Option<(u8, u8)>) -> Option<String> {
        let mut names: Vec<String> = Vec::new();
        for c in claims.iter().filter(|c| c.gpio == pin && c.active) {
            if exclude.is_some_and(|(f, i)| c.is_owned_by(f, i)) {
                continue;
            }
            let n = self.owner_name(c);
            if !names.contains(&n) {
                names.push(n);
            }
        }
        (!names.is_empty()).then(|| names.join(", "))
    }

    /// Why `pin` is outside a function's free mask, never empty: the pin's own
    /// owners, then those of pin + 1 for a function whose role 0 implies a
    /// second pin, then a reason for blocks that hold no pin (macOS
    /// `pinBlockReason`).
    pub fn block_reason(&self, claims: &[PinClaim], pin: u8, avail: &PinAvailability, function: u8, index: u8) -> String {
        let ex = Some((function, index));
        if let Some(o) = self.owner_of(claims, pin, ex) {
            return o;
        }
        if avail.has(flags::PAIR_PLUS_ONE) && pin < 63 {
            if let Some(o) = self.owner_of(claims, pin + 1, ex) {
                return format!("GPIO {}: {o}", pin + 1);
            }
        }
        match function {
            function::I2C_CTRL => "I2C bus in use".into(),
            function::CONTROL_SURFACE => "in use".into(),
            _ => "unavailable".into(),
        }
    }

    /// Rows for a pin picker (macOS `pinChoices`). `role` and `group` pick the
    /// mask for multi-pin functions (group None: every group). `extra_free`
    /// adds pins the caller may also take (a button's shareable pins). The
    /// current pin is always listed.
    #[allow(clippy::too_many_arguments)]
    pub fn choices(&self, claims: &[PinClaim], avail: Option<&PinAvailability>, mode: PickerMode, function: u8, index: u8,
                   role: usize, group: Option<usize>, current: Option<u8>, extra_free: u64) -> Vec<PinChoice> {
        let current = current.filter(|&p| p != 0xFF);
        let Some(avail) = avail else {
            return current.map(|p| vec![PinChoice { pin: p, enabled: true, note: None }]).unwrap_or_default();
        };
        let valid = match group {
            Some(g) if g < avail.group_count() && role < avail.role_count() => pins_in(avail.masks[g][role].valid),
            _ => avail.valid_pins(role),
        };
        let mut rows: Vec<PinChoice> = valid
            .into_iter()
            .map(|pin| {
                if avail.is_free(pin, role) || extra_free & bit(pin) != 0 {
                    return PinChoice { pin, enabled: true, note: None };
                }
                let reason = self.block_reason(claims, pin, avail, function, index);
                match mode {
                    PickerMode::Claim => PinChoice { pin, enabled: Some(pin) == current, note: Some(reason) },
                    PickerMode::Store => PinChoice { pin, enabled: true, note: Some(format!("held by {reason}")) },
                }
            })
            .collect();
        if let Some(cur) = current {
            if !rows.iter().any(|r| r.pin == cur) {
                rows.push(PinChoice { pin: cur, enabled: true, note: Some("not valid here".into()) });
                rows.sort_by_key(|r| r.pin);
            }
        }
        rows
    }
}

/// What the "Pins changed on load" notice names (macOS `functionTitle`).
pub fn function_title(f: u8) -> &'static str {
    use function::*;
    match f {
        OUTPUT => "outputs",
        PWM_OUT => "PWM outputs",
        I2S_CLOCK => "I2S clocks",
        MCK => "MCK",
        ADAT_TX => "ADAT output",
        ADAT_RX => "ADAT input",
        SPDIF_RX => "S/PDIF inputs",
        I2S_RX => "I2S inputs",
        DAC_MUTE => "DAC mute",
        UART_CTRL => "UART control",
        I2C_CTRL => "I2C control",
        CONTROL_SURFACE => "control surfaces",
        RADIO => "the wireless radio",
        _ => "pins",
    }
}

/// The detail of the "Pins changed on load" notice.
pub const SUBSTITUTION_DETAIL: &str = "The device replaced these functions' pins, or switched them off, because a stored pin was taken or invalid. Check them in Settings.";

impl DspiCore {
    pub fn pin_namer(&self) -> Namer {
        Namer {
            spdif_inputs: self.pin_spdif_limit(),
            i2s_pairs: if self.state.platform_id == 1 { 4 } else { 1 },
        }
    }

    pub fn pin_map(&self) -> &PinMapSnapshot {
        &self.pin_map.snapshot
    }

    /// Why every pin picker is read-only, when the device cannot answer.
    pub fn pin_map_unavailable_reason(&self) -> Option<&'static str> {
        match self.pin_map.snapshot.support {
            PinSupport::Absent => Some("Update the firmware to change pins"),
            PinSupport::Denied => Some("Pin changes need an admin session on this DSPi Link hub"),
            PinSupport::Failed => Some("The device did not report its pins; reconnect to try again"),
            _ => None,
        }
    }

    /// Active owners of `pin` other than (function, index), from the cached claims.
    pub fn pin_owner(&self, pin: u8, exclude: Option<(u8, u8)>) -> Option<String> {
        self.pin_namer().owner_of(&self.pin_map.snapshot.claims, pin, exclude)
    }

    /// Who holds the pins `function` needs, from a fresh claim list (macOS
    /// `describePinConflict`): "GPIO n is held by X; ...".
    pub fn describe_pin_conflict(&self, exclude: Option<(u8, u8)>, pins: &[u8]) -> Option<String> {
        let d = self.dev().ok()?.get_len(&vc::SYS::PIN_CLAIMS, 0, CLAIMS_REQUEST).ok()?;
        let (_, claims) = decode_claims(&d)?;
        let namer = self.pin_namer();
        let parts: Vec<String> = pins
            .iter()
            .filter_map(|&pin| {
                let mut owners: Vec<String> = Vec::new();
                for c in claims.iter().filter(|c| c.gpio == pin && c.active) {
                    if exclude.is_some_and(|(f, i)| c.is_owned_by(f, i)) {
                        continue;
                    }
                    owners.push(namer.owner_name(c));
                }
                (!owners.is_empty()).then(|| format!("GPIO {pin} is held by {}", owners.join(", ")))
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    /// The functions the last restore (boot, preset load, bulk apply) moved
    /// off their stored pins or switched off, from a fresh `SYS.PIN_STATE`
    /// (macOS `reportPinSubstitutions`): the notice text, or None.
    pub fn pin_substitutions(&self) -> Option<String> {
        let d = self.dev().ok()?.get_len(&vc::SYS::PIN_STATE, 0, PIN_STATE_SIZE).ok()?;
        let state = PinStateReply::decode(&d)?;
        let names: Vec<&str> = state.substituted_functions().into_iter().map(function_title).collect();
        (!names.is_empty()).then(|| format!("Pins changed on load: {}", names.join(", ")))
    }

    fn avail_for(&self, key: &str) -> Option<&PinAvailability> {
        if let Some(rest) = key.strip_prefix("cs:") {
            let (slot, t) = rest.split_once(':')?;
            return self.pin_map.snapshot.cs.get(&(slot.parse().ok()?, t.parse().ok()?));
        }
        self.pin_map.snapshot.avail.get(&AvailKey::parse(key)?)
    }

    /// Picker rows for `key` ("output:0", "cs:3:5", ...). `mode` None follows
    /// the function's in-use flag (claim when unknown).
    #[allow(clippy::too_many_arguments)]
    pub fn pin_choices(&self, key: &str, mode: Option<PickerMode>, function: u8, index: u8, role: usize,
                       group: Option<usize>, current: Option<u8>, shareable: bool) -> Vec<PinChoice> {
        let avail = self.avail_for(key);
        let mode = mode.unwrap_or(match avail {
            Some(a) if !a.has(flags::IN_USE) => PickerMode::Store,
            _ => PickerMode::Claim,
        });
        let extra = if shareable { avail.map_or(0, |a| a.shareable) } else { 0 };
        self.pin_namer().choices(&self.pin_map.snapshot.claims, avail, mode, function, index, role, group, current, extra)
    }

    /// For a function that is off: why switching it on would be refused
    /// (macOS `startWarning`).
    pub fn pin_start_warning(&self, key: &str, function: u8, index: u8, pin: Option<u8>) -> Option<String> {
        let avail = self.avail_for(key)?;
        let pin = pin.filter(|&p| p != 0xFF)?;
        if avail.has(flags::IN_USE) || avail.has(flags::UNASSIGNED) || avail.has(flags::START_OK) {
            return None;
        }
        let who = self.pin_namer().block_reason(&self.pin_map.snapshot.claims, pin, avail, function, index);
        Some(format!("GPIO {pin} is held by {who}. Free it before enabling."))
    }

    /// Appended to a pin SET's success text: a function that is off stores a
    /// pin another function holds, and cannot be switched on there (macOS
    /// `storedPinNote`).
    pub fn pin_stored_note(&self, pin: u8, function: u8, index: u8) -> String {
        match self.pin_owner(pin, Some((function, index))) {
            Some(who) => format!(". Held by {who}; free it before enabling"),
            None => String::new(),
        }
    }

    /// The snapshot for the front end: support, GPIOs, named claims and the
    /// header of every availability answer.
    pub fn pin_map_json(&self) -> Value {
        let s = &self.pin_map.snapshot;
        let namer = self.pin_namer();
        let support = match s.support {
            PinSupport::Unknown => "unknown",
            PinSupport::Supported => "supported",
            PinSupport::Absent => "absent",
            PinSupport::Denied => "denied",
            PinSupport::Failed => "failed",
        };
        let header = |a: &PinAvailability| {
            json!({
                "status": a.status,
                "flags": a.flags,
                "inUse": a.has(flags::IN_USE),
                "startOk": a.has(flags::START_OK),
                "unassigned": a.has(flags::UNASSIGNED),
                "stateBlocked": a.status == STATUS_STATE,
                "groups": a.group_count(),
                "roles": a.role_count(),
                // masks[group][role] = {valid, free} as pin lists
                "masks": a.masks.iter().map(|g| g.iter().map(|m| json!({
                    "valid": pins_in(m.valid),
                    "free": pins_in(m.free),
                })).collect::<Vec<_>>()).collect::<Vec<_>>(),
                "shareable": pins_in(a.shareable),
            })
        };
        let mut avail = serde_json::Map::new();
        for (k, a) in &s.avail {
            avail.insert(k.name(), header(a));
        }
        let mut cs = serde_json::Map::new();
        for ((slot, t), a) in &s.cs {
            cs.insert(format!("cs:{slot}:{t}"), header(a));
        }
        json!({
            "support": support,
            "unavailableReason": self.pin_map_unavailable_reason().unwrap_or(""),
            "generation": s.pin_generation().unwrap_or(0),
            "spdifLimit": namer.spdif_inputs,
            "i2sPairs": namer.i2s_pairs,
            "swept": s.swept_generation.is_some(),
            "gpios": s.state.map(|st| st.gpios()).unwrap_or_default(),
            "claims": s.claims.iter().map(|c| json!({
                "gpio": c.gpio,
                "fn": c.function,
                "index": c.index,
                "active": c.active,
                "role": c.role,
                "csType": c.cs_type,
                "owner": namer.owner_name(c),
                "group": function_group(c.function),
            })).collect::<Vec<_>>(),
            "avail": avail,
            "cs": cs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{CmdRequest, Dir};

    fn avail_reply(status: u8, fl: u8, generation: u32, masks: &[(u64, u64)], groups: u8, roles: u8) -> Vec<u8> {
        let mut d = vec![status, fl, groups, roles];
        d.extend_from_slice(&generation.to_le_bytes());
        for (v, f) in masks {
            d.extend_from_slice(&v.to_le_bytes());
            d.extend_from_slice(&f.to_le_bytes());
        }
        d
    }

    fn claim(gpio: u8, f: u8, index: u8, active: bool, role: u8) -> [u8; 4] {
        [gpio, f, index, (if active { 0 } else { 1 }) | role << 2]
    }

    fn claims_reply(generation: u32, claims: &[[u8; 4]]) -> Vec<u8> {
        let mut d = generation.to_le_bytes().to_vec();
        d.extend_from_slice(&[claims.len() as u8, 0, 0, 0]);
        for c in claims {
            d.extend_from_slice(c);
        }
        d
    }

    fn state_reply(generation: u32, substituted: u16, gpios: u64) -> Vec<u8> {
        let mut d = generation.to_le_bytes().to_vec();
        d.extend_from_slice(&[30, 4]);
        d.extend_from_slice(&substituted.to_le_bytes());
        d.extend_from_slice(&gpios.to_le_bytes());
        d.extend_from_slice(&[0; 8]);
        d
    }

    const NAMER: Namer = Namer { spdif_inputs: 4, i2s_pairs: 4 };

    #[test]
    fn decodes_each_reply_size() {
        // 24 bytes: one group, one role
        let a = PinAvailability::decode(&avail_reply(0, 0x09, 7, &[(0b1111_0000, 0b0101_0000)], 1, 1)).unwrap();
        assert_eq!((a.generation, a.group_count(), a.role_count()), (7, 1, 1));
        assert_eq!(a.valid_pins(0), vec![4, 5, 6, 7]);
        assert_eq!(a.free_pins(0), vec![4, 6]);
        assert!(a.has(flags::IN_USE) && a.has(flags::START_OK));
        // 40 bytes: PWM, one group, two roles
        let p = PinAvailability::decode(&avail_reply(0, 1, 1, &[(0xF0, 0x30), (0xF0, 0xC0)], 1, 2)).unwrap();
        assert_eq!(p.free_pins(1), vec![6, 7]);
        assert!(p.pair_valid(4, 5) && !p.pair_valid(4, 9));
        // 72 bytes: XPORT, two groups, two roles
        let x = PinAvailability::decode(&avail_reply(0, 0, 1, &[(1, 1), (2, 2), (16, 0), (32, 32)], 2, 2)).unwrap();
        assert_eq!(x.group_of(4, 0), Some(1));
        assert_eq!(x.free_pins_in(0, 1), Vec::<u8>::new());
        assert_eq!(x.free_pins(1), vec![1, 5]);
        // Short for its header
        assert!(PinAvailability::decode(&avail_reply(0, 0, 1, &[(1, 1)], 2, 2)).is_none());
        // 80 bytes: CS, the stride stays two roles even for one
        let mut cs = avail_reply(0, 0, 3, &[(0x10, 0x10), (0, 0), (0x20, 0), (0, 0)], 2, 1);
        cs.extend_from_slice(&0x40u64.to_le_bytes());
        let c = PinAvailability::decode_cs(&cs).unwrap();
        assert_eq!(c.masks[1][0].valid, 0x20);
        assert!(c.is_shareable(6));
        assert!(PinAvailability::decode_cs(&cs[..72]).is_none());
    }

    #[test]
    fn decodes_state_and_claims() {
        let s = PinStateReply::decode(&state_reply(9, 1 << 7 | 1 << 1, 0x3F)).unwrap();
        assert_eq!(s.generation, 9);
        assert_eq!(s.substituted_functions(), vec![function::OUTPUT, function::SPDIF_RX]);
        assert_eq!(s.gpios(), vec![0, 1, 2, 3, 4, 5]);
        let (g, c) = decode_claims(&claims_reply(9, &[claim(6, 1, 0, true, 0), claim(7, 13, 0, false, 1)])).unwrap();
        assert_eq!(g, 9);
        assert_eq!(c[1], PinClaim { gpio: 7, function: 13, index: 0, active: false, role: 1, cs_type: 0 });
        assert!(c[1].is_owned_by(function::OUTPUT, 0) && !c[1].is_owned_by(function::OUTPUT, 1));
        assert!(decode_claims(&claims_reply(1, &[claim(1, 1, 0, true, 0)])[..10]).is_none());
    }

    #[test]
    fn owner_names() {
        let n = |f, i, r| NAMER.owner_name(&PinClaim { gpio: 0, function: f, index: i, active: true, role: r, cs_type: 0 });
        assert_eq!(n(13, 2, 1), "Output 3 PWM R");
        assert_eq!(n(3, 1, 1), "I2S Slave LRCLK");
        assert_eq!(n(7, 1, 0), "S/PDIF 2 RX");
        assert_eq!(n(12, 3, 0), "Control Surface 4");
        assert_eq!(n(14, 0, 0), "Wireless Radio");
        assert_eq!(n(15, 0, 0), "Function 15");
        let one = Namer { spdif_inputs: 1, i2s_pairs: 1 };
        assert_eq!(one.owner_name(&PinClaim { function: 8, ..Default::default() }), "I2S RX");
    }

    #[test]
    fn claim_rows_disable_held_pins_and_store_rows_mark_them() {
        let claims = [
            PinClaim { gpio: 5, function: 1, index: 1, active: true, ..Default::default() },
            PinClaim { gpio: 6, function: 7, index: 0, active: false, ..Default::default() },
            PinClaim { gpio: 8, function: 3, index: 0, active: true, role: 1, ..Default::default() },
        ];
        // valid 4..8, free 4 and 6; the current pin 2 is outside
        let a = PinAvailability { flags: flags::IN_USE | flags::PAIR_PLUS_ONE, masks: vec![vec![MaskPair { valid: 0x1F0, free: 0x50 }]], ..Default::default() };
        let rows = NAMER.choices(&claims, Some(&a), PickerMode::Claim, function::I2S_CLOCK, 1, 0, None, Some(2), 0);
        let row = |p: u8| rows.iter().find(|r| r.pin == p).unwrap().clone();
        assert_eq!(rows.iter().map(|r| r.pin).collect::<Vec<_>>(), vec![2, 4, 5, 6, 7, 8]);
        assert_eq!(row(2), PinChoice { pin: 2, enabled: true, note: Some("not valid here".into()) });
        assert_eq!(row(4), PinChoice { pin: 4, enabled: true, note: None });
        assert_eq!(row(5), PinChoice { pin: 5, enabled: false, note: Some("Output 2".into()) });
        // Held by nobody itself, but its LRCLK neighbour is
        assert_eq!(row(7).note.as_deref(), Some("GPIO 8: I2S LRCLK"));
        assert_eq!(row(8).note.as_deref(), Some("I2S LRCLK"));
        let stored = NAMER.choices(&claims, Some(&a), PickerMode::Store, function::I2S_CLOCK, 1, 0, None, None, 0);
        assert!(stored.iter().all(|r| r.enabled));
        assert_eq!(stored.iter().find(|r| r.pin == 5).unwrap().note.as_deref(), Some("held by Output 2"));
        // The owner itself never blocks: a PWM slot's own right pin
        let pwm = [PinClaim { gpio: 9, function: 13, index: 0, active: true, role: 1, ..Default::default() }];
        let pa = PinAvailability { flags: 1, masks: vec![vec![MaskPair { valid: 1 << 9, free: 0 }]], ..Default::default() };
        let r = NAMER.choices(&pwm, Some(&pa), PickerMode::Claim, function::OUTPUT, 0, 0, None, None, 0);
        assert_eq!(r[0].note.as_deref(), Some("unavailable"));
        // No answer: only the current pin
        assert_eq!(NAMER.choices(&[], None, PickerMode::Claim, 1, 0, 0, None, Some(6), 0).len(), 1);
        assert!(NAMER.choices(&[], None, PickerMode::Claim, 1, 0, 0, None, Some(0xFF), 0).is_empty());
    }

    #[test]
    fn shareable_and_group_rows() {
        let x = PinAvailability { masks: vec![vec![MaskPair { valid: 0b11, free: 0b01 }], vec![MaskPair { valid: 0b1100, free: 0 }]],
                                  shareable: 0b10, ..Default::default() };
        let rows = NAMER.choices(&[], Some(&x), PickerMode::Claim, function::CONTROL_SURFACE, 0, 0, Some(1), None, x.shareable);
        assert_eq!(rows.iter().map(|r| (r.pin, r.enabled)).collect::<Vec<_>>(), vec![(2, false), (3, false)]);
        assert_eq!(rows[0].note.as_deref(), Some("in use"));
        let rows = NAMER.choices(&[], Some(&x), PickerMode::Claim, function::CONTROL_SURFACE, 0, 0, Some(0), None, x.shareable);
        assert!(rows.iter().all(|r| r.enabled));
    }

    /// A board whose generation and claims a test scripts.
    fn mock(answer: impl FnMut(&CmdRequest) -> std::result::Result<Vec<u8>, VcStatus> + Send + 'static)
        -> (DspiCore, std::sync::Arc<crate::transport::mock::MockTransport>) {
        let t = crate::transport::mock::MockTransport::new(answer);
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        c.state.num_pin_outputs = 2;
        c.state.platform_id = 1;
        c.pin_map.spdif_limit = Some(1);
        (c, t)
    }

    #[test]
    fn refresh_reads_state_and_claims_then_sweeps_only_while_watched() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;
        let generation = Arc::new(AtomicU32::new(3));
        let g = generation.clone();
        let (mut c, t) = mock(move |r| {
            assert_eq!(r.dir, Dir::Get);
            let gen = g.load(Ordering::SeqCst);
            if r.id() == vc::SYS::PIN_STATE.id {
                return Ok(state_reply(gen, 0, 0x1FFF_FFFF));
            }
            if r.id() == vc::SYS::PIN_CLAIMS.id {
                return Ok(claims_reply(gen, &[claim(6, 1, 0, true, 0), claim(7, 1, 1, true, 0)]));
            }
            Ok(avail_reply(0, 1, gen, &[(0xFF, 0x0F)], 1, if r.id() == vc::OUTPUT::PWM_PIN_AVAIL.id { 2 } else { 1 }).into_iter()
                .chain(std::iter::repeat(0).take(16)).collect())
        });
        assert_eq!(c.refresh_pin_map(true) & PINMAP_CHANGED, PINMAP_CHANGED);
        assert_eq!(c.pin_map().claims.len(), 2);
        assert!(c.pin_map().avail.is_empty(), "no sweep without a watcher");
        let n = t.requests().len();
        assert_eq!(n, 2);
        // Unchanged generation: one GET, no change
        assert_eq!(c.refresh_pin_map(false), 0);
        assert_eq!(t.requests().len(), n + 1);
        // A watcher sweeps every key once for the generation
        c.pin_map.watch(true);
        assert_eq!(c.refresh_pin_map(false) & PINMAP_CHANGED, PINMAP_CHANGED);
        assert!(c.pin_map().avail.contains_key(&AvailKey::Pwm(1)) && c.pin_map().avail.contains_key(&AvailKey::I2c));
        assert_eq!(c.pin_map().swept_generation, Some(3));
        assert_eq!(c.refresh_pin_map(false), 0);
        // The generation moves: everything is read again
        generation.store(4, Ordering::SeqCst);
        assert_eq!(c.refresh_pin_map(false) & PINMAP_CHANGED, PINMAP_CHANGED);
        assert_eq!(c.pin_map().swept_generation, Some(4));
        let rows = c.pin_choices("output:0", None, function::OUTPUT, 0, 0, None, Some(6), false);
        // Four free pins and the current one, which its own slot holds
        assert_eq!(rows.iter().filter(|r| r.enabled).count(), 5);
        assert_eq!(rows.iter().find(|r| r.pin == 7).unwrap().note.as_deref(), Some("Output 2"));
    }

    #[test]
    fn a_generation_mismatch_reruns_and_old_firmware_is_absent() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;
        let calls = Arc::new(AtomicU32::new(0));
        let k = calls.clone();
        let (mut c, _t) = mock(move |r| {
            if r.id() == vc::SYS::PIN_STATE.id {
                return Ok(state_reply(5, 0, 0xFF));
            }
            // The claims come back one generation behind, once
            let n = k.fetch_add(1, Ordering::SeqCst);
            Ok(claims_reply(if n == 0 { 4 } else { 5 }, &[]))
        });
        assert_eq!(c.refresh_pin_map(true) & PINMAP_RETRY_SOON, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let (mut old, _t) = mock(|_| Err(VcStatus::VcUnknown));
        old.refresh_pin_map(true);
        assert_eq!(old.pin_map().support, PinSupport::Absent);
        assert_eq!(old.pin_map_unavailable_reason(), Some("Update the firmware to change pins"));

        let (mut busy, _t) = mock(|r| {
            if r.id() == vc::SYS::PIN_STATE.id { Ok(state_reply(1, 0, 1)) } else { Err(VcStatus::VcBusy) }
        });
        assert_eq!(busy.refresh_pin_map(true) & PINMAP_RETRY_SOON, PINMAP_RETRY_SOON);
        let (mut locked, _t) = mock(|_| Err(VcStatus::Timeout));
        assert_eq!(locked.refresh_pin_map(true), PINMAP_RETRY_LATER);
    }

    /// macOS `testLockedKeepsOldDataAndStopsEarly`, `testAbsentAndDenied`,
    /// `testConnectionChangeDropsTheResult`.
    #[test]
    fn a_lock_keeps_the_old_answers_and_another_boards_are_dropped() {
        use std::sync::atomic::{AtomicU8, Ordering};
        use std::sync::Arc;
        let refuse = Arc::new(AtomicU8::new(0));
        let r2 = refuse.clone();
        let board = move |r: &CmdRequest| {
            match r2.load(Ordering::SeqCst) {
                1 => return Err(VcStatus::Locked),
                2 => return Err(VcStatus::Denied),
                _ => {}
            }
            if r.id() == vc::SYS::PIN_STATE.id {
                return Ok(state_reply(5, 0, 0xFF));
            }
            if r.id() == vc::SYS::PIN_CLAIMS.id {
                return Ok(claims_reply(5, &[claim(6, 1, 0, true, 0)]));
            }
            Ok(avail_reply(0, 1, 5, &[(0xF0, 0xB0)], 1, 1))
        };
        let (mut c, t) = mock(board.clone());
        c.pin_map.watch(true);
        c.refresh_pin_map(true);
        // The pin a function holds itself can always be picked again
        let row = |c: &DspiCore| c.pin_choices("output:1", None, function::OUTPUT, 1, 0, None, Some(6), false).into_iter().find(|r| r.pin == 6);
        assert!(row(&c).unwrap().enabled);

        let (old, asked) = (c.pin_map().clone(), t.requests().len());
        refuse.store(1, Ordering::SeqCst);
        assert_eq!(c.refresh_pin_map(true), PINMAP_RETRY_LATER);
        assert!(*c.pin_map() == old);
        assert_eq!(t.requests().len(), asked + 1, "stopped at the first refusal");

        refuse.store(2, Ordering::SeqCst);
        c.refresh_pin_map(true);
        assert_eq!(c.pin_map().support, PinSupport::Denied);
        assert_eq!(c.pin_map_unavailable_reason(), Some("Pin changes need an admin session on this DSPi Link hub"));

        // An answer read before another board was opened goes nowhere
        refuse.store(0, Ordering::SeqCst);
        let done = c.pin_map_read(true).unwrap().run();
        c.forget_device();
        c.device_manager.attach_for_test(crate::transport::mock::MockTransport::new(|_| Err(VcStatus::VcUnknown)));
        assert_eq!(c.adopt_pin_map(done), 0);
        assert_eq!(c.pin_map().support, PinSupport::Unknown);
    }

    /// A Control Surfaces pin answer taken during a revert carries the CS
    /// busy status (0x1B, firmware control_surfaces.h) and is asked again soon.
    #[test]
    fn a_cs_pin_answer_during_a_revert_is_retried() {
        let (mut c, _t) = mock(|r| {
            if r.id() == vc::SYS::PIN_STATE.id {
                return Ok(state_reply(2, 0, 0xFF));
            }
            if r.id() == vc::SYS::PIN_CLAIMS.id {
                return Ok(claims_reply(2, &[]));
            }
            if r.id() == vc::CS::BINDING_PIN_AVAIL.id {
                let mut d = avail_reply(0x1B, 0, 2, &[(0xFF, 0x0F), (0, 0)], 1, 2);
                d.resize(CS_REPLY_SIZE, 0);
                return Ok(d);
            }
            Err(VcStatus::VcUnknown)
        });
        c.cs.types = vec![(0, 0, 0), (1, 1, 0)];
        c.pin_map.watch_cs(0, true);
        assert_eq!(c.refresh_pin_map(true) & PINMAP_RETRY_SOON, PINMAP_RETRY_SOON);
    }

    #[test]
    fn warnings_notes_and_substitutions() {
        let (mut c, _t) = mock(|r| {
            if r.id() == vc::SYS::PIN_STATE.id {
                return Ok(state_reply(2, 1 << function::MCK | 1 << function::PWM_OUT, 0xFFFF));
            }
            if r.id() == vc::SYS::PIN_CLAIMS.id {
                return Ok(claims_reply(2, &[claim(13, 1, 2, true, 0), claim(13, 4, 0, false, 0)]));
            }
            // MCK: off, stored on GPIO 13, which Output 3 holds
            Ok(avail_reply(0, 0, 2, &[(1 << 13 | 1 << 15, 1 << 15)], 1, 1))
        });
        c.pin_map.watch(true);
        c.refresh_pin_map(true);
        assert_eq!(c.pin_start_warning("mck", function::MCK, 0, Some(13)).as_deref(),
                   Some("GPIO 13 is held by Output 3. Free it before enabling."));
        assert_eq!(c.pin_stored_note(13, function::MCK, 0), ". Held by Output 3; free it before enabling");
        assert_eq!(c.pin_stored_note(15, function::MCK, 0), "");
        let rows = c.pin_choices("mck", None, function::MCK, 0, 0, None, Some(13), false);
        assert_eq!(rows[0].note.as_deref(), Some("held by Output 3"));
        assert!(rows[0].enabled);
        assert_eq!(c.describe_pin_conflict(Some((function::MCK, 0)), &[13, 15]).as_deref(), Some("GPIO 13 is held by Output 3"));
        assert_eq!(c.pin_substitutions().as_deref(), Some("Pins changed on load: MCK, PWM outputs"));
        let j = c.pin_map_json();
        assert_eq!(j["claims"][1]["active"], false);
        assert_eq!(j["claims"][0]["group"], "output");
        assert_eq!(j["avail"]["mck"]["inUse"], false);
        assert_eq!(j["avail"]["mck"]["masks"][0][0]["free"], json!([15]));
    }
}
