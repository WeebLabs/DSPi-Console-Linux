//! A stateful fake DSPi for the backup engine tests: ten preset slots with
//! their bulk images and names, the directory and persistence modes, preset
//! load / save / delete and the factory reset (each moving the live bulk
//! image the core reads), the saved master volume, the user mute, the input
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

pub const IMAGE: &[u8] = include_bytes!("../testdata/v38_rp2350.bin");
pub const SLOTS: usize = 10;

#[derive(Clone, Default)]
pub struct Firmware {
    pub slots: [Option<Vec<u8>>; SLOTS],
    pub names: [String; SLOTS],
    pub last_active: u8,
    pub startup_mode: u8,
    pub default_slot: u8,
    /// 1 = with each preset, 0 = independent.
    pub output_config_mode: u8,
    pub master_volume_mode: u8,
    pub saved_master_volume: f32,
    pub user_mute: bool,
    /// The image a factory reset (or deleting the active slot) leaves live.
    pub factory: Vec<u8>,
    pub regs: HashMap<(u16, u16), Vec<u8>>,
    /// Commands (by id) the fake refuses with VC_ERR_STATE.
    pub refuse: HashSet<u16>,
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
    s.derive_input_flags();
    s
}

/// A preset's image: the base state with a few audible values changed.
pub fn preset_image(master_db: f32, user_db: f32, gain: f32, output_name: &str) -> Vec<u8> {
    let mut s = base_state();
    s.master_volume_db = master_db;
    s.user_volume_db = user_db;
    s.filters[0][0].gain = gain;
    let out = s.num_input_channels as usize;
    s.channel_names[out] = name_to_bytes(output_name);
    encode_bulk(&s)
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
        vec![m[0], m[1], self.startup_mode, self.default_slot, self.last_active, self.output_config_mode, self.master_volume_mode]
    }
}

impl Fake {
    /// A fake with `fw`, attached to a new core whose state is read from it
    /// as on a connect.
    pub fn new(fw: Firmware) -> (Fake, Mutex<DspiCore>) {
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
        c.state.device_name_supported = true;
        c.state.source_names_supported = true;
        c.state.device_name = name_bytes("Lounge");
        c.state.source_names[0] = name_bytes("PC");
        c.state.source_names[3] = name_bytes("TV");
        // What a connect reads besides the bulk image.
        c.refresh_params().unwrap();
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

/// A firmware with presets in slots 0, 2 and 5, slot 2 active, both modes
/// with-preset.
pub fn three_presets() -> Firmware {
    let mut fw = Firmware {
        factory: encode_bulk(&base_state()),
        last_active: 2,
        startup_mode: 1,
        default_slot: 0,
        output_config_mode: 1,
        master_volume_mode: 1,
        saved_master_volume: -40.0,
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
    let off = (OFF_INPUT_CONFIG as u16).to_le_bytes();
    notify(fw, hub, vec![0x02, 0x02, 0, seq, off[0], off[1], 1, 0, 3, 0, 0, 0, source]);
}

const SRC_PRESET: u8 = 3;
const SRC_FACTORY: u8 = 4;

/// Make `image` live as a load would: the persistence modes decide what of
/// the live state a load leaves alone.
fn make_live(fw: &mut Firmware, t: &MockTransport, hub: &NotifyHub, image: &[u8], source: u8) {
    let old = t.bulk.lock().unwrap().clone();
    let keep_master = fw.master_volume_mode == 0;
    let old_master = read_field(&old, |s| s.master_volume_db);
    let next = if keep_master { bulk_field(image, |s| s.master_volume_db = old_master) } else { image.to_vec() };
    let src = read_field(&next, |s| s.input_source);
    *t.bulk.lock().unwrap() = next;
    bulk_invalidated(fw, hub, source);
    // The firmware posts the source change only when it changes; the fake
    // posts it every time so a test need not wait out the settle.
    source_changed(fw, hub, src);
}

fn answer(fw: &mut Firmware, t: &MockTransport, hub: &NotifyHub, r: &CmdRequest) -> Result<Vec<u8>, VcStatus> {
    let id = r.id();
    let slot = r.w_value as usize;
    if r.dir == Dir::Set && fw.refuse.contains(&id) {
        return Err(VcStatus::VcState);
    }
    let set = r.dir == Dir::Set;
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
                make_live(fw, t, hub, &factory, SRC_FACTORY);
            }
            Ok(vec![])
        }
        x if x == vc::STORE::FACTORY_RESET.id && set => {
            let factory = fw.factory.clone();
            let keep = fw.master_volume_mode;
            fw.master_volume_mode = 1; // a reset sets the master volume too
            make_live(fw, t, hub, &factory, SRC_FACTORY);
            fw.master_volume_mode = keep;
            Ok(vec![])
        }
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
        x if x == vc::STORE::OUTPUT_CONFIG_MODE.id && set => {
            fw.output_config_mode = r.payload[0];
            Ok(vec![])
        }
        x if x == vc::ROUTE::MASTER_VOLUME_MODE.id && set => {
            fw.master_volume_mode = r.payload[0];
            Ok(vec![])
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
        x if x == vc::ROUTE::MASTER_VOLUME_SAVE.id && set => {
            fw.saved_master_volume = read_field(&t.bulk.lock().unwrap(), |s| s.master_volume_db);
            Ok(vec![])
        }
        x if x == vc::ROUTE::MASTER_VOLUME_SAVED.id && !set => Ok(fw.saved_master_volume.to_le_bytes().to_vec()),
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
                *bulk = bulk_field(&bulk, |s| s.decode_config_p1 = [(d[0] != 0) as u8 + 1, d[1] + 1, d[2] + 1]);
                Ok(vec![])
            } else {
                let p = read_field(&bulk, |s| s.decode_config_p1);
                Ok(vec![p[0].saturating_sub(1), p[1].saturating_sub(1), p[2].saturating_sub(1), 0])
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
