//! Device→host notifications (firmware notification protocol v2).
//!
//! The firmware pushes a packet on bulk IN endpoint 0x83 whenever a parameter
//! changes, whoever changed it: this app (source HOST_SET), a hardware
//! control (GPIO), the OS volume slider (UAC1), UART/I2C, or a preset load.
//! The transport reads them (on USB, the endpoint reader in `usb.rs`) and
//! hands each to the hub with the session the change is attributed to; the
//! hub queues them and wakes the GUI, which applies the queue on its own
//! thread with `DspiCore::process_notifications`. A change whose origin is
//! this console's own session is the echo of a write already in the state.
//!
//! PARAM_CHANGED addresses a field by its offset into the bulk image, so one
//! generic path covers every parameter: patch the bytes into an image of the
//! current state and decode it. BULK_INVALIDATED, a sequence gap or a queue
//! overflow re-reads everything.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

use log::warn;

use crate::monitor::MonitorLog;
use crate::protocol::*;
use crate::state::COMPAT_OK;
use crate::transport::{is_own_write, NotificationSink, SessionId};
use crate::types::*;
use crate::DspiCore;

/// More unprocessed packets than this means the GUI fell behind: drop them
/// and re-read everything instead.
const QUEUE_LIMIT: usize = 512;

const EVT_PARAM_CHANGED: u8 = 0x02;
const EVT_BULK_INVALIDATED: u8 = 0x03;
const EVT_PRESET_LOADED: u8 = 0x04;
const EVT_INPUT_FORMAT: u8 = 0x05;
const EVT_SIGGEN_STATE: u8 = 0x07;
const EVT_ADAT_STATE: u8 = 0x08;
const EVT_I2S_SLAVE_STATE: u8 = 0x09;
const EVT_CS_IR_LEARN: u8 = 0x0A;
const EVT_ADAT_INPUT_STATE: u8 = 0x0B;
const EVT_CS_AUX: u8 = 0x0C;
const EVT_RTA_CONFIG: u8 = 0x0D;
const EVT_SPDIF_FORMAT: u8 = 0x0E;
const EVT_INPUT_SOURCE_NAME: u8 = 0x0F;
const EVT_DEVICE_NAME: u8 = 0x10;
const EVT_PIN_MAP_CHANGED: u8 = 0x11;
const EVT_RADIO: u8 = 0x12;
const EVT_BT_STATE: u8 = 0x13;
const EVT_BT_NOW_PLAYING: u8 = 0x14;
const EVT_BT_AAC: u8 = 0x15;
const EVT_INPUT_SOURCES: u8 = 0x16;
const EVT_CS_AUTOMATION: u8 = 0x17;
pub(crate) const EVT_SAVE_STATE: u8 = 0x18;
const SRC_PRESET: u8 = 3;
/// STORE.RESET_SOUND.
const SRC_FACTORY: u8 = 4;
const SRC_AUTOMATION: u8 = 12;

/// `NotifyResult.flags`: some parameter changed; re-read the state.
pub const NOTIFY_STATE: u32 = 1 << 0;
/// A change that moves the graph (filters, gains, bypass, output enable).
pub const NOTIFY_CURVES: u32 = 1 << 1;
/// Everything was re-read from the device (preset load, bulk SET, missed packets).
pub const NOTIFY_REFRESHED: u32 = 1 << 2;
/// The active USB input channel count changed.
pub const NOTIFY_INPUT_FORMAT: u32 = 1 << 3;
/// A preset was loaded on the device.
pub const NOTIFY_PRESET: u32 = 1 << 4;
/// The signal generator started or stopped (re-read its status). Not a
/// parameter change: comes without NOTIFY_STATE.
pub const NOTIFY_SIGGEN: u32 = 1 << 5;
/// An auxiliary output changed state or level (already in the control
/// surfaces snapshot).
pub const NOTIFY_CS_AUX: u32 = 1 << 6;
/// IR learning finished: a code was captured or the window timed out
/// (the result is in the control surfaces snapshot).
pub const NOTIFY_IR_LEARN: u32 = 1 << 7;
/// ADAT output, ADAT input or I2S slave lock state changed (re-read its status).
pub const NOTIFY_IO_STATE: u32 = 1 << 8;
/// Another console reconfigured the analyser.
pub const NOTIFY_RTA_CONFIG: u32 = 1 << 9;
/// The S/PDIF input format or bitstream decode state changed.
pub const NOTIFY_SPDIF_FORMAT: u32 = 1 << 10;
/// An input source name or the device name was stored.
pub const NOTIFY_NAMES: u32 = 1 << 11;
/// The pin map generation moved (`NotifyResult.pin_generation`).
pub const NOTIFY_PIN_MAP: u32 = 1 << 12;
/// The radio's Wi-Fi state changed (RADIO, 0x12): re-read Settings >
/// Wireless if it is showing.
pub const NOTIFY_RADIO: u32 = 1 << 13;
/// The device declared its whole state stale (BULK_INVALIDATED): re-read the
/// pin map whatever its generation says (a board that rebooted behind a hub
/// restarts the generation at 0).
pub const NOTIFY_PIN_RESYNC: u32 = 1 << 14;
/// The stale state came from a preset load, factory reset or bulk apply, which
/// validates its pins as a unit and may have replaced some: report
/// substitutions (`dspi_pin_substitutions`). Not for the synthetic RESYNC
/// (source 0).
pub const NOTIFY_PIN_RESTORED: u32 = 1 << 15;
/// The Bluetooth link or playback state changed (BT_STATE, 0x13): re-read
/// the Bluetooth status the Inputs page shows.
pub const NOTIFY_BT_STATE: u32 = 1 << 16;
/// The Bluetooth now-playing text changed (BT_NOW_PLAYING, 0x14). Only the
/// device's own display shows it, so nothing in the Console re-reads it.
pub const NOTIFY_BT_NOW_PLAYING: u32 = 1 << 17;
/// The Bluetooth AAC decoder's figures changed (BT_AAC, 0x15).
pub const NOTIFY_BT_AAC: u32 = 1 << 18;
/// Which inputs can be chosen changed (INPUT_SOURCES, 0x16).
pub const NOTIFY_INPUT_SOURCES: u32 = 1 << 19;
/// An automation started, was stopped or refused (CS_AUTOMATION, 0x17):
/// read `autoStatus` again.
pub const NOTIFY_CS_AUTOMATION: u32 = 1 << 20;
/// What the device does with its settings changed (`dspi_saving_get`). Not a
/// parameter change: comes without NOTIFY_STATE unless the sound became
/// unsaved or was saved.
pub const NOTIFY_SAVING: u32 = 1 << 21;
/// The main output count or switch was accepted and lands a moment later:
/// `dspi_fetch_output_block` until it returns true.
pub const NOTIFY_OUTPUT_BLOCK: u32 = 1 << 22;
/// Changes of linked channels wait for a local edit to end: process again in
/// 200 ms, and when a drag ends.
pub const NOTIFY_HELD: u32 = 1 << 23;
/// Everything must be read again: run a `reload` job (`dspi_job_start`). Only
/// after `dspi_reload_by_job`; else it was read here, `NOTIFY_REFRESHED`.
pub const NOTIFY_RELOAD: u32 = 1 << 24;

/// What a batch of notifications changed.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NotifyResult {
    /// `NOTIFY_*` bits.
    pub flags: u32,
    /// Wire channels whose PEQ or crossover bands changed (bit per channel).
    pub filter_channels: u32,
    /// The pin map generation of the last PIN_MAP_CHANGED.
    pub pin_generation: u32,
}

/// Called from the reader thread when packets are waiting. Must only
/// schedule `dspi_process_notifications` on the GUI thread.
pub type NotifyCallback = extern "C" fn(user_data: *mut c_void);

struct Waker(NotifyCallback, *mut c_void);
// SAFETY: the callback is documented as thread-safe; user_data is the
// caller's and only handed back to the callback.
unsafe impl Send for Waker {}

/// One notification packet and the session the change is attributed to.
pub struct Notification {
    pub packet: Vec<u8>,
    pub origin: SessionId,
}

/// Packets shared between the transport's reader and the core.
#[derive(Default)]
pub struct NotifyHub {
    queue: Mutex<VecDeque<Notification>>,
    /// Every packet, decoded, for the Interrupt Monitor.
    pub monitor: MonitorLog,
    overflow: AtomicBool,
    last_seq: Mutex<Option<u8>>,
    waker: Mutex<Option<Waker>>,
    pin_generation: AtomicU32,
}

impl NotifyHub {
    pub fn set_waker(&self, callback: NotifyCallback, user_data: *mut c_void) {
        *self.waker.lock().unwrap() = Some(Waker(callback, user_data));
    }

    /// Forget everything from a previous connection.
    pub fn reset(&self) {
        self.queue.lock().unwrap().clear();
        self.overflow.store(false, Ordering::SeqCst);
        *self.last_seq.lock().unwrap() = None;
    }

    pub(crate) fn push(&self, packet: Vec<u8>, origin: SessionId) {
        let was_empty = {
            let mut q = self.queue.lock().unwrap();
            let was_empty = q.is_empty();
            if q.len() >= QUEUE_LIMIT {
                q.clear();
                self.overflow.store(true, Ordering::SeqCst);
            }
            q.push_back(Notification { packet, origin });
            was_empty
        };
        // Wake once per batch: the GUI drains the whole queue.
        if was_empty {
            if let Some(Waker(callback, user_data)) = *self.waker.lock().unwrap() {
                callback(user_data);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn deliver_for_test(&self, packet: &[u8]) {
        self.push(packet.to_vec(), 0);
    }

    pub(crate) fn drain(&self) -> (Vec<Notification>, bool) {
        let packets = self.queue.lock().unwrap().drain(..).collect();
        (packets, self.overflow.swap(false, Ordering::SeqCst))
    }

    /// Record a packet's sequence number; true if packets were lost before it.
    fn sequence_gap(&self, seq: u8) -> bool {
        let mut last = self.last_seq.lock().unwrap();
        let gap = matches!(*last, Some(prev) if seq != prev.wrapping_add(1));
        *last = Some(seq);
        gap
    }
}

impl NotificationSink for NotifyHub {
    fn deliver(&self, packet: &[u8], origin: SessionId) {
        self.push(packet.to_vec(), origin);
    }

    fn record(&self, packet: &[u8]) {
        self.monitor.record(packet);
    }

    fn reader_error(&self, error: Option<&str>) {
        self.monitor.set_error(error);
    }
}

/// How long after our own preset load its BULK_INVALIDATED is taken as the
/// one it caused (the firmware sends it in the main-loop pass that applies
/// the load, well within this).
const OWN_LOAD_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

impl DspiCore {
    /// Apply every queued notification to the state.
    pub fn process_notifications(&mut self) -> NotifyResult {
        self.process_notifications_with(true)
    }

    /// The same for packets held back while a device backup or restore ran
    /// (`dspi_process_stale_notifications`): a preset load among them still
    /// re-reads the state, but the run kept the baseline itself.
    pub fn process_notifications_keeping_baseline(&mut self) -> NotifyResult {
        self.own_load_refreshed = None;
        self.process_notifications_with(false)
    }

    fn process_notifications_with(&mut self, may_rebaseline: bool) -> NotifyResult {
        let mut r = NotifyResult::default();
        let hub = self.device_manager.notify_hub();
        let (packets, overflow) = hub.drain();
        let mut refresh = overflow;
        let usable = self.state.bulk_valid && self.state.compat == COMPAT_OK;
        // The patched image starts from the state, not the last raw image:
        // the setters change the state only, and decoding a stale image
        // would undo them.
        let mut image: Option<Vec<u8>> = None;
        // Where this call put a value of someone else's (offset, size), and
        // the state as it was before the first of them
        let mut taken: Vec<(usize, usize)> = Vec::new();
        let mut local: Vec<u8> = Vec::new();

        // What waited for a local edit to end is older than these packets
        for (off, value) in self.link_hold.release() {
            if usable {
                let img = image.get_or_insert_with(|| encode_bulk(&self.state));
                if local.is_empty() {
                    local.clone_from(img);
                }
                img[off..off + value.len()].copy_from_slice(&value);
                taken.push((off, value.len()));
                r.flags |= NOTIFY_STATE | classify(off, self.state.num_input_channels, &mut r.filter_channels);
            }
        }

        // Echoes of our own writes are already in the state.
        let session = self.device_manager.session();
        // A Link client checks the firmware's sequence itself and turns a gap
        // into one BULK_INVALIDATED (its synthetic packet carries seq 0):
        // checking again here would re-read twice.
        let remote = self.device_manager.transport().is_some_and(|t| t.caps().is_remote);
        // Our own load's BULK_INVALIDATED within this long is the one it caused
        let own_load = self.own_load_refreshed.filter(|t| t.elapsed() < OWN_LOAD_WINDOW).is_some();
        let mut own_load_seen = false;
        for n in &packets {
            let p = &n.packet;
            // Every packet has the 4-byte header; a short one (possible over
            // Wi-Fi or a hub, never over USB) is dropped
            if p.len() < 4 {
                continue;
            }
            let own = is_own_write(n.origin, session);
            if !remote && hub.sequence_gap(p[3]) {
                refresh = true;
            }
            match p[1] {
                EVT_PARAM_CHANGED if p.len() >= 12 => {
                    let off = read_u16_le(p, 4) as usize;
                    let size = read_u16_le(p, 6) as usize;
                    if p[8] == SRC_AUTOMATION {
                        self.note_automatic_change(off);
                    }
                    // Channel names are taken whoever set them: after our own
                    // switch of source or output type the device renames the
                    // channels that had a default name, and says so in our name
                    if own && !(OFF_CHANNEL_NAMES..OFF_LEVELLER).contains(&off) {
                        // The device took our write after any value announced
                        // before it (a partner moved by a link, another
                        // console): what the state holds stands
                        self.link_hold.supersede(off, size);
                        let overlaps = |&(o, n): &(usize, usize)| o < off + size && off < o + n;
                        if off + size <= BULK_PARAMS_SIZE && taken.iter().any(overlaps) {
                            let img = image.get_or_insert_with(|| encode_bulk(&self.state));
                            img[off..off + size].copy_from_slice(&local[off..off + size]);
                        }
                        continue;
                    }
                    if !usable || 12 + size > p.len() {
                        continue;
                    }
                    if off < OFF_BYPASS || off + size > BULK_PARAMS_SIZE {
                        refresh = true;
                        continue;
                    }
                    if crate::links::is_linkable(off) && self.link_hold.active() {
                        self.link_hold.hold(off, &p[12..12 + size]);
                        continue;
                    }
                    let img = image.get_or_insert_with(|| encode_bulk(&self.state));
                if local.is_empty() {
                    local.clone_from(img);
                }
                    img[off..off + size].copy_from_slice(&p[12..12 + size]);
                    taken.push((off, size));
                    r.flags |= NOTIFY_STATE | classify(off, self.state.num_input_channels, &mut r.filter_channels);
                }
                EVT_BULK_INVALIDATED => {
                    // The first one after our own load or reset, which already
                    // re-read the state (and a load made it the baseline): no
                    // second read
                    if own_load && !own_load_seen && p.len() > 4 && matches!(p[4], SRC_PRESET | SRC_FACTORY) {
                        own_load_seen = true;
                        self.own_load_refreshed = None;
                        r.flags |= NOTIFY_PIN_RESYNC | NOTIFY_STATE;
                        continue;
                    }
                    refresh = true;
                    r.flags |= NOTIFY_PIN_RESYNC;
                    if p.len() > 4 && p[4] != 0 {
                        r.flags |= NOTIFY_PIN_RESTORED;
                    }
                    // A preset load: the new state is the preset
                    if p.len() > 4 && p[4] == SRC_PRESET && may_rebaseline {
                        self.baseline_stale = true;
                    }
                }
                EVT_PRESET_LOADED if p.len() > 4 => {
                    self.state.active_preset_slot = p[4];
                    r.flags |= NOTIFY_STATE | NOTIFY_PRESET;
                }
                EVT_INPUT_FORMAT => r.flags |= NOTIFY_STATE | NOTIFY_INPUT_FORMAT,
                EVT_SIGGEN_STATE => r.flags |= NOTIFY_SIGGEN,
                // Our own aux writes are already in the state
                EVT_CS_AUX if p.len() >= 9 => {
                    let slot = p[4] as usize;
                    if slot < 16 && !own {
                        self.cs.aux_state[slot] = p[5];
                        self.cs.aux_level[slot] = read_u16_le(p, 6);
                        r.flags |= NOTIFY_CS_AUX;
                    }
                }
                EVT_CS_IR_LEARN if p.len() >= 12 => {
                    self.cs.learn = Some((p[4], p[5], read_u32_le(p, 8)));
                    // The learn ended: the device lock taken at arm goes
                    if p[4] != crate::cs::IR_LEARN_ARMED {
                        self.ir_learn_lock = None;
                    }
                    r.flags |= NOTIFY_IR_LEARN;
                }
                EVT_ADAT_STATE | EVT_I2S_SLAVE_STATE | EVT_ADAT_INPUT_STATE => r.flags |= NOTIFY_IO_STATE,
                // Our own echo confirms a push; anyone else's means another
                // console now drives the analyser, which we follow
                EVT_RTA_CONFIG => {
                    if let Some((config, _source)) = crate::rta::RtaConfig::from_notification(p) {
                        self.device_manager.rta_hub().announced_from(config, own, n.origin);
                    }
                    if !own {
                        r.flags |= NOTIFY_RTA_CONFIG;
                    }
                }
                // Format, data type, mute and flags; the burst fields are one
                // read away (the GUI re-reads on the flag). A muted OTHER while
                // nothing was a bitstream is the receiver probing a new
                // stream: keep the last view until that read (macOS
                // `onSpdifFormat`).
                EVT_SPDIF_FORMAT if p.len() >= 8 => {
                    let bs = &mut self.state.bitstream;
                    let was_bitstream = bs.format != SPDIF_FORMAT_PCM || bs.muted;
                    let probing = p[4] == SPDIF_FORMAT_OTHER && p[6] != 0 && !was_bitstream;
                    if !probing {
                        let decoding = bs.is_decoding();
                        bs.apply(p[4], p[5], p[6] != 0, p[7]);
                        if bs.is_decoding() != decoding {
                            r.flags |= NOTIFY_STATE;
                        }
                    }
                    r.flags |= NOTIFY_SPDIF_FORMAT;
                }
                // Whoever set it (macOS applies these regardless of origin:
                // the stored name is idempotent, and our own echo confirms
                // the sanitized name the device kept)
                EVT_INPUT_SOURCE_NAME if p.len() >= 8 + NAME_LEN => {
                    let src = p[4] as usize;
                    if src < SOURCE_NAME_SLOTS {
                        self.state.source_names[src] = decode_name(&p[8..8 + NAME_LEN]);
                        r.flags |= NOTIFY_NAMES;
                    }
                }
                EVT_DEVICE_NAME if p.len() >= 8 + NAME_LEN => {
                    self.state.device_name = decode_name(&p[8..8 + NAME_LEN]);
                    r.flags |= NOTIFY_NAMES;
                }
                EVT_PIN_MAP_CHANGED if p.len() >= 8 => {
                    let generation = read_u32_le(p, 4);
                    hub.pin_generation.store(generation, Ordering::SeqCst);
                    r.pin_generation = generation;
                    r.flags |= NOTIFY_PIN_MAP;
                }
                EVT_RADIO => r.flags |= NOTIFY_RADIO,
                EVT_BT_STATE => r.flags |= NOTIFY_BT_STATE,
                EVT_BT_NOW_PLAYING => r.flags |= NOTIFY_BT_NOW_PLAYING,
                EVT_BT_AAC => r.flags |= NOTIFY_BT_AAC,
                EVT_INPUT_SOURCES if p.len() >= 8 => {
                    self.apply_input_sources(&p[4..8]);
                    // A wireless input's switch is not in the bulk image
                    if self.state.wireless_sources_supported {
                        self.fetch_wireless_sources();
                    }
                    r.flags |= NOTIFY_STATE | NOTIFY_INPUT_SOURCES;
                }
                // It says that one ran, not what the queue and counts are now
                EVT_CS_AUTOMATION => r.flags |= NOTIFY_CS_AUTOMATION,
                EVT_SAVE_STATE => {
                    let Some(s) = crate::saving::SaveReading::from_notification(p) else { continue };
                    // In order: what was announced before a save is in it
                    if let Some(img) = image.take() {
                        self.apply_image(&img);
                    }
                    r.flags |= self.saving_announced(&s, may_rebaseline && !refresh);
                }
                _ => {}
            }
        }

        if refresh && usable && self.reload_by_job {
            self.reload_rebaselines |= may_rebaseline;
            r.flags |= NOTIFY_RELOAD;
        } else if refresh && usable {
            // Supersedes any patches.
            if let Some(flags) = self.reload(may_rebaseline) {
                r.flags |= flags;
            }
        } else if let Some(img) = image {
            self.apply_image(&img);
        }
        if self.link_hold.is_holding() {
            r.flags |= NOTIFY_HELD;
        }
        r
    }

    /// Read everything again; `NOTIFY_*` flags of what that changed.
    pub(crate) fn reload(&mut self, may_rebaseline: bool) -> Option<u32> {
        self.refresh_params().ok()?;
        self.fetch_preset_directory_internal();
        let mut flags = NOTIFY_STATE | NOTIFY_CURVES | NOTIFY_REFRESHED;
        if let Some(s) = self.dev().ok().and_then(|d| crate::saving::read_save_state(&d)) {
            flags |= self.saving_announced(&s, false);
        }
        if may_rebaseline {
            self.adopt_fetched_baseline();
            self.baseline_stale = false;
        }
        Some(flags)
    }

    fn apply_image(&mut self, img: &[u8]) {
        if decode_bulk(img, &mut self.state).is_err() {
            warn!("Could not apply a parameter notification");
        }
    }

    /// Take over one SAVE_STATE; `NOTIFY_*` flags of what it changed.
    fn saving_announced(&mut self, s: &crate::saving::SaveReading, may_rebaseline: bool) -> u32 {
        use crate::saving::{SAVE_SOUND_AUTOMATIC, SAVE_SOUND_CHANGED};
        let old = self.saving;
        let baseline = if may_rebaseline { None } else { self.baseline.clone() };
        self.apply_save_state(s);
        if !may_rebaseline {
            self.baseline = baseline;
        }
        if let Ok(dev) = self.dev() {
            self.read_temporary(&dev);
        }
        let mut flags = if self.saving != old { NOTIFY_SAVING } else { 0 };
        if (self.saving.flags ^ old.flags) & (SAVE_SOUND_CHANGED | SAVE_SOUND_AUTOMATIC) != 0 {
            flags |= NOTIFY_STATE;
        }
        flags
    }
}

/// Graph-affecting sections; marks the channel of a changed filter band.
fn classify(off: usize, inputs: u8, filter_channels: &mut u32) -> u32 {
    if (OFF_EQ..OFF_CROSSOVER).contains(&off) {
        *filter_channels |= 1 << ((off - OFF_EQ) / BAND_SIZE / FIRMWARE_BANDS_PER_CHANNEL);
        NOTIFY_CURVES
    } else if (OFF_CROSSOVER..OFF_CHANNEL_NAMES).contains(&off) {
        // By output
        *filter_channels |= 1 << (inputs as usize + (off - OFF_CROSSOVER) / BAND_SIZE / MAX_XOVER_BANDS);
        NOTIFY_CURVES
    } else if off == OFF_WIRING + wiring::OUTPUT_BLOCK {
        NOTIFY_OUTPUT_BLOCK
    } else if (OFF_BYPASS..OFF_CROSSFEED).contains(&off)
        || (OFF_OUTPUTS..OFF_DELAYS).contains(&off)
        || (OFF_PREAMP..OFF_EQ).contains(&off)
        || (OFF_TONE..OFF_PRESET_OPTIONS).contains(&off)
    {
        NOTIFY_CURVES
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{attributed_origin, PARAM_SRC_BULK_SET, USB_SESSION};

    fn core() -> DspiCore {
        let d = crate::protocol::tests::v42_image();
        let mut c = DspiCore::new();
        decode_bulk(&d, &mut c.state).unwrap();
        c.state.compat = COMPAT_OK;
        c
    }

    fn param(seq: u8, off: usize, src: u8, value: &[u8]) -> Vec<u8> {
        let mut p = vec![0x02, EVT_PARAM_CHANGED, 0, seq];
        p.extend_from_slice(&(off as u16).to_le_bytes());
        p.extend_from_slice(&(value.len() as u16).to_le_bytes());
        p.extend_from_slice(&[src, 0, 0, 0]);
        p.extend_from_slice(value);
        p
    }

    /// As the USB transport delivers it.
    fn deliver(c: &DspiCore, p: Vec<u8>) {
        let origin = attributed_origin(&p, USB_SESSION, &[1, 2]);
        c.device_manager.notify_hub().deliver(&p, origin);
    }

    #[test]
    fn applies_hardware_change_and_keeps_local_edits() {
        let mut c = core();
        c.state.filters[0][0].gain = 4.5; // set locally, not yet in the raw image
        deliver(&c, param(1, OFF_MASTER_VOLUME, 5, &(-12.0f32).to_le_bytes()));
        let r = c.process_notifications();
        assert_eq!(c.state.master_volume_db, -12.0);
        assert_eq!(c.state.filters[0][0].gain, 4.5);
        assert_eq!(r.flags & NOTIFY_STATE, NOTIFY_STATE);
        assert_eq!(r.flags & NOTIFY_CURVES, 0);
    }

    #[test]
    fn ignores_own_echoes_by_origin() {
        let mut c = core();
        deliver(&c, param(1, OFF_MASTER_VOLUME, 1, &(-3.0f32).to_le_bytes()));
        let r = c.process_notifications();
        assert_eq!(r.flags, 0);
        assert_ne!(c.state.master_volume_db, -3.0);
        // The same HOST_SET attributed to another session (a hub's other
        // client) is applied like a knob turn.
        let p = param(2, OFF_MASTER_VOLUME, 1, &(-3.0f32).to_le_bytes());
        c.device_manager.notify_hub().deliver(&p, 7);
        c.process_notifications();
        assert_eq!(c.state.master_volume_db, -3.0);
    }

    /// The device renames default-named channels after our own switch of the
    /// source, attributed to us: no echo of anything we wrote.
    #[test]
    fn names_that_follow_our_own_source_switch_are_taken() {
        let mut c = core();
        let name = name_to_bytes("SPDIF 1 L");
        deliver(&c, param(1, OFF_CHANNEL_NAMES, 1, &name));
        let r = c.process_notifications();
        assert_eq!(c.state.channel_names[0], name);
        assert_ne!(r.flags & NOTIFY_STATE, 0);
    }

    /// A PARAM_CHANGED from our own bulk SET (source 2, BULK_SET) is an echo
    /// of a write already in the state; from another session it is applied.
    #[test]
    fn bulk_set_echo_is_ignored_and_another_sessions_applied() {
        let mut c = core();
        let before = c.state.output_gain_db[2];
        let gain_off = OFF_OUTPUTS + 2 * 12 + 4; // 12-byte output records, gain at +4
        let mut probe = c.state.clone();
        let mut img = encode_bulk(&probe);
        img[gain_off..gain_off + 4].copy_from_slice(&(-9.5f32).to_le_bytes());
        decode_bulk(&img, &mut probe).unwrap();
        assert_eq!(probe.output_gain_db[2], -9.5, "the offset is output 2's gain");

        deliver(&c, param(1, gain_off, PARAM_SRC_BULK_SET, &(-9.5f32).to_le_bytes()));
        let r = c.process_notifications();
        assert_eq!(r.flags, 0);
        assert_eq!(c.state.output_gain_db[2], before);

        let p = param(2, gain_off, PARAM_SRC_BULK_SET, &(-9.5f32).to_le_bytes());
        c.device_manager.notify_hub().deliver(&p, 7);
        let r = c.process_notifications();
        assert_eq!(c.state.output_gain_db[2], -9.5);
        assert_ne!(r.flags & NOTIFY_STATE, 0);
    }

    #[test]
    fn band_change_marks_its_channel() {
        let mut c = core();
        let band = [1u8, 0, 0, 0, 0, 0, 0x7a, 0x44, 0, 0, 0x80, 0x3f, 0, 0, 0x40, 0x40];
        deliver(&c, param(7, OFF_EQ + (13 * FIRMWARE_BANDS_PER_CHANNEL + 2) * BAND_SIZE, 5, &band));
        let r = c.process_notifications();
        assert_eq!(r.filter_channels, 1 << 13);
        assert_eq!(r.flags & NOTIFY_CURVES, NOTIFY_CURVES);
        assert_eq!(c.state.filters[13][2].freq, 1000.0);
        assert_eq!(c.state.filters[13][2].gain, 3.0);
    }

    #[test]
    fn new_sections_are_patched_too() {
        let mut c = core();
        deliver(&c, param(1, OFF_SPATIAL, 5, &[1]));
        deliver(&c, param(2, OFF_WIRING + wiring::OUTPUT_PINS_R, 5, &[22]));
        c.process_notifications();
        assert!(c.state.spatial_enabled);
        assert_eq!(c.state.output_pins_r[0], 22);
    }

    #[test]
    fn name_events_update_the_names() {
        let mut c = core();
        let mut p = vec![0x02, EVT_INPUT_SOURCE_NAME, 0, 1, 3, 2, 0, 0];
        let mut name = [0u8; 32];
        name[..4].copy_from_slice(b"Deck");
        p.extend_from_slice(&name);
        deliver(&c, p);
        let mut p = vec![0x02, EVT_DEVICE_NAME, 0, 2, 0, 2, 0, 0];
        name[..6].copy_from_slice(b"Studio");
        p.extend_from_slice(&name);
        deliver(&c, p);
        let r = c.process_notifications();
        assert_eq!(r.flags & NOTIFY_NAMES, NOTIFY_NAMES);
        assert_eq!(&c.state.source_names[3][..5], b"Deck\0");
        assert_eq!(&c.state.device_name[..7], b"Studio\0");
        // A short packet is ignored
        deliver(&c, vec![0x02, EVT_DEVICE_NAME, 0, 3, 0, 2, 0, 0]);
        assert_eq!(c.process_notifications().flags & NOTIFY_NAMES, 0);
    }

    #[test]
    fn new_events_are_exposed() {
        let mut c = core();
        deliver(&c, vec![0x02, EVT_PIN_MAP_CHANGED, 0, 1, 9, 0, 0, 0]);
        deliver(&c, vec![0x02, EVT_SPDIF_FORMAT, 0, 2, 1, 0, 0, 0]);
        let r = c.process_notifications();
        assert_eq!(r.pin_generation, 9);
        assert_eq!(r.flags & (NOTIFY_PIN_MAP | NOTIFY_SPDIF_FORMAT), NOTIFY_PIN_MAP | NOTIFY_SPDIF_FORMAT);
        // A preset load forces a pin re-read and a substitution report; the
        // synthetic resync (source 0) only the re-read
        deliver(&c, vec![0x02, EVT_BULK_INVALIDATED, 0, 3, SRC_PRESET, 0, 0, 0]);
        let r = c.process_notifications();
        assert_eq!(r.flags & (NOTIFY_PIN_RESYNC | NOTIFY_PIN_RESTORED), NOTIFY_PIN_RESYNC | NOTIFY_PIN_RESTORED);
        deliver(&c, vec![0x02, EVT_BULK_INVALIDATED, 0, 4, 0, 0, 0, 0]);
        let r = c.process_notifications();
        assert_eq!(r.flags & (NOTIFY_PIN_RESYNC | NOTIFY_PIN_RESTORED), NOTIFY_PIN_RESYNC);
    }

    #[test]
    fn radio_events_each_have_their_flag() {
        let mut c = core();
        deliver(&c, vec![0x02, EVT_RADIO, 0, 1, 0, 3, 0, 0]);
        assert_eq!(c.process_notifications().flags & (NOTIFY_RADIO | NOTIFY_BT_STATE | NOTIFY_BT_NOW_PLAYING), NOTIFY_RADIO);
        deliver(&c, vec![0x02, EVT_BT_STATE, 0, 2, 0x03, 1, 0, 0xFF]);
        assert_eq!(c.process_notifications().flags & (NOTIFY_RADIO | NOTIFY_BT_STATE | NOTIFY_BT_NOW_PLAYING), NOTIFY_BT_STATE);
        deliver(&c, vec![0x02, EVT_BT_NOW_PLAYING, 0, 3, 4, 0, 0, 0]);
        assert_eq!(c.process_notifications().flags & (NOTIFY_RADIO | NOTIFY_BT_STATE | NOTIFY_BT_NOW_PLAYING), NOTIFY_BT_NOW_PLAYING);
    }

    #[test]
    fn spdif_format_updates_the_bitstream_view() {
        let mut c = core();
        // AC-3, decoding: the decode state changed, so the UI re-evaluates
        deliver(&c, vec![0x02, EVT_SPDIF_FORMAT, 0, 1, SPDIF_FORMAT_AC3, 1, 0, SPDIF_BS_FLAG_DECODE_ACTIVE]);
        let r = c.process_notifications();
        assert_eq!(r.flags & (NOTIFY_SPDIF_FORMAT | NOTIFY_STATE), NOTIFY_SPDIF_FORMAT | NOTIFY_STATE);
        assert!(c.state.bitstream.is_decoding());
        assert_eq!(c.state.bitstream.data_type, 1);
        // Back to PCM
        c.state.bitstream.decode_cpu_pct = 40;
        deliver(&c, vec![0x02, EVT_SPDIF_FORMAT, 0, 2, SPDIF_FORMAT_PCM, 0xFF, 0, 0]);
        c.process_notifications();
        assert!(!c.state.bitstream.is_decoding());
        assert_eq!(c.state.bitstream.decode_cpu_pct, 0);
        // A muted OTHER from PCM is the receiver probing: the view stays
        deliver(&c, vec![0x02, EVT_SPDIF_FORMAT, 0, 3, SPDIF_FORMAT_OTHER, 0xFF, 1, 0]);
        let r = c.process_notifications();
        assert_eq!(r.flags & NOTIFY_SPDIF_FORMAT, NOTIFY_SPDIF_FORMAT);
        assert_eq!(c.state.bitstream.format, SPDIF_FORMAT_PCM);
        // A decode config change from another console patches the section
        deliver(&c, param(4, OFF_DECODE, 3, &[0, 2, 0]));
        c.process_notifications();
        assert_eq!(c.state.decode_config(), (false, DECODE_DRC_HALF, DECODE_DIALNORM_IGNORE));
    }

    #[test]
    fn upmix_profile_notifications_patch_both_profiles() {
        let mut c = core();
        // Profile 1's base (strength at +4) and its Back A route (ext +8 + 4*5)
        let p1_base = OFF_UPMIX + UPMIX_PROFILE_SIZE;
        let p1_ext = p1_base + UPMIX_BASE_SIZE;
        deliver(&c, param(1, p1_base + 4, 5, &60.0f32.to_le_bytes()));
        deliver(&c, param(2, p1_ext + 8 + 20, 5, &[0x30, 0x00, 0xFA, 0x01]));
        deliver(&c, param(3, OFF_UPMIX + UPMIX_BASE_SIZE, 5, &[4, 5]));
        let r = c.process_notifications();
        assert_ne!(r.flags & NOTIFY_STATE, 0);
        let p = crate::upmix::profiles(&c.state);
        assert_eq!(p[1].base[UPMIX_PARAM_STRENGTH as usize], 60.0);
        assert_eq!((p[1].routes[5].out_mask, p[1].routes[5].trim_db(), p[1].routes[5].invert), (0x30, -3.0, true));
        assert_eq!((p[0].src_a, p[0].src_b), (4, 5));
    }

    /// A core on a mock board whose bulk image is `device`.
    fn core_on(device: &crate::state::DspState) -> (DspiCore, std::sync::Arc<crate::transport::mock::MockTransport>) {
        core_on_saving(device, 0)
    }

    /// The same, STORE.SAVE_STATE answering `flags`.
    fn core_on_saving(device: &crate::state::DspState, flags: u16) -> (DspiCore, std::sync::Arc<crate::transport::mock::MockTransport>) {
        let t = crate::transport::mock::MockTransport::new(move |r| {
            let mut d = vec![0; r.w_length as usize];
            if r.id() == crate::registry::vc::STORE::SAVE_STATE.id {
                d[..2].copy_from_slice(&flags.to_le_bytes());
            }
            Ok(d)
        });
        *t.bulk.lock().unwrap() = encode_bulk(device);
        let mut c = core();
        c.device_manager.attach_for_test(t.clone());
        c.state.bulk_valid = true;
        (c, t)
    }

    fn bulk_invalidated(seq: u8, source: u8) -> Vec<u8> {
        vec![0x02, EVT_BULK_INVALIDATED, 0, seq, source, 0, 0, 0]
    }

    /// A device backup's own preset loads announce BULK_INVALIDATED(PRESET)
    /// while the GUI holds notifications back; replayed after the run (which
    /// put the unsaved changes back and kept the baseline itself) they re-read
    /// the state but do not make it the baseline (review M3).
    #[test]
    fn stale_preset_loads_after_a_backup_keep_the_unsaved_changes() {
        let saved = core().state;
        let mut live = saved.clone();
        live.filters[0][0].gain = 6.0;
        let (mut c, _t) = core_on_saving(&live, crate::saving::SAVE_SOUND_CHANGED);
        c.state = saved.clone();
        c.capture_baseline();
        c.state = live.clone();
        assert!(!c.preset_changes().is_empty());
        deliver(&c, bulk_invalidated(1, SRC_PRESET));
        let r = c.process_notifications_keeping_baseline();
        assert_ne!(r.flags & NOTIFY_REFRESHED, 0);
        assert_eq!(c.state.filters[0][0].gain, 6.0);
        assert!(!c.preset_changes().is_empty(), "the unsaved changes must stay unsaved");

        // Missed packets with unsaved changes: the baseline still holds
        deliver(&c, bulk_invalidated(2, 0));
        c.process_notifications();
        assert!(!c.preset_changes().is_empty());

        // A live preset load (someone else's, or a knob) is the preset
        deliver(&c, bulk_invalidated(3, SRC_PRESET));
        c.process_notifications();
        assert!(c.preset_changes().is_empty());
    }

    /// The device says when the sound is saved: that is the baseline, with
    /// what was announced before it and without what came after.
    #[test]
    fn a_save_is_the_baseline_in_order() {
        let mut c = core();
        c.capture_baseline();
        let save = |seq: u8, flags: u16| vec![0x02, EVT_SAVE_STATE, 0, seq, flags as u8, (flags >> 8) as u8, 0, 0];
        deliver(&c, param(1, OFF_OUTPUTS + 4, 5, &(-3.0f32).to_le_bytes()));
        deliver(&c, save(2, crate::saving::SAVE_SOUND_CHANGED));
        let r = c.process_notifications();
        assert_eq!(r.flags & (NOTIFY_SAVING | NOTIFY_STATE), NOTIFY_SAVING | NOTIFY_STATE);
        assert_eq!(c.preset_changes().len(), 1);
        // Only the countdown moved: nothing for the state
        let r = {
            deliver(&c, vec![0x02, EVT_SAVE_STATE, 0, 3, 1, 0, 4, 0]);
            c.process_notifications()
        };
        assert_eq!(r.flags, NOTIFY_SAVING);
        deliver(&c, param(4, OFF_OUTPUTS + 16, 5, &(-6.0f32).to_le_bytes()));
        deliver(&c, save(5, 0));
        deliver(&c, param(6, OFF_OUTPUTS + 28, 5, &(-9.0f32).to_le_bytes()));
        c.process_notifications();
        let lines = c.preset_changes();
        assert!(lines.len() == 1 && lines[0].ends_with("-9.0 dB"), "{lines:?}");
    }

    /// Partners of a linked channel follow on the device and are announced;
    /// during a local edit they wait, so an older step never shows.
    #[test]
    fn partner_changes_wait_for_a_local_edit() {
        let mut c = core();
        c.state.links[0] = ChannelLink { channels: 0b11, settings: LINK_S_GAIN, ..Default::default() };
        c.note_link_drag(true);
        c.store_gain(0, -5.0);
        assert_eq!(c.state.input_preamp_db[1], -5.0);
        deliver(&c, param(1, OFF_PREAMP + 4, 6, &(-4.0f32).to_le_bytes()));
        let r = c.process_notifications();
        assert_eq!((r.flags, c.state.input_preamp_db[1]), (NOTIFY_HELD, -5.0));
        deliver(&c, param(2, OFF_PREAMP + 4, 6, &(-5.0f32).to_le_bytes()));
        c.process_notifications();
        c.note_link_drag(false);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let r = c.process_notifications();
        assert_eq!(r.flags & (NOTIFY_HELD | NOTIFY_STATE), NOTIFY_STATE);
        assert_eq!(c.state.input_preamp_db[1], -5.0);
    }

    /// Output 1 moves its partner, then the partner is set itself: the
    /// partner's announced step is older than our write, which stays, both in
    /// one batch (also with a save between them) and when it was held.
    #[test]
    fn our_later_write_outlasts_a_partners_older_step() {
        let gain = OFF_OUTPUTS + 12 + 4;
        let step = |seq, db: f32| param(seq, gain, 6, &db.to_le_bytes());
        let own = |seq, db: f32| param(seq, gain, 1, &db.to_le_bytes());
        let mut c = core();
        c.state.output_gain_db[1] = -5.0;
        deliver(&c, step(1, -6.5));
        deliver(&c, own(2, -5.0));
        c.process_notifications();
        assert_eq!(c.state.output_gain_db[1], -5.0);

        let saved = crate::saving::SAVE_SOUND_CHANGED;
        deliver(&c, step(3, -6.5));
        deliver(&c, vec![0x02, EVT_SAVE_STATE, 0, 4, saved as u8, (saved >> 8) as u8, 0, 0]);
        deliver(&c, vec![0x02, EVT_SAVE_STATE, 0, 5, 0, 0, 0, 0]);
        deliver(&c, own(6, -5.0));
        c.process_notifications();
        assert_eq!(c.state.output_gain_db[1], -5.0);

        // One that comes after our write is newer
        deliver(&c, own(7, -5.0));
        deliver(&c, step(8, -7.0));
        c.process_notifications();
        assert_eq!(c.state.output_gain_db[1], -7.0);

        c.note_link_drag(true);
        c.state.output_gain_db[1] = -5.0;
        deliver(&c, step(9, -6.5));
        assert_eq!(c.process_notifications().flags, NOTIFY_HELD);
        deliver(&c, own(10, -5.0));
        c.process_notifications();
        c.note_link_drag(false);
        c.process_notifications();
        assert_eq!(c.state.output_gain_db[1], -5.0);
    }

    #[test]
    fn new_beta4_events_have_their_flags() {
        let mut c = core();
        deliver(&c, vec![0x02, EVT_INPUT_SOURCES, 0, 1, 0xFF, 0x00, 0x03, 0x01]);
        assert_eq!(c.process_notifications().flags, NOTIFY_STATE | NOTIFY_INPUT_SOURCES);
        assert_eq!((c.state.input_sources_valid, c.state.input_sources_selectable), (0x00FF, 0x0003));
        assert!(c.input_source_selectable(1) && !c.input_source_selectable(2));
        deliver(&c, vec![0x02, EVT_CS_AUTOMATION, 0, 2, 3, 1, 0xFF, 0]);
        assert_eq!(c.process_notifications().flags, NOTIFY_CS_AUTOMATION);
        deliver(&c, vec![0x02, EVT_BT_AAC, 0, 3, 0, 0, 0, 0]);
        assert_eq!(c.process_notifications().flags, NOTIFY_BT_AAC);
        deliver(&c, param(4, OFF_WIRING + wiring::OUTPUT_BLOCK, 5, &[3]));
        assert_eq!(c.process_notifications().flags, NOTIFY_STATE | NOTIFY_OUTPUT_BLOCK);
        assert!(c.state.output_slot_count == 3 && c.state.output_block_pending());
        // A crossover band is addressed by output, its channel comes after the inputs
        let xover = OFF_CROSSOVER + (3 * MAX_XOVER_BANDS + 1) * BAND_SIZE;
        deliver(&c, param(5, xover, 5, &[0; 16]));
        let ch = c.state.num_input_channels + 3;
        assert_eq!(c.process_notifications().filter_channels, 1 << ch);
    }

    /// Our own load already re-read the state: its BULK_INVALIDATED(PRESET)
    /// does not read it again, but the loaded state is the baseline (m2).
    #[test]
    fn our_own_load_is_not_read_twice() {
        let loaded = core().state;
        let (mut c, t) = core_on(&loaded);
        c.state = loaded.clone();
        c.adopt_fetched_baseline();
        c.own_load_refreshed = Some(std::time::Instant::now());
        // Were the device read again, this would show
        let mut later = loaded.clone();
        later.filters[1][1].gain = -3.0;
        *t.bulk.lock().unwrap() = encode_bulk(&later);
        deliver(&c, bulk_invalidated(1, SRC_PRESET));
        let r = c.process_notifications();
        assert_ne!(r.flags & NOTIFY_PIN_RESYNC, 0);
        assert_eq!(r.flags & NOTIFY_REFRESHED, 0);
        assert_ne!(c.state.filters[1][1].gain, -3.0);
        assert!(c.baseline.is_some() && c.preset_changes().is_empty());
        // Only the first one is taken as ours
        deliver(&c, bulk_invalidated(2, SRC_PRESET));
        let r = c.process_notifications();
        assert_ne!(r.flags & NOTIFY_REFRESHED, 0);
        assert_eq!(c.state.filters[1][1].gain, -3.0);
        // A stale mark is ignored
        c.own_load_refreshed = Some(std::time::Instant::now() - OWN_LOAD_WINDOW);
        deliver(&c, bulk_invalidated(3, SRC_PRESET));
        assert_ne!(c.process_notifications().flags & NOTIFY_REFRESHED, 0);
    }

    /// A packet shorter than the 4-byte header (possible over Wi-Fi or a hub)
    /// is dropped, not indexed past its end.
    #[test]
    fn a_short_packet_is_dropped() {
        let mut c = core();
        for p in [vec![0x02], vec![0x02, EVT_BULK_INVALIDATED], vec![0x02, EVT_PARAM_CHANGED, 0]] {
            c.device_manager.notify_hub().deliver(&p, 7);
        }
        assert_eq!(c.process_notifications().flags, 0);
    }

    #[test]
    fn detects_sequence_gaps() {
        let hub = NotifyHub::default();
        assert!(!hub.sequence_gap(254));
        assert!(!hub.sequence_gap(255));
        assert!(!hub.sequence_gap(0));
        assert!(hub.sequence_gap(2));
    }
}
