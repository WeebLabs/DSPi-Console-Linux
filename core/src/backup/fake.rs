//! A stateful fake DSPi for the backup engine tests: ten preset slots with
//! their bulk images and names, the directory, preset load / save / delete
//! and the sound reset (each moving the live bulk image the core reads), what
//! a preset brings back besides its sound (PRESET_RECALL, the device's own
//! wiring), the hold on saving, the startup volume, the user mute, the input
//! source, and every other command as a register file (a SET is read back by
//! the GET of the same command and value). Loads and resets post
//! BULK_INVALIDATED and the input source change to the notification monitor,
//! as the firmware's notification endpoint does.
//!
//! What it does not model: pin and clock rules (the hardware SETs a restore
//! sends land in the register file), Control Surfaces (CS.CAPS reads as
//! zeros, so the firmware "has none"), and a radio whose writes take effect.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};

use crate::notify::NotifyHub;
use crate::protocol::*;
use crate::registry::vc;
use crate::state::DspState;
use crate::transport::mock::MockTransport;
use crate::transport::{CmdRequest, Dir, VcStatus};
use crate::types::*;
use crate::DspiCore;

pub const IMAGE: &[u8] = include_bytes!("../testdata/v42_rp2350.bin");
pub const SLOTS: usize = 10;
const WIRING: std::ops::Range<usize> = OFF_WIRING..OFF_WIRING + wiring::SIZE;

#[derive(Clone, Default)]
pub struct Firmware {
    pub slots: [Option<Vec<u8>>; SLOTS],
    pub names: [String; SLOTS],
    pub last_active: u8,
    pub startup_mode: u8,
    pub default_slot: u8,
    /// (1 = fixed, dB)
    pub startup_volume: (u8, f32),
    pub user_mute: bool,
    /// The device's own wiring record; a preset with PRESET_RECALL_WIRING
    /// plays its own instead.
    pub wiring: Vec<u8>,
    /// What went back when the hold is discarded: (startup, volume, wiring,
    /// registers).
    held: Option<Box<(u8, u8, (u8, f32), Vec<u8>, HashMap<(u16, u16), Vec<u8>>)>>,
    /// How each hold ended: 0 saved, 2 discarded.
    pub hold_ends: Vec<u8>,
    /// Added to what SAVE_STATE says (`SAVE_*`).
    pub save_flags: u16,
    /// Finishes every preset save with this PRESET_ERR_* code instead.
    pub save_result: u8,
    last_result: u8,
    saves: u32,
    /// The image a reset (or deleting the active slot) takes the sound from.
    pub factory: Vec<u8>,
    pub regs: HashMap<(u16, u16), Vec<u8>>,
    /// Commands (by id) the fake refuses with VC_ERR_STATE.
    pub refuse: HashSet<u16>,
    /// Cancels this run when the command is SET (after taking it).
    pub on_set: Option<(u16, Arc<super::Cancel>)>,
    /// Slot loads that "succeed" without changing anything (a damaged slot).
    pub stuck_loads: HashSet<u8>,
    seq: u8,
}

pub struct Fake {
    pub t: Arc<MockTransport>,
    pub fw: Arc<Mutex<Firmware>>,
}

/// The state the captured RP2350 image decodes to, with the inputs the
/// tests rely on (S/PDIF block on, one receiver; source USB).
pub fn base_state() -> DspState {
    let mut s = DspState::default();
    decode_bulk(IMAGE, &mut s).unwrap();
    s.input_enable_mask = INPUT_ENABLE_SPDIF;
    s.spdif_rx_count = 1;
    s.input_source = INPUT_SOURCE_USB;
    s.master_volume_db = -30.0;
    s.preset_recall = PRESET_RECALL_INPUT | PRESET_RECALL_USER_VOLUME;
    s.derive_input_flags();
    s
}

/// A preset's image: the base state with a few audible values changed.
pub fn preset_image(master_db: f32, user_db: f32, gain: f32, output_name: &str) -> Vec<u8> {
    let mut s = base_state();
    s.master_volume_db = master_db;
    s.preset_recall = PRESET_RECALL_INPUT | PRESET_RECALL_USER_VOLUME | PRESET_RECALL_MASTER_VOLUME;
    s.user_volume_db = user_db;
    s.filters[0][0].gain = gain;
    let out = s.num_input_channels as usize;
    s.channel_names[out] = name_to_bytes(output_name);
    encode_bulk(&s)
}

/// The state an image holds.
pub fn state_of(bulk: &[u8]) -> DspState {
    let mut s = DspState::default();
    decode_bulk(bulk, &mut s).unwrap();
    s
}

pub fn with_state(bulk: &[u8], f: impl FnOnce(&mut DspState)) -> Vec<u8> {
    bulk_field(bulk, f)
}

fn bulk_field(bulk: &[u8], f: impl FnOnce(&mut DspState)) -> Vec<u8> {
    let mut s = DspState::default();
    decode_bulk(bulk, &mut s).unwrap();
    f(&mut s);
    encode_bulk(&s)
}

fn read_field<T>(bulk: &[u8], f: impl FnOnce(&DspState) -> T) -> T {
    let mut s = DspState::default();
    decode_bulk(bulk, &mut s).unwrap();
    f(&s)
}

impl Firmware {
    fn next_seq(&mut self) -> u8 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    fn directory(&self) -> Vec<u8> {
        let mask: u16 = (0..SLOTS).filter(|&s| self.slots[s].is_some()).fold(0, |m, s| m | (1 << s));
        let m = mask.to_le_bytes();
        vec![m[0], m[1], self.startup_mode, self.default_slot, self.last_active]
    }
}

impl Fake {
    /// A fake with `fw`, attached to a new core whose state is read from it
    /// as on a connect.
    pub fn new(mut fw: Firmware) -> (Fake, Mutex<DspiCore>) {
        if fw.wiring.is_empty() {
            fw.wiring = fw.factory[WIRING].to_vec();
        }
        for (reg, name) in [((vc::SYS::DEVICE_NAME.id, 0), "Lounge"), ((vc::INPUT::SOURCE_NAME.id, 0), "PC"), ((vc::INPUT::SOURCE_NAME.id, 3), "TV")] {
            fw.regs.entry(reg).or_insert(name_bytes(name).to_vec());
        }
        fw.regs.entry((vc::STORE::SAVE_POLICY.id, 0)).or_insert(vec![0, 5]);
        let mut c = DspiCore::new();
        let hub: Arc<NotifyHub> = c.device_manager.notify_hub();
        let fw = Arc::new(Mutex::new(fw));
        let weak: Arc<Mutex<Weak<MockTransport>>> = Arc::new(Mutex::new(Weak::new()));
        let (f, w) = (Arc::clone(&fw), Arc::clone(&weak));
        let t = MockTransport::new(move |r: &CmdRequest| {
            let t = w.lock().unwrap().upgrade().expect("transport alive");
            let mut fw = f.lock().unwrap();
            answer(&mut fw, &t, &hub, r)
        });
        *weak.lock().unwrap() = Arc::downgrade(&t);
        *t.bulk.lock().unwrap() = {
            let fw = fw.lock().unwrap();
            match fw.slots.get(fw.last_active as usize).cloned().flatten() {
                Some(b) => b,
                None => fw.factory.clone(),
            }
        };
        c.device_manager.attach_for_test(t.clone());
        c.state = base_state();
        c.fetch_device_name().unwrap();
        c.fetch_source_names().unwrap();
        // What a connect reads besides the bulk image.
        c.refresh_params().unwrap();
        c.fetch_saving();
        c.fetch_dac_mute().unwrap();
        c.fetch_decode_config().unwrap();
        c.get_preset_directory().unwrap();
        for s in 0..SLOTS as u8 {
            c.fetch_preset_name_internal(s);
        }
        c.capture_baseline();
        (Fake { t, fw }, Mutex::new(c))
    }

    pub fn live(&self) -> Vec<u8> {
        self.t.bulk.lock().unwrap().clone()
    }

    pub fn live_state(&self) -> DspState {
        let mut s = DspState::default();
        decode_bulk(&self.live(), &mut s).unwrap();
        s
    }

    pub fn sets(&self, id: u16) -> Vec<(u16, Vec<u8>)> {
        self.t.requests().into_iter().filter(|r| r.dir == Dir::Set && r.id() == id).map(|r| (r.w_value, r.payload)).collect()
    }
}

pub fn name_bytes(s: &str) -> [u8; NAME_LEN] {
    let mut d = [0u8; NAME_LEN];
    d[..s.len()].copy_from_slice(s.as_bytes());
    d
}

/// A firmware with presets in slots 0, 2 and 5, slot 2 active; each brings
/// back its own master volume too, and the device starts at -40 dB.
pub fn three_presets() -> Firmware {
    let mut fw = Firmware {
        factory: encode_bulk(&base_state()),
        last_active: 2,
        startup_mode: 1,
        default_slot: 0,
        startup_volume: (1, -40.0),
        ..Default::default()
    };
    fw.slots[0] = Some(preset_image(-20.0, -6.0, 3.0, "Woofer"));
    fw.names[0] = "Music".into();
    fw.slots[2] = Some(preset_image(-12.5, -3.0, -4.5, "Sub"));
    fw.names[2] = "Movies".into();
    fw.slots[5] = Some(preset_image(-35.0, 0.0, 1.5, "Night out"));
    fw.names[5] = "".into();
    fw
}

fn notify(fw: &mut Firmware, hub: &NotifyHub, packet: Vec<u8>) {
    let _ = fw;
    hub.monitor.record(&packet);
}

fn bulk_invalidated(fw: &mut Firmware, hub: &NotifyHub, source: u8) {
    let seq = fw.next_seq();
    notify(fw, hub, vec![0x02, 0x03, 0, seq, source]);
}

fn source_changed(fw: &mut Firmware, hub: &NotifyHub, source: u8) {
    let seq = fw.next_seq();
    let off = (OFF_INPUT as u16).to_le_bytes();
    notify(fw, hub, vec![0x02, 0x02, 0, seq, off[0], off[1], 1, 0, 3, 0, 0, 0, source]);
}

const SRC_PRESET: u8 = 3;
const SRC_FACTORY: u8 = 4;

/// Make `image` live as a load does: what the preset does not bring back
/// stays as it was, and wiring it has none of its own of is the device's.
fn make_live(fw: &mut Firmware, t: &MockTransport, hub: &NotifyHub, image: &[u8], source: u8) {
    let old = read_field(&t.bulk.lock().unwrap(), |s| (s.master_volume_db, s.user_volume_db, s.input_source));
    let recall = read_field(image, |s| s.preset_recall);
    let mut next = bulk_field(image, |s| {
        if recall & PRESET_RECALL_MASTER_VOLUME == 0 { s.master_volume_db = old.0 }
        if recall & PRESET_RECALL_USER_VOLUME == 0 { s.user_volume_db = old.1 }
        if recall & PRESET_RECALL_INPUT == 0 { s.input_source = old.2 }
    });
    if recall & PRESET_RECALL_WIRING == 0 {
        next[WIRING].copy_from_slice(&fw.wiring);
    }
    let src = read_field(&next, |s| s.input_source);
    *t.bulk.lock().unwrap() = next;
    bulk_invalidated(fw, hub, source);
    // The firmware posts the source change only when it changes; the fake
    // posts it every time so a test need not wait out the settle.
    source_changed(fw, hub, src);
}

/// SETs of the wiring change the preset's own when it has one, else the device's.
fn edit_wiring(fw: &mut Firmware, t: &MockTransport, f: impl FnOnce(&mut [u8])) {
    let mut bulk = t.bulk.lock().unwrap();
    f(&mut bulk[WIRING]);
    if bulk[OFF_PRESET_OPTIONS] & PRESET_RECALL_WIRING == 0 {
        fw.wiring = bulk[WIRING].to_vec();
    }
}

fn answer(fw: &mut Firmware, t: &MockTransport, hub: &NotifyHub, r: &CmdRequest) -> Result<Vec<u8>, VcStatus> {
    let id = r.id();
    let slot = r.w_value as usize;
    if r.dir == Dir::Set && fw.refuse.contains(&id) {
        return Err(VcStatus::VcState);
    }
    let set = r.dir == Dir::Set;
    if let Some((_, cancel)) = fw.on_set.as_ref().filter(|(cmd, _)| set && *cmd == id) {
        cancel.cancel();
    }
    match id {
        x if x == vc::STORE::DIRECTORY.id && !set => Ok(fw.directory()),
        x if x == vc::STORE::PRESET_LOAD.id && set => {
            if slot >= SLOTS {
                return Err(VcStatus::VcAddress);
            }
            let Some(image) = fw.slots[slot].clone() else { return Err(VcStatus::VcState) };
            if fw.stuck_loads.contains(&(slot as u8)) {
                bulk_invalidated(fw, hub, SRC_PRESET);
                return Ok(vec![]);
            }
            fw.last_active = slot as u8;
            make_live(fw, t, hub, &image, SRC_PRESET);
            Ok(vec![])
        }
        x if x == vc::STORE::PRESET_SAVE.id && set => {
            if slot >= SLOTS {
                return Err(VcStatus::VcAddress);
            }
            fw.last_result = fw.save_result;
            if fw.save_result != 0 {
                return Ok(vec![]);
            }
            fw.saves += 1;
            fw.slots[slot] = Some(t.bulk.lock().unwrap().clone());
            fw.last_active = slot as u8;
            Ok(vec![])
        }
        x if x == vc::STORE::PRESET_DELETE.id && set => {
            if slot >= SLOTS {
                return Err(VcStatus::VcAddress);
            }
            if fw.slots[slot].take().is_none() {
                return Err(VcStatus::VcState);
            }
            fw.names[slot].clear();
            if fw.last_active as usize == slot {
                let factory = fw.factory.clone();
                make_live(fw, t, hub, &factory, SRC_PRESET);
            }
            Ok(vec![])
        }
        x if x == vc::STORE::RESET_SOUND.id && set => {
            // The sound only: the preset's options and the device stay.
            t.bulk.lock().unwrap()[OFF_BYPASS..OFF_PRESET_OPTIONS].copy_from_slice(&fw.factory[OFF_BYPASS..OFF_PRESET_OPTIONS]);
            bulk_invalidated(fw, hub, SRC_FACTORY);
            Ok(vec![])
        }
        x if x == vc::STORE::PRESET_RECALL.id => {
            let mut bulk = t.bulk.lock().unwrap();
            if set {
                bulk[OFF_PRESET_OPTIONS] = r.payload[0];
                if r.payload[0] & PRESET_RECALL_WIRING == 0 {
                    bulk[WIRING].copy_from_slice(&fw.wiring);
                }
                Ok(vec![])
            } else {
                Ok(vec![bulk[OFF_PRESET_OPTIONS]])
            }
        }
        x if x == vc::STORE::SAVE_STATE.id && !set => {
            let mut flags = if fw.held.is_some() { crate::saving::SAVE_HELD } else { 0 };
            if t.bulk.lock().unwrap()[OFF_PRESET_OPTIONS] & PRESET_RECALL_WIRING != 0 {
                flags |= crate::saving::SAVE_PRESET_WIRING;
            }
            flags |= fw.save_flags;
            let mut d = vec![0u8; 16];
            d[..2].copy_from_slice(&flags.to_le_bytes());
            d[2] = fw.last_result;
            d[4..8].copy_from_slice(&fw.saves.to_le_bytes());
            Ok(d)
        }
        x if x == vc::STORE::SAVE_HOLD.id && set => {
            match r.payload[0] {
                1 if fw.held.is_none() => {
                    let was = (fw.startup_mode, fw.default_slot, fw.startup_volume, fw.wiring.clone(), fw.regs.clone());
                    fw.held = Some(Box::new(was));
                }
                1 => {}
                end => {
                    fw.hold_ends.push(end);
                    let Some(was) = fw.held.take() else { return Err(VcStatus::VcState) };
                    if end == 2 {
                        (fw.startup_mode, fw.default_slot, fw.startup_volume, fw.wiring, fw.regs) = *was;
                        let mut bulk = t.bulk.lock().unwrap();
                        if bulk[OFF_PRESET_OPTIONS] & PRESET_RECALL_WIRING == 0 {
                            bulk[WIRING].copy_from_slice(&fw.wiring);
                        }
                    }
                }
            }
            Ok(vec![])
        }
        x if x == vc::STORE::PRESET_ACTIVE.id && !set => Ok(vec![fw.last_active]),
        x if x == vc::OUTPUT::SLOT_COUNT.id => {
            if set {
                let n = r.payload[0];
                edit_wiring(fw, t, |w| w[wiring::OUTPUT_BLOCK] = w[wiring::OUTPUT_BLOCK] & !wiring::OUTPUT_BLOCK_COUNT | n);
                Ok(vec![])
            } else {
                Ok(vec![read_field(&t.bulk.lock().unwrap(), |s| s.output_slot_count)])
            }
        }
        x if x == vc::OUTPUT::ENABLE.id => {
            if set {
                let off = if r.payload[0] == 0 { wiring::OUTPUT_BLOCK_OFF } else { 0 };
                edit_wiring(fw, t, |w| w[wiring::OUTPUT_BLOCK] = w[wiring::OUTPUT_BLOCK] & !wiring::OUTPUT_BLOCK_OFF | off);
                Ok(vec![])
            } else {
                Ok(vec![read_field(&t.bulk.lock().unwrap(), |s| s.outputs_on) as u8])
            }
        }
        // Three options, the second in use at first
        x if x == vc::OUTPUT::LATENCY_STATUS.id => {
            let id = fw.regs.get(&(vc::OUTPUT::LATENCY.id, 0)).map_or(2, |d| d[0]);
            Ok(vec![id, id, 0, 4, 0, 0, 0, 0, 0, 3, 0, 0])
        }
        x if x == vc::OUTPUT::LATENCY_OPTIONS.id => Ok((1..=3).flat_map(|id| [id, 0, 0, id, 0, 0, 0, id]).collect()),
        x if x == vc::STORE::PRESET_NAME.id => {
            if slot >= SLOTS {
                return Err(VcStatus::VcAddress);
            }
            if set {
                let len = r.payload.iter().position(|&b| b == 0).unwrap_or(r.payload.len());
                fw.names[slot] = String::from_utf8_lossy(&r.payload[..len]).into_owned();
                Ok(vec![])
            } else if fw.slots[slot].is_none() {
                Err(VcStatus::VcState)
            } else {
                let mut b = fw.names[slot].as_bytes().to_vec();
                b.push(0);
                Ok(b)
            }
        }
        x if x == vc::STORE::STARTUP.id && set => {
            fw.startup_mode = r.payload[0];
            fw.default_slot = r.payload[1];
            Ok(vec![])
        }
        x if x == vc::ROUTE::STARTUP_VOLUME.id => {
            if set {
                fw.startup_volume = (r.payload[0], f32::from_le_bytes([r.payload[1], r.payload[2], r.payload[3], r.payload[4]]));
                Ok(vec![])
            } else {
                Ok([&[fw.startup_volume.0][..], &fw.startup_volume.1.to_le_bytes()].concat())
            }
        }
        x if x == vc::ROUTE::USER_VOLUME.id => {
            let mut bulk = t.bulk.lock().unwrap();
            if set {
                let db = f32::from_le_bytes([r.payload[0], r.payload[1], r.payload[2], r.payload[3]]);
                *bulk = bulk_field(&bulk, |s| s.user_volume_db = db);
                Ok(vec![])
            } else {
                Ok(read_field(&bulk, |s| s.user_volume_db).to_le_bytes().to_vec())
            }
        }
        x if x == vc::ROUTE::MASTER_VOLUME.id => {
            let mut bulk = t.bulk.lock().unwrap();
            if set {
                let db = f32::from_le_bytes([r.payload[0], r.payload[1], r.payload[2], r.payload[3]]);
                *bulk = bulk_field(&bulk, |s| s.master_volume_db = db);
                Ok(vec![])
            } else {
                Ok(read_field(&bulk, |s| s.master_volume_db).to_le_bytes().to_vec())
            }
        }
        x if x == vc::ROUTE::USER_MUTE.id => {
            if set {
                fw.user_mute = r.payload[0] != 0;
                Ok(vec![])
            } else {
                Ok(vec![fw.user_mute as u8])
            }
        }
        x if x == vc::INPUT::SOURCE.id => {
            let current = read_field(&t.bulk.lock().unwrap(), |s| s.input_source);
            if set {
                let src = r.payload[0];
                if src != current {
                    let next = bulk_field(&t.bulk.lock().unwrap(), |s| s.input_source = src);
                    *t.bulk.lock().unwrap() = next;
                    source_changed(fw, hub, src);
                }
                Ok(vec![])
            } else {
                Ok(vec![current])
            }
        }
        x if x == vc::INPUT::SPDIF_RX_CONFIG.id && !set => Ok(vec![4, 1, 1, 5, 20, 21, 22]),
        // Both live in the bulk image as well; the commands read and write it.
        x if x == vc::INPUT::DECODE_CONFIG.id => {
            let mut bulk = t.bulk.lock().unwrap();
            if set {
                let d = &r.payload;
                *bulk = bulk_field(&bulk, |s| s.decode_config = [d[0], d[1], d[2]]);
                Ok(vec![])
            } else {
                let p = read_field(&bulk, |s| s.decode_config);
                Ok(vec![p[0], p[1], p[2], 0])
            }
        }
        x if x == vc::OUTPUT::DAC_MUTE_CONFIG.id => {
            let mut bulk = t.bulk.lock().unwrap();
            if set {
                let n = r.payload.len().min(8);
                bulk[OFF_DAC_HW_MUTE..OFF_DAC_HW_MUTE + n].copy_from_slice(&r.payload[..n]);
                Ok(vec![])
            } else {
                Ok(bulk[OFF_DAC_HW_MUTE..OFF_DAC_HW_MUTE + 8].to_vec())
            }
        }
        _ => {
            if set {
                fw.regs.insert((id, r.w_value), r.payload.clone());
                Ok(vec![])
            } else {
                Ok(fw.regs.get(&(id, r.w_value)).cloned().unwrap_or_else(|| vec![0; r.w_length as usize]))
            }
        }
    }
}
