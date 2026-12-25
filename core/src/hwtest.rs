//! Opt-in tests against a real DSPi on the USB bus (after the macOS
//! Console's live sweep tests). They change the board's settings and leave it
//! with them; they never touch the preset slots other than the last one,
//! except `hw_device_backup_restore_round_trip` (DSPI_HW_BACKUP=restore),
//! which rewrites every slot from a backup it takes first, and
//! `hw_device_backup_after_erase` (DSPI_HW_BACKUP=erase), which empties it.
//!
//! ```text
//! cargo test --release hwtest -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! `hw_probe` runs on any firmware and reports what it found; the rest need a
//! board running a paged-protocol firmware (1.1.7 or later) and fail on a
//! legacy one.

use std::thread;
use std::time::{Duration, Instant};

use crate::protocol::*;
use crate::registry::vc;
use crate::rta::{RtaRequest, RTA_TAP_OUTPUT};
use crate::siggen::*;
use crate::state::*;
use crate::stats::*;
use crate::transport::{DeviceError, VcStatus, ProtocolState};
use crate::types::*;
use crate::DspiCore;

/// Open the first DSPi on the bus and read it the way the app does.
fn connect() -> DspiCore {
    let mut core = DspiCore::new();
    let devices = core.device_manager.scan();
    assert!(!devices.is_empty(), "no DSPi on the bus (or no permission: install 70-dspi.rules)");
    let d = &devices[0];
    let serial = String::from_utf8_lossy(&d.serial[..d.serial_len as usize]).into_owned();
    core.device_manager.select_device(&serial).expect("open the DSPi");
    core.fetch_all().expect("fetch_all");
    eprintln!("connected to {serial}: {:?}", core.device_manager.protocol());
    core
}

fn paged() -> DspiCore {
    let core = connect();
    assert!(
        matches!(core.device_manager.protocol(), ProtocolState::Paged { .. }),
        "these tests need a paged-protocol (1.1.7+) firmware, found {:?}",
        core.device_manager.protocol()
    );
    assert_eq!(core.state.compat, COMPAT_OK);
    core
}

fn settle(core: &DspiCore) {
    assert!(core.device_manager.band_writer().wait_idle(Duration::from_secs(3)), "band writer did not drain");
}

/// Re-read the device and return the state as it holds it.
fn reread(core: &mut DspiCore) -> DspState {
    settle(core);
    core.refresh_params().expect("refresh_params");
    core.state.clone()
}

fn close(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

#[test]
#[ignore]
fn hw_probe() {
    let mut core = connect();
    let s = &core.state;
    eprintln!(
        "protocol {:?}; firmware {}.{}.{} beta {}; compat {}; platform {}",
        core.device_manager.protocol(),
        s.fw_major, s.fw_minor, s.fw_patch, s.fw_beta, s.compat, s.platform_id
    );
    match core.device_manager.protocol() {
        ProtocolState::Legacy(info) => {
            // The version comes from the probe alone; nothing else is sent
            assert_eq!(core.state.compat, COMPAT_FIRMWARE_TOO_OLD);
            assert_eq!((s.fw_major, s.fw_minor), (info.fw_major, info.fw_minor));
            assert!(core.device_manager.device().is_none(), "a legacy board has no command handle");
            assert!(matches!(core.set_master_volume(-10.0), Err(DeviceError::NotConnected)));
            assert!(matches!(core.fetch_status(), Err(DeviceError::NotConnected)));
            assert!(!core.state.bulk_valid);
        }
        ProtocolState::Paged { major, .. } => {
            assert_eq!(major, 1);
            assert_eq!(core.state.compat, COMPAT_OK);
            assert!(core.state.bulk_valid);
        }
        other => panic!("unexpected protocol state {other:?}"),
    }
}

/// The bulk image decodes to a sane model.
#[test]
#[ignore]
fn hw_bulk_read_sanity() {
    let core = paged();
    let s = &core.state;
    assert_eq!(s.format_version, WIRE_FORMAT_VERSION as u8, "wire format");
    assert_eq!(s.bulk_raw.len(), BULK_PARAMS_SIZE);
    if s.platform_id == 1 {
        assert_eq!(s.num_output_channels, 8);
        assert_eq!(s.num_pin_outputs, 4);
    } else {
        assert_eq!(s.num_output_channels, 4);
        assert_eq!(s.num_pin_outputs, 2);
    }
    assert!(s.num_input_channels >= 2 && s.num_input_channels as usize <= MAX_INPUTS);
    assert_eq!(s.num_channels, s.num_input_channels + s.num_output_channels);
    for ch in 0..s.num_channels as usize {
        for b in &s.filters[ch] {
            assert!(b.freq > 0.0 && b.freq < 30000.0, "ch {ch}: freq {}", b.freq);
            assert!(b.q > 0.0 && b.q < 100.0, "ch {ch}: q {}", b.q);
        }
    }
    for o in 0..s.num_pin_outputs as usize {
        assert!(s.output_types[o] <= 2, "slot {o} type {}", s.output_types[o]);
    }
    eprintln!(
        "inputs {}, outputs {}, pins {:?}, R pins {:?}, types {:?}, input mask {}, S/PDIF rx count {}, decode {:?}",
        s.num_input_channels, s.num_output_channels, s.output_pins, s.output_pins_r, s.output_types,
        s.input_enable_mask, s.spdif_rx_count, s.decode_config
    );
}

/// A write of each command family, read back from the device.
#[test]
#[ignore]
fn hw_write_each_family() {
    let mut core = paged();
    let n_in = core.state.num_input_channels;
    let out_ch = n_in; // first output's wire channel

    // FILTER (band writer)
    let band = FilterParams { filter_type: FILTER_PEAKING, freq: 1234.0, q: 2.0, gain: -3.5, qp: 0.707, bypass: false };
    core.set_filter(out_ch, 3, band).unwrap();
    settle(&core);
    let back = core.fetch_filter(out_ch, 3).unwrap();
    assert_eq!(back.filter_type, FILTER_PEAKING);
    assert!(close(back.freq, 1234.0, 0.5) && close(back.gain, -3.5, 0.01) && close(back.q, 2.0, 0.01), "{back:?}");
    core.set_band_bypass(out_ch, 3, true).unwrap();
    settle(&core);
    assert!(core.fetch_filter(out_ch, 3).unwrap().bypass);
    core.set_band_bypass(out_ch, 3, false).unwrap();

    // ROUTE: preamp, matrix, output gain / mute / delay
    core.set_input_preamp(0, -4.0).unwrap();
    core.set_matrix_route(0, 1, true, -6.0, true).unwrap();
    core.set_output_gain(1, -2.5).unwrap();
    core.set_output_mute(2, true).unwrap();
    core.set_output_delay(1, 1.5).unwrap();
    core.set_delay(out_ch, 0.75).unwrap();
    // MASTER / LOUDNESS / CROSSFEED / LEVELLER
    core.set_master_volume(-12.0).unwrap();
    core.set_loudness(true).unwrap();
    core.set_crossfeed(true).unwrap();
    core.set_leveller_amount(40.0).unwrap();
    // FX
    core.set_psybass_param(PSYBASS_PARAM_CUTOFF, 90.0).unwrap();
    core.set_subharm_param(1, -3.0).unwrap();
    // LIMITER
    core.set_limiter_param(0, LIMITER_PARAM_THRESHOLD_DB, -6.0).unwrap();
    // NAMES
    core.set_channel_name(out_ch, "HW Test").unwrap();

    let want = core.state.clone();
    let got = reread(&mut core);
    assert!(close(got.input_preamp_db[0], -4.0, 0.01), "preamp {}", got.input_preamp_db[0]);
    assert!(got.matrix_routing[0][1] && got.matrix_invert[0][1] && close(got.matrix_gain[0][1], -6.0, 0.01));
    assert!(close(got.output_gain_db[1], -2.5, 0.01));
    assert!(got.output_muted[2]);
    assert!(close(got.output_delay_ms[1], want.output_delay_ms[1], 0.01), "{} vs {}", got.output_delay_ms[1], want.output_delay_ms[1]);
    assert!(close(got.channel_delays[out_ch as usize], want.channel_delays[out_ch as usize], 0.01));
    assert!(close(got.master_volume_db, -12.0, 0.01), "master {}", got.master_volume_db);
    assert!(got.loudness_enabled && got.crossfeed_enabled);
    assert!(close(got.leveller_amount, 40.0, 0.01));
    assert!(close(got.psybass_cutoff_hz, 90.0, 0.01));
    assert!(close(got.limiter_threshold_db[0], -6.0, 0.01));
    assert_eq!(core.fetch_channel_name(out_ch).unwrap(), "HW Test");
    assert_eq!(got.subharm, want.subharm, "subharmonic parameters");

    // PIN family: an output pin to a free GPIO and back (status codes)
    let slot = 1u8;
    let old = core.state.output_pins[slot as usize];
    let r = core.set_output_pin(slot, 15).unwrap();
    eprintln!("set_output_pin(1, 15) -> status {r}");
    if r == PIN_CONFIG_SUCCESS {
        assert_eq!(core.fetch_output_pin(slot).unwrap(), 15);
        assert_eq!(core.set_output_pin(slot, old).unwrap(), PIN_CONFIG_SUCCESS);
    }
    // An invalid pin answers the legacy invalid-pin code, not an error
    let bad = core.set_output_pin(slot, 25).unwrap();
    assert_ne!(bad, PIN_CONFIG_SUCCESS, "GPIO 25 must be refused");

    // Put things back
    core.set_matrix_route(0, 1, false, 0.0, false).unwrap();
    core.set_output_mute(2, false).unwrap();
    core.set_loudness(false).unwrap();
    core.set_crossfeed(false).unwrap();
    core.set_master_volume(0.0).unwrap();
    settle(&core);
}

/// Rapid band writes coalesce, and the newest one wins.
#[test]
#[ignore]
fn hw_band_writer_rapid() {
    let mut core = paged();
    let ch = core.state.num_input_channels;
    let start = Instant::now();
    let mut last = 0.0;
    for i in 0..400 {
        last = 100.0 + i as f32 * 10.0;
        let p = FilterParams { filter_type: FILTER_PEAKING, freq: last, q: 1.0, gain: (i % 24) as f32 - 12.0, qp: 0.707, bypass: false };
        core.set_filter(ch, 0, p).unwrap();
        core.set_filter(ch + 1, 0, p).unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    settle(&core);
    eprintln!("800 writes queued and drained in {:?}", start.elapsed());
    for c in [ch, ch + 1] {
        let back = core.fetch_filter(c, 0).unwrap();
        assert!(close(back.freq, last, 0.5), "ch {c}: {} != {last}", back.freq);
        assert!(close(back.gain, (399 % 24) as f32 - 12.0, 0.01));
    }
    let flat = FilterParams { filter_type: FILTER_FLAT, freq: 1000.0, q: 0.707, gain: 0.0, qp: 0.707, bypass: false };
    core.set_filter(ch, 0, flat).unwrap();
    core.set_filter(ch + 1, 0, flat).unwrap();
    settle(&core);
}

/// The device notifies our writes, attributed to our own session, and they
/// are not applied twice; a sequence of packets arrives in order.
#[test]
#[ignore]
fn hw_notifications() {
    let mut core = paged();
    let hub = core.device_manager.notify_hub();
    // Whatever the board still had queued from before this connection
    thread::sleep(Duration::from_millis(300));
    core.process_notifications();
    let before = hub.monitor.read_after(0, |_| {});
    core.set_master_volume(-20.0).unwrap();
    core.set_output_gain(0, -1.0).unwrap();
    thread::sleep(Duration::from_millis(300));
    let mut lines = Vec::new();
    hub.monitor.read_after(before, |e| lines.push(e.text.clone()));
    eprintln!("notifications: {lines:#?}");
    assert!(!lines.is_empty(), "no notification arrived for our writes");
    let r = core.process_notifications();
    eprintln!("process_notifications: flags {:#x}", r.flags);
    assert_eq!(r.flags & crate::notify::NOTIFY_REFRESHED, 0, "own echoes must not force a refresh");
    assert!(close(core.state.master_volume_db, -20.0, 0.01));
    core.set_master_volume(0.0).unwrap();
    core.set_output_gain(0, 0.0).unwrap();
}

/// A refused write is reported with the device's reason.
#[test]
#[ignore]
fn hw_refusal_reported() {
    let core = paged();
    let dev = core.device_manager.device().unwrap();
    let refusals = core.device_manager.refusals();
    while refusals.take().is_some() {}
    // Output 15 does not exist: the device STALLs and LAST_RESULT says why
    let r = dev.send_ok(&vc::ROUTE::OUTPUT_GAIN, 15, &0.0f32.to_le_bytes());
    eprintln!("bad write -> {r:?}");
    let status = r.expect_err("the device accepted an impossible write").status();
    assert!(status.is_some() && status != Some(VcStatus::Ok));
    let refusal = refusals.take().expect("refusal queued");
    eprintln!("{} / {}", refusal.message(), refusal.detail());
    assert!(refusal.message().starts_with("Device refused a change: "));
    assert!(refusal.detail().contains("ROUTE.OUTPUT_GAIN"));
    // The link still works afterwards
    assert!(dev.get(&vc::SYS::PLATFORM, 0).is_ok());
}

/// Bulk SET round trip: change values in the state, write the whole image,
/// read it back.
#[test]
#[ignore]
fn hw_bulk_set_round_trip() {
    let mut core = paged();
    let original = core.state.clone();
    core.state.output_gain_db[3] = -7.5;
    core.state.channel_delays[0] = 2.0;
    core.state.spatial[0] = 110.0;
    core.state.filters[2][5] = FilterParams { filter_type: FILTER_PEAKING, freq: 777.0, q: 1.5, gain: 2.0, qp: 0.707, bypass: false };
    core.apply_all_params().expect("apply_all_params");
    let got = reread(&mut core);
    assert!(close(got.output_gain_db[3], -7.5, 0.01), "{}", got.output_gain_db[3]);
    assert!(close(got.filters[2][5].freq, 777.0, 0.5));
    assert!(close(got.spatial[0], 110.0, 0.01), "spatial width {}", got.spatial[0]);
    eprintln!("channel delay 0 after bulk: {}", got.channel_delays[0]);
    // The sections it did not touch, and the device's, are as they were
    assert_eq!(&got.bulk_raw[OFF_UPMIX..OFF_LINKS], &original.bulk_raw[OFF_UPMIX..OFF_LINKS]);
    assert_eq!(&got.bulk_raw[OFF_PRESET_OPTIONS..], &original.bulk_raw[OFF_PRESET_OPTIONS..]);
    core.state = original;
    core.apply_all_params().expect("restore");
}

#[test]
#[ignore]
fn hw_status_stats_siggen() {
    let mut core = paged();
    let st = core.fetch_status().expect("levels");
    eprintln!("status: cpu {}/{} active inputs {} channels {}", st.cpu0, st.cpu1, st.active_input_channels, st.num_channels);
    assert_eq!(st.num_channels, core.state.num_channels);
    let clock = core.fetch_stat(STAT_CLOCK_HZ).unwrap();
    let rate = core.fetch_stat(STAT_SAMPLE_RATE).unwrap();
    let temp = core.fetch_stat(STAT_TEMPERATURE).unwrap();
    eprintln!("clock {clock} Hz, rate {rate} Hz, temp {temp}");
    assert!(clock > 100_000_000, "clock {clock}");
    let b = core.fetch_buffer_stats().unwrap();
    eprintln!("buffers: {} slots, streaming {}", b.num_spdif, b.streaming);
    assert_eq!(b.num_spdif, core.state.num_pin_outputs);
    core.dev().unwrap().reset_buffer_stats().unwrap();
    eprintln!("core 1 mode {}", core.fetch_core1_mode().unwrap());

    let caps = core.dev().unwrap().fetch_siggen_caps().expect("siggen caps");
    eprintln!("siggen: {} types", caps.type_count);
    let mut cfg = core.dev().unwrap().fetch_siggen_config().unwrap();
    cfg.signal_type = 0;
    cfg.channel_mask = 0b1;
    cfg.level_db = -60.0;
    cfg.duration_ms = 0;
    core.dev().unwrap().set_siggen_config(&cfg).unwrap();
    core.dev().unwrap().siggen_control(SIGGEN_CTL_START).unwrap();
    thread::sleep(Duration::from_millis(300));
    let s = core.dev().unwrap().fetch_siggen_status().unwrap();
    eprintln!("siggen status {s:?}");
    assert_ne!(s.state, 0, "generator should be running");
    core.dev().unwrap().siggen_control(SIGGEN_CTL_STOP_NOW).unwrap();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(core.dev().unwrap().fetch_siggen_status().unwrap().state, 0);
}

#[test]
#[ignore]
fn hw_rta() {
    let mut core = paged();
    // Something to analyse with no host streaming: pink noise on output 1
    let mut cfg = core.dev().unwrap().fetch_siggen_config().unwrap();
    cfg.signal_type = 1;
    cfg.channel_mask = 0b1;
    cfg.level_db = -50.0;
    cfg.duration_ms = 0;
    core.dev().unwrap().set_siggen_config(&cfg).unwrap();
    core.dev().unwrap().siggen_control(SIGGEN_CTL_START).unwrap();

    core.device_manager.start_rta();
    let hub = core.device_manager.rta_hub();
    let wait = |what: &str, ok: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !ok() {
            thread::sleep(Duration::from_millis(100));
        }
        eprintln!("{what}: {}", ok());
    };
    hub.set_request(RtaRequest { tap: RTA_TAP_OUTPUT, mask: 0b11, wants_bins: false, fft_order: 0, avg_ms: 200, peak_decay_db_s: 20 });
    wait("bands", &|| { let s = hub.snapshot(); s.running && s.count == 2 && s.frames_per_s > 0 });
    let snap = hub.snapshot();
    eprintln!("rta caps supported {}, {} bands; running {} count {} fps {} populated {:#x}",
              hub.caps().supported, hub.caps().max_bands, snap.running, snap.count, snap.frames_per_s, snap.populated);
    assert!(hub.caps().supported);
    assert!(snap.running && snap.count == 2, "analyser did not run");
    // Bins for one channel
    hub.set_request(RtaRequest { tap: RTA_TAP_OUTPUT, mask: 0b1, wants_bins: true, fft_order: 0, avg_ms: 200, peak_decay_db_s: 20 });
    wait("bins", &|| hub.snapshot().bins_count > 0);
    let snap = hub.snapshot();
    eprintln!("bins {} (channel {}, {} Hz)", snap.bins_count, snap.bins_channel, snap.bins_sample_rate);
    hub.set_request(RtaRequest::default());
    core.dev().unwrap().siggen_control(SIGGEN_CTL_STOP_NOW).unwrap();
    thread::sleep(Duration::from_millis(300));
    assert!(snap.bins_count > 0, "no FFT bins");
}

/// Save, name, read back, load and delete the last preset slot.
#[test]
#[ignore]
fn hw_presets() {
    let mut core = paged();
    let slot = (MAX_PRESETS - 1) as u8;
    let active = core.get_preset_active().unwrap();
    assert_eq!(core.save_preset(slot).unwrap(), PRESET_OK);
    core.set_preset_name(slot, "HW Sweep").unwrap();
    assert_eq!(core.get_preset_name(slot).unwrap(), "HW Sweep");
    let dir = core.get_preset_directory().unwrap();
    assert!(dir.occupied_mask & (1 << slot) != 0, "{dir:?}");
    thread::sleep(Duration::from_millis(300));
    core.process_notifications();
    assert_eq!(core.load_preset(slot).unwrap(), PRESET_OK);
    assert_eq!(core.get_preset_active().unwrap(), slot);
    // The load is announced (PRESET_LOADED, then BULK_INVALIDATED from the
    // preset source); load_preset already read the parameters, so the
    // announcement of our own load is not read again (macOS
    // suppressDeviceResync)
    thread::sleep(Duration::from_millis(300));
    let r = core.process_notifications();
    eprintln!("after load: flags {:#x}", r.flags);
    assert_ne!(r.flags & crate::notify::NOTIFY_PRESET, 0);
    assert_eq!(r.flags & crate::notify::NOTIFY_REFRESHED, 0, "our own load is read once");
    // A load from elsewhere is still read: the window has passed
    thread::sleep(Duration::from_millis(3200));
    assert_eq!(core.load_preset(slot).unwrap(), PRESET_OK);
    core.own_load_refreshed = None;
    thread::sleep(Duration::from_millis(300));
    let r = core.process_notifications();
    assert_ne!(r.flags & crate::notify::NOTIFY_REFRESHED, 0, "a load this core did not make is re-read");
    assert_eq!(core.delete_preset(slot).unwrap(), PRESET_OK);
    let dir = core.get_preset_directory().unwrap();
    assert!(dir.occupied_mask & (1 << slot) == 0);
    if active < MAX_PRESETS as u8 && active != slot && dir.occupied_mask & (1 << active) != 0 {
        core.load_preset(active).unwrap();
    }
}

/// Restart the board into its USB bootloader (paged: SYS.ENTER_BOOTLOADER;
/// legacy: the old 0xF0 request), as the firmware updater does. Only with
/// DSPI_HW_BOOTLOADER=1: the board leaves the bus and comes back as a BOOTSEL
/// drive, and stays there until an image is written to it.
#[test]
#[ignore]
fn hw_enter_bootloader() {
    if std::env::var("DSPI_HW_BOOTLOADER").as_deref() != Ok("1") {
        eprintln!("skipped: set DSPI_HW_BOOTLOADER=1");
        return;
    }
    let mut core = connect();
    eprintln!("sending the bootloader request over {:?}", core.device_manager.protocol());
    core.enter_bootloader().expect("bootloader request");
    // The board comes back as a BOOTSEL drive (1.1.6 after ~10 s, 1.1.7
    // right after the status stage): Raspberry Pi 2e8a:000f (RP2350) or 0003
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        let bootsel = rusb::devices().map(|l| {
            l.iter().any(|d| d.device_descriptor().is_ok_and(|x| x.vendor_id() == 0x2E8A && matches!(x.product_id(), 0x000F | 0x0003)))
        });
        if bootsel.unwrap_or(false) {
            eprintln!("BOOTSEL after {:?}", start.elapsed());
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!("the board did not enter its bootloader");
}

/// Capture the board's bulk image as the fixture `bulk_image_tests` reads
/// (src/testdata/v42_rp2350.bin). Some sections are filled first so the
/// image is not all defaults: names, a band, crossovers, matrix gains and
/// both upmix profiles. Only with DSPI_HW_CAPTURE=1, since it overwrites the fixture.
#[test]
#[ignore]
fn hw_capture_bulk_image() {
    if std::env::var("DSPI_HW_CAPTURE").as_deref() != Ok("1") {
        eprintln!("skipped: set DSPI_HW_CAPTURE=1");
        return;
    }
    let mut core = paged();
    assert_eq!(core.state.platform_id, 1, "the fixture is an RP2350 image");
    let s = &mut core.state;
    s.filters[1][3] = FilterParams { filter_type: FILTER_PEAKING, freq: 1234.0, q: 2.5, gain: -4.5, qp: 0.707, bypass: true };
    s.xover[9][0] = FilterParams { filter_type: 34, freq: 80.0, q: 0.707, gain: 0.0, qp: 0.707, bypass: false };
    s.matrix_gain[0][2] = -6.0;
    s.matrix_routing[0][2] = true;
    s.matrix_invert[1][3] = true;
    s.output_delay_ms[1] = 1.25;
    s.spatial_enabled = true;
    let mut p = crate::upmix::profiles(s);
    p[0].routes[2] = crate::upmix::UpmixRoute { out_mask: 0x0C, trim_q1: -6, invert: true };
    p[1].base[3] = 55.0;
    p[1].src_a = 2;
    p[1].src_b = 3;
    p[1].active_counts = 0x02;
    crate::upmix::set_profiles(s, &p);
    let name = b"Capture";
    s.channel_names[0] = [0; CHANNEL_NAME_LEN];
    s.channel_names[0][..name.len()].copy_from_slice(name);
    core.apply_all_params().expect("apply_all_params");
    thread::sleep(Duration::from_millis(200));
    let got = reread(&mut core);
    assert_eq!(got.bulk_raw.len(), BULK_PARAMS_SIZE);
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/testdata/v42_rp2350.bin");
    std::fs::write(path, &got.bulk_raw[..]).expect("write the fixture");
    eprintln!("wrote {} bytes to {path}", got.bulk_raw.len());
}

/// Import the macOS-written fixtures with every option, the way the app does,
/// and check what the device then holds.
#[test]
#[ignore]
fn hw_import_preset() {
    use crate::presetfile::{parse, IMPORT_HARDWARE, IMPORT_VOLUMES};
    let mut core = paged();
    // UART control's default pins are the file's I2S data pins on some boards
    core.set_uart(UartConfig { enabled: false, ..core.state.uart }).unwrap();
    let doc = parse(include_str!("testdata/macos_1.1.7.dspipreset")).unwrap();
    let r = core.import_preset(&doc, IMPORT_HARDWARE | IMPORT_VOLUMES).expect("import 1.1.7 file");
    eprintln!("1.1.7 file: {:#?}", r.lines);
    let got = reread(&mut core);
    eprintln!(
        "types {:?} pins {:?} R {:?} levels {:?} mask {} count {} source {} decode {:?} limiter {:?} groups {:?}",
        got.output_types, got.output_pins, got.output_pins_r, got.pwm_levels, got.input_enable_mask, got.spdif_rx_count,
        got.input_source, got.decode_config, got.limiter_enabled, got.limiter_link_group
    );
    assert!(!r.lines.iter().any(|l| l.contains("GPIO 6 is held by Output 1")), "an output does not stand in its own way");
    assert_eq!(got.spdif_rx_count, 2);
    assert_ne!(got.input_enable_mask & INPUT_ENABLE_I2S, 0, "I2S block on");
    assert_eq!(got.decode_config, [0, 2, 0]);
    assert_eq!(got.input_source, INPUT_SOURCE_USB, "Bluetooth is skipped, the source stays");
    let p = crate::upmix::profiles(&got);
    assert_eq!((p[1].src_a, p[1].src_b, p[1].active_counts), (2, 3, 0x02));
    assert_eq!(p[0].routes[5].out_mask, 0x40);
    assert!(got.limiter_enabled[0] && got.limiter_enabled[1]);
    assert_eq!((got.limiter_link_group[0], got.limiter_link_group[1]), (1, 1));

    let doc = parse(include_str!("testdata/macos_1.1.6.dspipreset")).unwrap();
    let r = core.import_preset(&doc, IMPORT_HARDWARE).expect("import 1.1.6 file");
    eprintln!("1.1.6 file: {:#?}", r.lines);
    let got = reread(&mut core);
    eprintln!("types {:?} mask {} count {} source {}", got.output_types, got.input_enable_mask, got.spdif_rx_count, got.input_source);
    assert_eq!(got.input_source, INPUT_SOURCE_I2S);
    assert_eq!(got.output_types, [0, 0, 0, 0]);
    // Back to a plain board
    assert_eq!(core.reset_sound().expect("sound reset"), FLASH_OK);
    core.set_input_source_and_wait(INPUT_SOURCE_USB).unwrap();
}

/// Poll the latency status until the device has applied a change (macOS
/// setOutputLatency: up to 40 x 100 ms), then re-read the table.
fn wait_latency(core: &mut DspiCore) {
    for _ in 0..40 {
        thread::sleep(Duration::from_millis(100));
        if matches!(core.fetch_latency_status(), Ok(s) if !s.pending) {
            break;
        }
    }
    core.fetch_output_latency().expect("latency after the change");
}

/// Output latency: the option table, a change and its read-back, and the
/// device's refusals (an unknown id; a below-3 ms option while a slot is PWM).
#[test]
#[ignore]
fn hw_output_latency() {
    let mut core = paged();
    core.fetch_output_latency().expect("OUTPUT.LATENCY_STATUS");
    let s = core.state.latency;
    let table = &core.state.latency_options[..core.state.latency_option_count as usize];
    eprintln!("latency status {s:?}");
    for o in table {
        eprintln!("  option {o:?}");
    }
    assert!(core.state.latency_supported);
    assert_eq!(table.len(), s.option_count as usize);
    assert!(table.iter().any(|o| o.id == LATENCY_DEFAULT_ID));
    assert!(s.target_frames > 0 && (s.target_frames as u32) < OUTPUT_RING_FRAMES, "target {}", s.target_frames);
    let original = s.requested_id;
    let refusals = core.device_manager.refusals();
    while refusals.take().is_some() {}

    // A change is stored and applied, then reads back
    let other = if original == 6 { 7 } else { 6 };
    core.set_output_latency(other).expect("set latency");
    wait_latency(&mut core);
    eprintln!("after {other}: {:?}", core.state.latency);
    assert_eq!(core.state.latency.requested_id, other);
    assert!(!core.state.latency.pending);

    // An id the table lacks is refused with VC_ERR_VALUE, and reported
    let r = core.set_output_latency(99);
    eprintln!("id 99 -> {r:?}");
    assert_eq!(r.unwrap_err().status(), Some(VcStatus::VcValue));
    let refusal = refusals.take().expect("refusal queued");
    eprintln!("{} / {}", refusal.message(), refusal.detail());
    assert!(refusal.detail().contains("OUTPUT.LATENCY"));
    core.fetch_output_latency().unwrap();
    assert_eq!(core.state.latency.requested_id, other, "a refused id must not be stored");

    // Below 3 ms with a PWM slot: VC_ERR_STATE
    let all = core.state.num_pin_outputs;
    let slots0 = run_slots(&mut core, all);
    let slot = all - 1;
    let kind = core.state.output_types[slot as usize];
    let pin_l = core.state.output_pins[slot as usize];
    let pin_r = core.state.output_pins_r[slot as usize];
    eprintln!("slot {slot}: type {kind}, pins {pin_l}/{pin_r}");
    // A PWM slot needs both pins on one PWM slice (an even GPIO and the next):
    // move it to a free pair first
    let mut pwm = core.set_output_type(slot, OUTPUT_TYPE_PWM).expect("output type");
    for base in [20u8, 18, 26, 16, 14, 12] {
        if pwm == PIN_CONFIG_SUCCESS {
            break;
        }
        let l = core.set_output_pin(slot, base).unwrap_or(0xFF);
        let r = core.set_output_pin_r(slot, base + 1).unwrap_or(0xFF);
        if l == PIN_CONFIG_SUCCESS && r == PIN_CONFIG_SUCCESS {
            pwm = core.set_output_type(slot, OUTPUT_TYPE_PWM).expect("output type");
        }
        eprintln!("pins {base}/{} -> {l}/{r}, PWM {pwm}", base + 1);
    }
    eprintln!("slot {slot} to PWM -> {pwm}");
    if pwm == PIN_CONFIG_SUCCESS {
        thread::sleep(Duration::from_millis(300));
        assert!(core.any_slot_pwm());
        let r = core.set_output_latency(1);
        eprintln!("0.67 ms with PWM -> {r:?}");
        assert_eq!(r.unwrap_err().status(), Some(VcStatus::VcState));
        assert!(refusals.take().is_some());
        core.fetch_output_latency().unwrap();
        let t = &core.state.latency_options[..core.state.latency_option_count as usize];
        eprintln!("table with PWM: {t:?}");
        assert_eq!(core.set_output_type(slot, kind).unwrap(), PIN_CONFIG_SUCCESS, "restore the slot type");
        thread::sleep(Duration::from_millis(300));
    } else {
        eprintln!("could not switch slot {slot} to PWM here; PWM refusal not exercised");
    }
    if core.state.output_pins[slot as usize] != pin_l {
        assert_eq!(core.set_output_pin(slot, pin_l).unwrap(), PIN_CONFIG_SUCCESS, "restore the slot pin");
    }
    if core.state.output_pins_r[slot as usize] != pin_r {
        let _ = core.set_output_pin_r(slot, pin_r);
    }

    run_slots(&mut core, slots0);
    core.set_output_latency(original).expect("restore latency");
    wait_latency(&mut core);
    assert_eq!(core.state.latency.requested_id, original);
}

/// Board and source names: read, write, the device's echo (NOTIFY 0x10 /
/// 0x0F), read-back, and clearing.
#[test]
#[ignore]
fn hw_names() {
    let mut core = paged();
    assert!(core.state.device_name_supported, "SYS.DEVICE_NAME");
    assert!(core.state.source_names_supported, "INPUT.SOURCE_NAME");
    let name = |b: &[u8; NAME_LEN]| String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(NAME_LEN)]).into_owned();
    let original_board = name(&core.state.device_name);
    let original_i2s = name(&core.state.source_names[INPUT_SOURCE_I2S as usize]);
    eprintln!("board name {original_board:?}; source names {:?}",
              core.state.source_names.iter().map(name).collect::<Vec<_>>());
    thread::sleep(Duration::from_millis(300));
    core.process_notifications();

    core.set_device_name("HW sweep board\u{e9}").unwrap();
    core.set_source_name(INPUT_SOURCE_I2S, "Turntable").unwrap();
    // Stored in flash on the main loop, then echoed
    let mut flags = 0;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        thread::sleep(Duration::from_millis(100));
        flags |= core.process_notifications().flags;
        if flags & crate::notify::NOTIFY_NAMES != 0 && name(&core.state.device_name) == "HW sweep board" {
            break;
        }
    }
    eprintln!("flags {flags:#x}, board {:?}, I2S {:?}", name(&core.state.device_name),
              name(&core.state.source_names[INPUT_SOURCE_I2S as usize]));
    assert_ne!(flags & crate::notify::NOTIFY_NAMES, 0, "no name notification");
    thread::sleep(Duration::from_millis(300));
    core.state.device_name = [0; NAME_LEN];
    core.state.source_names = [[0; NAME_LEN]; SOURCE_NAME_SLOTS];
    core.fetch_device_name().unwrap();
    core.fetch_source_names().unwrap();
    assert_eq!(name(&core.state.device_name), "HW sweep board");
    assert_eq!(name(&core.state.source_names[INPUT_SOURCE_I2S as usize]), "Turntable");
    assert_eq!(core.state.source_title(INPUT_SOURCE_I2S), "Turntable");

    // Empty restores the built-in name
    core.set_source_name(INPUT_SOURCE_I2S, "").unwrap();
    core.set_device_name("").unwrap();
    thread::sleep(Duration::from_millis(800));
    core.process_notifications();
    core.fetch_device_name().unwrap();
    core.fetch_source_names().unwrap();
    assert_eq!(name(&core.state.device_name), "");
    assert_eq!(core.state.source_title(INPUT_SOURCE_I2S), "I2S");

    // Put back what the board had
    if !original_board.is_empty() {
        core.set_device_name(&original_board).unwrap();
    }
    if !original_i2s.is_empty() {
        core.set_source_name(INPUT_SOURCE_I2S, &original_i2s).unwrap();
    }
    thread::sleep(Duration::from_millis(500));
}

/// Output ring health and the buffer fill against the 512-frame ring.
#[test]
#[ignore]
fn hw_ring_health() {
    let core = paged();
    let h = core.fetch_ring_health().expect("ring health read").expect("firmware has the latency setting");
    eprintln!("ring health {h:?}");
    assert!(h.target_frames > 0 && (h.target_frames as u32) < OUTPUT_RING_FRAMES);
    assert!((500..=10_000).contains(&h.target_us), "target {} us", h.target_us);
    assert!(h.batch_frames > 0 && h.batch_frames < h.target_frames.max(64) * 2, "batch {}", h.batch_frames);
    if h.has_lowest_fill {
        assert!(h.lowest_fill <= OUTPUT_RING_FRAMES, "lowest {}", h.lowest_fill);
    }
    for _ in 0..3 {
        let b = core.fetch_buffer_stats().unwrap();
        for i in 0..b.num_spdif as usize {
            let raw = b.spdif[i];
            let ring = raw.rescaled_to_ring();
            eprintln!("slot {i}: {}% raw ({} centi), {:.2}% of the ring, watermarks {}-{}%",
                      raw.fill_pct, raw.fill_centi, ring.precise_fill_pct(), ring.min_pct, ring.max_pct);
            assert!(ring.precise_fill_pct() <= 100.0);
            // The precise field agrees with the whole-percent one
            if raw.fill_centi != 0 {
                assert!((raw.fill_centi as f64 / 100.0 - raw.fill_pct as f64).abs() <= 7.0);
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}

// ═══════════════════════════════════════════════════════════════════
// Pins and I/O (firmware 1.1.7 pin map)
// ═══════════════════════════════════════════════════════════════════

use crate::pinmap::{self, AvailKey, PickerMode, PinSupport, PINMAP_RETRY_LATER, PINMAP_RETRY_SOON};

/// Refresh the pin map, retrying a BUSY answer the way the app does.
fn pin_refresh(core: &mut DspiCore, force: bool) {
    for _ in 0..20 {
        let r = core.refresh_pin_map(force);
        if r & (PINMAP_RETRY_SOON | PINMAP_RETRY_LATER) == 0 {
            return;
        }
        thread::sleep(Duration::from_millis(250));
    }
    panic!("the pin map stayed busy");
}

/// A watched, freshly swept pin map.
fn pin_core() -> DspiCore {
    let mut core = paged();
    core.pin_map.watch(true);
    pin_refresh(&mut core, true);
    assert_eq!(core.pin_map().support, PinSupport::Supported);
    core
}

/// The RP2350 default output data pins (macOS resetPins).
const OUTPUT_PIN_DEFAULTS: [u8; 4] = [6, 7, 8, 9];

/// The board back to its default output pins and plain types.
fn restore_outputs(core: &mut DspiCore, types: &[u8]) {
    for (slot, &t) in types.iter().enumerate() {
        if core.state.output_types[slot] != t {
            let _ = core.set_output_type(slot as u8, t);
        }
    }
    let n = (core.state.num_pin_outputs as usize).min(OUTPUT_PIN_DEFAULTS.len());
    let moves: Vec<(usize, u8)> = (0..n).map(|i| (i, OUTPUT_PIN_DEFAULTS[i])).collect();
    let (problems, notes) = core.move_output_pins(&moves, true);
    eprintln!("restore outputs: problems {problems:?} notes {notes:?}");
    assert!(problems.is_empty(), "{problems:?}");
}

/// SYS.PIN_STATE / PIN_CLAIMS read and decode, and agree with the state the
/// app read; every availability answer decodes at the same generation.
#[test]
#[ignore]
fn hw_pin_map_read() {
    let mut core = pin_core();
    let snap = core.pin_map().clone();
    let st = snap.state.expect("PIN_STATE");
    eprintln!("pin state {st:?}");
    eprintln!("gpios {:?}", st.gpios());
    for c in &snap.claims {
        eprintln!("  claim {c:?} -> {}", core.pin_namer().owner_name(c));
    }
    assert_eq!(st.claim_count as usize, snap.claims.len());
    assert!(!snap.claims.is_empty());
    // Every output slot in use holds its pin (fn OUTPUT or PWM, active)
    for slot in 0..core.state.output_slot_count {
        let pin = core.state.output_pins[slot as usize];
        assert!(
            snap.claims.iter().any(|c| c.gpio == pin && c.index == slot && c.active
                && (c.function == pinmap::function::OUTPUT || c.function == pinmap::function::PWM_OUT)),
            "output slot {slot} on GPIO {pin} is not claimed"
        );
        assert!(st.gpios().contains(&pin));
    }
    eprintln!("swept at {:?}", snap.swept_generation);
    assert_eq!(snap.swept_generation, Some(st.generation));
    for (k, a) in &snap.avail {
        eprintln!(
            "  {:<10} status {} flags {:#x} groups {} gen {} valid {:?} free {:?}",
            k.name(), a.status, a.flags, a.masks.len(), a.generation, a.valid_pins(0), a.free_pins(0)
        );
        assert_eq!(a.generation, st.generation, "{} answered at another generation", k.name());
    }
    // Each function the board has answered
    for k in [AvailKey::Output(0), AvailKey::Pwm(0), AvailKey::Bck(0), AvailKey::SpdifRx(0), AvailKey::I2sRx(0), AvailKey::DacMute, AvailKey::Uart, AvailKey::I2c] {
        assert!(snap.avail.contains_key(&k), "no availability for {}", k.name());
    }
    // The current output pin is valid for its slot and not free to anyone else
    let o0 = &snap.avail[&AvailKey::Output(0)];
    let p0 = core.state.output_pins[0];
    assert!(o0.is_valid(p0, 0));
    // A picker for output 1 lists the other outputs' pins disabled, with the owner named
    let rows = core.pin_choices("output:0", Some(PickerMode::Claim), pinmap::function::OUTPUT, 0, 0, None, Some(p0), false);
    let p1 = core.state.output_pins[1];
    let held = rows.iter().find(|r| r.pin == p1).expect("output 2's pin listed");
    eprintln!("output 1 picker, GPIO {p1}: {held:?}");
    assert!(!held.enabled);
    assert_eq!(held.note.as_deref(), Some("Output 2"));
    assert!(rows.iter().find(|r| r.pin == p0).unwrap().enabled, "the current pin stays pickable");
    // Control Surfaces: the per-slot, per-type answers for a watched slot
    core.cs_fetch_all().expect("CS caps");
    core.pin_map.watch_cs(0, true);
    pin_refresh(&mut core, true);
    let cs = core.pin_map().cs.clone();
    for ((slot, t), a) in &cs {
        eprintln!("  cs {slot}:{t} status {} flags {:#x} groups {} free {:?} shareable {:#x}",
                  a.status, a.flags, a.masks.len(), a.free_pins(0), a.shareable);
    }
    if core.cs.types.iter().skip(1).any(|t| t.1 > 0) {
        assert!(!cs.is_empty(), "no Control Surfaces answers for a watched slot");
        assert!(cs.keys().all(|&(slot, _)| slot == 0));
    }
    core.pin_map.watch_cs(0, false);
    let json = serde_json::to_string(&core.pin_map_json()).unwrap();
    eprintln!("pin map JSON {} bytes", json.len());
    assert!(json.contains("\"owner\":\"Output 1\""));
}

/// Moving output pins (macOS movePins), a swap included; a held pin is
/// refused and the holder named; NOTIFY 0x11 reports the new generation.
#[test]
#[ignore]
fn hw_pin_move() {
    let mut core = pin_core();
    let types: Vec<u8> = core.state.output_types[..core.state.num_pin_outputs as usize].to_vec();
    let (a, b) = (core.state.output_pins[0], core.state.output_pins[1]);
    let gen0 = core.pin_map().pin_generation().unwrap();
    thread::sleep(Duration::from_millis(200));
    core.process_notifications();

    // A pin another output holds: PIN_IN_USE, and who holds it
    let st = core.set_output_pin(0, b).unwrap();
    eprintln!("output 1 -> GPIO {b}: status {st}");
    assert_eq!(st, PIN_CONFIG_PIN_IN_USE);
    let why = core.describe_pin_conflict(Some((pinmap::function::OUTPUT, 0)), &[b]).expect("holder");
    eprintln!("conflict: {why}");
    assert_eq!(why, format!("GPIO {b} is held by Output 2"));
    assert_eq!(core.state.output_pins[0], a, "a refused pin must not be stored");

    // A swap through a free pin, in order
    let (problems, notes) = core.move_output_pins(&[(0, b), (1, a)], false);
    eprintln!("swap: problems {problems:?} notes {notes:?}");
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!((core.state.output_pins[0], core.state.output_pins[1]), (b, a));
    let got = reread(&mut core);
    assert_eq!((got.output_pins[0], got.output_pins[1]), (b, a));

    // NOTIFY 0x11 with the new generation
    thread::sleep(Duration::from_millis(300));
    let r = core.process_notifications();
    eprintln!("after the swap: flags {:#x}, pin generation {}", r.flags, r.pin_generation);
    assert_ne!(r.flags & crate::notify::NOTIFY_PIN_MAP, 0, "no pin map notification");
    assert_ne!(r.pin_generation, gen0);
    pin_refresh(&mut core, false);
    let snap = core.pin_map().clone();
    assert_eq!(snap.pin_generation(), Some(r.pin_generation));
    assert!(snap.claims.iter().any(|c| c.gpio == b && c.index == 0 && c.active));
    assert!(snap.claims.iter().any(|c| c.gpio == a && c.index == 1 && c.active));

    restore_outputs(&mut core, &types);
    assert_eq!((core.state.output_pins[0], core.state.output_pins[1]), (6, 7));
}

/// The input blocks: each switch on and off with the device's status for
/// every case; a count cut below the live S/PDIF input refused.
#[test]
#[ignore]
fn hw_input_blocks() {
    let mut core = pin_core();
    let mask0 = core.state.input_enable_mask;
    let count0 = core.state.spdif_rx_count;
    assert_eq!(core.set_input_source_and_wait(INPUT_SOURCE_USB).unwrap(), PIN_CONFIG_SUCCESS);
    let limit = core.spdif_input_limit();
    eprintln!("mask {mask0:#x} count {count0} limit {limit}");

    // S/PDIF block off and on
    assert_eq!(core.set_spdif_rx_enable(false).unwrap(), PIN_CONFIG_SUCCESS);
    assert!(!core.input_source_selectable(INPUT_SOURCE_SPDIF));
    assert_eq!(core.set_spdif_rx_enable(true).unwrap(), PIN_CONFIG_SUCCESS);
    assert!(core.input_source_selectable(INPUT_SOURCE_SPDIF));

    // Its pin held elsewhere: stored while off, refused on enable with PIN_IN_USE
    let rx0 = core.state.spdif_rx_pins[0];
    let held = core.state.output_pins[0];
    assert_eq!(core.set_spdif_rx_enable(false).unwrap(), PIN_CONFIG_SUCCESS);
    let st = core.set_spdif_rx_pin(0, held).unwrap();
    eprintln!("S/PDIF 1 -> GPIO {held} while off: {st}");
    if st == PIN_CONFIG_SUCCESS {
        pin_refresh(&mut core, true);
        let warn = core.pin_start_warning("spdif:0", pinmap::function::SPDIF_RX, 0, Some(held));
        eprintln!("start warning: {warn:?}");
        let st = core.set_spdif_rx_enable(true).unwrap();
        eprintln!("enable with a held pin: {st}");
        assert_eq!(st, PIN_CONFIG_PIN_IN_USE);
        assert_eq!(core.set_spdif_rx_pin(0, rx0).unwrap(), PIN_CONFIG_SUCCESS);
    }
    assert_eq!(core.set_spdif_rx_enable(true).unwrap(), PIN_CONFIG_SUCCESS);

    if limit > 1 {
        // A second input, made the source; the count cannot drop below it,
        // and the block cannot switch off under it
        assert_eq!(core.set_spdif_rx_count(2).unwrap(), PIN_CONFIG_SUCCESS);
        assert!(core.input_source_selectable(INPUT_SOURCE_SPDIF2));
        assert_eq!(core.set_input_source_and_wait(INPUT_SOURCE_SPDIF2).unwrap(), PIN_CONFIG_SUCCESS);
        let st = core.set_spdif_rx_count(1).unwrap();
        eprintln!("count 1 under S/PDIF 2: {st}");
        assert_eq!(st, PIN_CONFIG_OUTPUT_ACTIVE);
        assert_eq!(core.state.spdif_rx_count, 2, "a refused count must not be stored");
        let st = core.set_spdif_rx_enable(false).unwrap();
        eprintln!("block off under S/PDIF 2: {st}");
        assert_eq!(st, PIN_CONFIG_OUTPUT_ACTIVE);
        assert_eq!(core.set_input_source_and_wait(INPUT_SOURCE_USB).unwrap(), PIN_CONFIG_SUCCESS);
        assert_eq!(core.set_spdif_rx_count(1).unwrap(), PIN_CONFIG_SUCCESS);
        assert!(!core.input_source_selectable(INPUT_SOURCE_SPDIF2));
    }

    // I2S block
    let st = core.set_i2s_input_enable(true).unwrap();
    eprintln!("I2S on: {st}");
    assert!(st == PIN_CONFIG_SUCCESS || st == PIN_CONFIG_PIN_IN_USE);
    if st == PIN_CONFIG_SUCCESS {
        assert!(core.input_source_selectable(INPUT_SOURCE_I2S));
        assert_eq!(core.set_input_source_and_wait(INPUT_SOURCE_I2S).unwrap(), PIN_CONFIG_SUCCESS);
        let st = core.set_i2s_input_enable(false).unwrap();
        eprintln!("I2S off while the source: {st}");
        assert_eq!(st, PIN_CONFIG_OUTPUT_ACTIVE);
        assert_eq!(core.set_input_source_and_wait(INPUT_SOURCE_USB).unwrap(), PIN_CONFIG_SUCCESS);
    } else {
        eprintln!("I2S held: {:?}", core.describe_pin_conflict(None, &[core.state.i2s_bck_pin, core.state.i2s_bck_pin + 1]));
    }
    // The source switch is applied on the device's main loop: the block
    // stays the live source for a moment
    let mut st = PIN_CONFIG_OUTPUT_ACTIVE;
    for _ in 0..20 {
        st = core.set_i2s_input_enable(false).unwrap();
        if st != PIN_CONFIG_OUTPUT_ACTIVE {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    eprintln!("I2S off after the source moved: {st}");
    assert_eq!(st, PIN_CONFIG_SUCCESS);
    assert!(!core.input_source_selectable(INPUT_SOURCE_I2S));

    // ADAT input (RP2350): refused with no pin, then on with a free pin
    if core.state.platform_id == 1 {
        assert_eq!(core.set_adat_input_enabled(false).unwrap(), PIN_CONFIG_SUCCESS);
        assert_eq!(core.set_adat_input_pin(0xFF).unwrap(), PIN_CONFIG_SUCCESS);
        let st = core.set_adat_input_enabled(true).unwrap();
        eprintln!("ADAT input on with no pin: {st}");
        assert_ne!(st, PIN_CONFIG_SUCCESS);
        pin_refresh(&mut core, true);
        let rows = core.pin_choices("adatRx", Some(PickerMode::Claim), pinmap::function::ADAT_RX, 0, 0, None, None, false);
        let free = rows.iter().find(|r| r.enabled && r.note.is_none()).expect("a free pin").pin;
        assert_eq!(core.set_adat_input_pin(free).unwrap(), PIN_CONFIG_SUCCESS);
        let st = core.set_adat_input_enabled(true).unwrap();
        eprintln!("ADAT input on GPIO {free}: {st}");
        assert_eq!(st, PIN_CONFIG_SUCCESS);
        assert!(core.input_source_selectable(INPUT_SOURCE_ADAT));
        // Its pin cannot change while on
        let st = core.set_adat_input_pin(0xFF).unwrap();
        eprintln!("ADAT pin cleared while on: {st}");
        assert_ne!(st, PIN_CONFIG_SUCCESS);
        assert_eq!(core.set_adat_input_enabled(false).unwrap(), PIN_CONFIG_SUCCESS);
        assert_eq!(core.set_adat_input_pin(0xFF).unwrap(), PIN_CONFIG_SUCCESS);
    }

    // Back to how it was
    if mask0 & INPUT_ENABLE_I2S != 0 {
        let _ = core.set_i2s_input_enable(true);
    }
    let _ = core.set_spdif_rx_count(count0.clamp(1, 4));
    let _ = core.set_spdif_rx_enable(mask0 & INPUT_ENABLE_SPDIF != 0);
    let got = reread(&mut core);
    eprintln!("restored: mask {:#x} count {}", got.input_enable_mask, got.spdif_rx_count);
}

/// A slot switched to PWM: L/R pins on one slice, the PWM claims, the
/// quality level; then back.
#[test]
#[ignore]
fn hw_pwm_slot() {
    let mut core = pin_core();
    let types: Vec<u8> = core.state.output_types[..core.state.num_pin_outputs as usize].to_vec();
    let all = core.state.num_pin_outputs;
    let slots0 = run_slots(&mut core, all);
    let slot = all - 1;
    let s = slot as usize;
    let level0 = core.state.pwm_levels[s];
    // PWM needs 3 ms or more
    core.fetch_output_latency().unwrap();
    let latency0 = core.state.latency.requested_id;
    if latency0 < 4 {
        core.set_output_latency(4).unwrap();
        wait_latency(&mut core);
    }

    // The pair picker: even GPIO and the next, free
    pin_refresh(&mut core, true);
    let rows = core.pin_choices(&format!("pwm:{slot}"), Some(PickerMode::Claim), pinmap::function::PWM_OUT, slot, 0, None,
                                Some(core.state.output_pins[s]), false);
    eprintln!("PWM rows for slot {slot}: {:?}", rows.iter().map(|r| (r.pin, r.enabled, r.note.clone())).collect::<Vec<_>>());
    let pair = rows.iter().find(|r| r.enabled && r.note.is_none() && r.pin % 2 == 0).expect("a free PWM pair").pin;
    let (problems, notes) = core.move_output_pins(&[(s, pair)], false);
    eprintln!("slot {slot} to GPIO {pair}: {problems:?} {notes:?}");
    assert!(problems.is_empty());
    let st = core.set_output_pin_r(slot, pair + 1).unwrap();
    assert_eq!(st, PIN_CONFIG_SUCCESS);
    let st = core.set_output_type(slot, OUTPUT_TYPE_PWM).unwrap();
    eprintln!("slot {slot} to PWM: {st}");
    assert_eq!(st, PIN_CONFIG_SUCCESS);
    core.set_pwm_level(slot, 0).unwrap();
    thread::sleep(Duration::from_millis(300));
    let got = reread(&mut core);
    eprintln!("types {:?} pins {:?} R {:?} levels {:?}", got.output_types, got.output_pins, got.output_pins_r, got.pwm_levels);
    assert_eq!(got.output_types[s], OUTPUT_TYPE_PWM);
    assert_eq!((got.output_pins[s], got.output_pins_r[s]), (pair, pair + 1));
    assert_eq!(got.pwm_levels[s], 0);
    pin_refresh(&mut core, true);
    let claims = core.pin_map().claims.clone();
    let mine: Vec<_> = claims.iter().filter(|c| c.index == slot && c.function == pinmap::function::PWM_OUT && c.active).collect();
    eprintln!("PWM claims {mine:?}");
    assert!(mine.iter().any(|c| c.gpio == pair && c.role == 0));
    assert!(mine.iter().any(|c| c.gpio == pair + 1 && c.role == 1));
    let names: Vec<String> = mine.iter().map(|c| core.pin_namer().owner_name(c)).collect();
    eprintln!("owners {names:?}");
    // The right pin is held: another output cannot take it
    let st = core.set_output_pin(0, pair + 1).unwrap();
    assert_eq!(st, PIN_CONFIG_PIN_IN_USE);
    eprintln!("{:?}", core.describe_pin_conflict(Some((pinmap::function::OUTPUT, 0)), &[pair + 1]));

    // Back
    core.set_pwm_level(slot, level0).unwrap();
    restore_outputs(&mut core, &types);
    run_slots(&mut core, slots0);
    if core.state.latency.requested_id != latency0 {
        core.set_output_latency(latency0).unwrap();
        wait_latency(&mut core);
    }
    let got = reread(&mut core);
    eprintln!("restored: types {:?} pins {:?} R {:?} levels {:?}", got.output_types, got.output_pins, got.output_pins_r, got.pwm_levels);
    assert_eq!(&got.output_types[..types.len()], &types[..]);
}

// ═══════════════════════════════════════════════════════════════════
// Phase 4: upmixer v2, spatializer, AC-3 / DTS decode
// ═══════════════════════════════════════════════════════════════════

/// Drain the notification queue and apply every PARAM_CHANGED (our own
/// echoes included) to `img`, the way another console would see our writes.
/// Returns (params patched, other events, queue overflowed).
fn drain_patches(core: &DspiCore, img: &mut [u8]) -> (usize, Vec<u8>, bool) {
    let (packets, overflow) = core.device_manager.notify_hub().drain();
    let (mut n, mut other) = (0, Vec::new());
    for p in packets.iter().map(|n| &n.packet) {
        if p.len() >= 12 && p[1] == 0x02 {
            let off = u16::from_le_bytes([p[4], p[5]]) as usize;
            let size = u16::from_le_bytes([p[6], p[7]]) as usize;
            if off + size <= img.len() && 12 + size <= p.len() {
                img[off..off + size].copy_from_slice(&p[12..12 + size]);
                n += 1;
            }
        } else if p.len() > 1 {
            other.push(p[1]);
        }
    }
    (n, other, overflow)
}

/// Wait for the device's echoes of our writes and fold them into `img`.
fn pump(core: &DspiCore, img: &mut [u8], what: &str) -> usize {
    thread::sleep(Duration::from_millis(40));
    let (n, other, overflow) = drain_patches(core, img);
    assert!(!overflow, "{what}: notification queue overflowed");
    assert!(!other.contains(&0x03), "{what}: the device invalidated the bulk image instead of notifying ({other:x?})");
    n
}

/// A test value for upmix parameter `id` of profile `p`, away from the defaults.
fn upmix_test_value(p: u8, id: u8) -> f32 {
    let k = p as f32;
    match id {
        UPMIX_PARAM_ENABLED => 1.0 - k,
        UPMIX_PARAM_CENTER_MODE => k,        // passive, adaptive
        UPMIX_PARAM_SURROUND_MODE => 1.0 + k, // passive, adaptive
        UPMIX_PARAM_STRENGTH => 63.0 + k,
        UPMIX_PARAM_WIDTH => 37.0 + k,
        UPMIX_PARAM_THRESHOLD => 41.0 + k,
        UPMIX_PARAM_ATTACK => 17.0 + k,
        UPMIX_PARAM_RELEASE => 333.0 + k,
        UPMIX_PARAM_DETECTOR_HPF => 250.0 + k,
        UPMIX_PARAM_SURROUND_DELAY => 15.0 + k,
        UPMIX_PARAM_SURROUND_HPF => 400.0 + k,
        UPMIX_PARAM_SURROUND_LPF => 8000.0 + k,
        UPMIX_PARAM_DECORRELATION => 55.0 + k,
        UPMIX_PARAM_PRESENCE => 2.5 - 5.0 * k,
        UPMIX_PARAM_SOURCE_A => 2.0 + 2.0 * k,
        UPMIX_PARAM_SOURCE_B => 3.0 + 2.0 * k,
        UPMIX_PARAM_ACTIVE_COUNTS => if p == 0 { 5.0 } else { 2.0 },
        UPMIX_PARAM_BACK_OFFSET => 4.5 + k,
        _ => unreachable!(),
    }
}

/// Every upmixer v2 parameter of both profiles, the routes, a whole-profile
/// write, profile switching and the 32-byte status: set, read back through
/// each command and the config reads, and seen through the notifications.
#[test]
#[ignore]
fn hw_upmix_v2() {
    use crate::upmix::{profiles, UpmixProfile, UpmixRoute};
    let mut core = paged();
    let dev = core.device_manager.device().unwrap();
    if core.state.platform_id != 1 {
        assert_eq!(dev.implements(&vc::FX::UPMIX_STATUS), Some(false), "RP2040 builds have no upmixer");
        eprintln!("RP2040: upmixer absent, as expected");
        return;
    }
    let original = profiles(&core.state);
    let num_out = core.state.num_output_channels;
    settle(&core);
    thread::sleep(Duration::from_millis(300));
    drain_patches(&core, &mut vec![0u8; BULK_PARAMS_SIZE]);
    let mut img = encode_bulk(&core.state);
    let mut patched = 0;

    // Every parameter of both profiles
    for p in 0..2u8 {
        for id in 0..UPMIX_PROFILE_PARAM_COUNT as u8 {
            let v = upmix_test_value(p, id);
            core.set_upmix_profile_param(p, id, v).unwrap();
            let back = dev.get_f32(&crate::protocol::UPMIX_COMMANDS[id as usize], p as u16).unwrap();
            assert!(close(back, v, 1e-4), "profile {p} param {id}: sent {v}, device holds {back}");
            patched += pump(&core, &mut img, &format!("profile {p} param {id}"));
        }
    }
    // Routes: each generated channel of each profile to its own output
    for p in 0..2u8 {
        for g in 0..7u8 {
            let mask = 1u16 << ((g + 3 * p) % num_out);
            let trim = -(g as f32) * 1.5 - p as f32 * 0.5;
            core.set_upmix_route(p, g, mask, trim, g % 2 == 1).unwrap();
            let d = dev.get(&vc::FX::UPMIX_ROUTE, (p as u16) << 8 | g as u16).unwrap();
            assert_eq!(u16::from_le_bytes([d[0], d[1]]), mask, "profile {p} gen {g} mask");
            assert_eq!(d[2] as i8 as i32, UpmixRoute::q1_from_db(trim), "profile {p} gen {g} trim");
            assert_eq!(d[3] & 1, (g % 2) as u8, "profile {p} gen {g} invert");
            patched += pump(&core, &mut img, &format!("profile {p} route {g}"));
        }
    }
    let want = profiles(&core.state);
    // The config reads agree, and so does what another console would have
    // rebuilt from the notifications
    core.state.upmix = [0.0; UPMIX_PARAM_COUNT];
    core.state.upmix_v2 = [0; UPMIX2_SIZE];
    core.fetch_upmix_config().unwrap();
    assert_eq!(profiles(&core.state), want, "FX.UPMIX_CONFIG / CONFIG_EXT read back");
    let mut seen = core.state.clone();
    decode_bulk(&img, &mut seen).unwrap();
    assert_eq!(profiles(&seen), want, "the notifications rebuild both profiles");
    eprintln!("upmix: 36 params and 14 routes read back; {patched} notifications patched both profiles");
    // And the bulk image says the same
    let got = reread(&mut core);
    assert_eq!(profiles(&got), want, "bulk image");

    // Status: decode, then profile switching on whatever input is running
    let st = core.fetch_upmix_status().unwrap();
    eprintln!("status: {st:?}");
    assert!((-1..=1).contains(&st.active_profile));
    assert!(st.parked_reason <= 6 && (-1.0..=1.0).contains(&st.correlation));
    assert!(st.gen_peak.iter().all(|&g| (0.0..=1.01).contains(&g)));
    let inputs = core.fetch_status().map(|s| s.active_input_channels).unwrap_or(2).max(2);
    let count_bit = 1u8 << ((inputs / 2).clamp(1, 4) - 1);
    // Route to outputs that are on: the engine parks with nothing routed to an enabled output
    let on: Vec<usize> = (0..num_out as usize).filter(|&o| core.state.output_enabled[o]).collect();
    eprintln!("enabled outputs {on:?}");
    let mut both = want;
    for (k, prof) in both.iter_mut().enumerate() {
        let out = on.get(k).or(on.first()).copied().unwrap_or(0);
        prof.base[UPMIX_PARAM_ENABLED as usize] = 1.0;
        prof.src_a = 0;
        prof.src_b = 1;
        prof.active_counts = count_bit;
        prof.routes = [UpmixRoute::default(); 7];
        prof.routes[2] = UpmixRoute { out_mask: 1 << out, trim_q1: 0, invert: false };
    }
    core.apply_upmix_profile(0, &both[0]).unwrap();
    core.apply_upmix_profile(1, &both[1]).unwrap();
    thread::sleep(Duration::from_millis(300));
    let s0 = core.fetch_upmix_status().unwrap();
    core.set_upmix_profile_param(0, UPMIX_PARAM_ENABLED, 0.0).unwrap();
    thread::sleep(Duration::from_millis(300));
    let s1 = core.fetch_upmix_status().unwrap();
    eprintln!("{inputs}-channel input: both on -> profile {} (parked {}); profile 1 alone -> profile {} (parked {})",
              s0.active_profile, s0.parked_reason, s1.active_profile, s1.parked_reason);
    // The lowest enabled profile serving the input runs
    if !on.is_empty() {
        assert!(s0.active && s1.active, "a routed, enabled profile serving the input runs");
    }
    if s0.active {
        assert_eq!(s0.active_profile, 0);
    }
    if s1.active {
        assert_eq!(s1.active_profile, 1);
    }
    let got = reread(&mut core);
    assert_eq!(profiles(&got)[1], both[1], "whole profile 1 written");

    // A default profile, then back to what the board had
    core.apply_upmix_profile(1, &UpmixProfile::default()).unwrap();
    assert_eq!(profiles(&reread(&mut core))[1].routes, [UpmixRoute::default(); 7]);
    for (p, prof) in original.iter().enumerate() {
        core.apply_upmix_profile(p as u8, prof).unwrap();
    }
    thread::sleep(Duration::from_millis(200));
    core.process_notifications();
    assert_eq!(profiles(&reread(&mut core)), original, "restored");
}

/// The spatializer: every parameter in both modes, read back through its
/// own command, the config read and the notifications; the whole-config write.
#[test]
#[ignore]
fn hw_spatializer() {
    let mut core = paged();
    let dev = core.device_manager.device().unwrap();
    let original = core.state.clone();
    settle(&core);
    thread::sleep(Duration::from_millis(300));
    drain_patches(&core, &mut vec![0u8; BULK_PARAMS_SIZE]);
    let mut img = encode_bulk(&core.state);
    let all = (1u8 << core.spatial_pair_count()) - 1;
    let floats = [
        (SPATIAL_PARAM_WIDTH, 140.0), (SPATIAL_PARAM_BASS_WIDTH, 90.0), (SPATIAL_PARAM_SHELF, 520.0),
        (SPATIAL_PARAM_SPAN, 22.5), (SPATIAL_PARAM_ATTEN, 7.5), (SPATIAL_PARAM_MID, 35.0), (SPATIAL_PARAM_TRIM, -4.5),
    ];
    let mut patched = 0;
    for mode in [1u8, 0] {
        core.set_spatial_param(SPATIAL_PARAM_MODE, mode as f32).unwrap();
        assert_eq!(dev.get_u8(&vc::FX::SPATIAL_MODE, 0).unwrap(), mode);
        core.set_spatial_param(SPATIAL_PARAM_ENABLED, 1.0).unwrap();
        assert_eq!(dev.get_u8(&vc::FX::SPATIAL_ENABLE, 0).unwrap(), 1);
        core.set_spatial_param(SPATIAL_PARAM_PAIRS, (0x0A & all) as f32).unwrap();
        assert_eq!(dev.get_u8(&vc::FX::SPATIAL_PAIRS, 0).unwrap(), 0x0A & all);
        for (id, v) in floats {
            let v = v - mode as f32 * 0.5;
            core.set_spatial_param(id, v).unwrap();
            let cmd = &SPATIAL_FLOAT_COMMANDS[(id - SPATIAL_PARAM_WIDTH) as usize];
            let back = dev.get_f32(cmd, 0).unwrap();
            assert!(close(back, v, 1e-4), "mode {mode} param {id}: sent {v}, device holds {back}");
        }
        patched += pump(&core, &mut img, &format!("spatial mode {mode}"));
        // Clamped as the firmware clamps
        core.set_spatial_param(SPATIAL_PARAM_SPAN, 90.0).unwrap();
        assert!(close(dev.get_f32(&vc::FX::SPATIAL_SPAN, 0).unwrap(), 30.0, 1e-4));
        core.set_spatial_param(SPATIAL_PARAM_SPAN, 22.5 - mode as f32 * 0.5).unwrap();
        patched += pump(&core, &mut img, "spatial span");
        let want = core.state.clone();
        let mut seen = original.clone();
        decode_bulk(&img, &mut seen).unwrap();
        assert_eq!((seen.spatial_enabled, seen.spatial_mode, seen.spatial_pair_mask, seen.spatial),
                   (want.spatial_enabled, want.spatial_mode, want.spatial_pair_mask, want.spatial), "notifications, mode {mode}");
        core.state.spatial = [0.0; 7];
        core.fetch_spatial_config().unwrap();
        assert_eq!(core.state.spatial, want.spatial, "FX.SPATIAL_CONFIG, mode {mode}");
    }
    eprintln!("spatializer: both modes read back; {patched} notifications");

    // Whole config, then restore
    core.apply_spatial_config(true, 1, all, &[100.0, 100.0, 300.0, 10.0, 3.0, 100.0, -2.0]).unwrap();
    let got = reread(&mut core);
    assert_eq!((got.spatial_enabled, got.spatial_mode, got.spatial_pair_mask), (true, 1, all));
    assert_eq!(got.spatial, [100.0, 100.0, 300.0, 10.0, 3.0, 100.0, -2.0]);
    let o = &original;
    core.apply_spatial_config(o.spatial_enabled, o.spatial_mode, o.spatial_pair_mask, &o.spatial).unwrap();
    let got = reread(&mut core);
    assert_eq!((got.spatial_enabled, got.spatial_mode, got.spatial_pair_mask, got.spatial),
               (o.spatial_enabled, o.spatial_mode, o.spatial_pair_mask, o.spatial), "restored");
}

/// AC-3 / DTS decode settings and the bitstream view.
#[test]
#[ignore]
fn hw_decode_config() {
    let mut core = paged();
    assert!(core.state.decode_supported, "INPUT.DECODE_CONFIG answers on 1.1.7");
    let original = core.state.decode_config();
    settle(&core);
    thread::sleep(Duration::from_millis(300));
    drain_patches(&core, &mut vec![0u8; BULK_PARAMS_SIZE]);
    let mut img = encode_bulk(&core.state);
    for (en, drc, dn) in [(false, 0, 0), (true, 2, 1), (true, 0, 0), (false, 1, 1)] {
        core.set_decode_config(en, drc, dn).unwrap();
        let n = pump(&core, &mut img, "decode config");
        let mut seen = core.state.clone();
        seen.decode_config = [0; 3];
        decode_bulk(&img, &mut seen).unwrap();
        assert_eq!(seen.decode_config(), (en, drc, dn), "notifications ({n} patches)");
        core.state.decode_config = [0; 3];
        core.fetch_decode_config().unwrap();
        assert_eq!(core.state.decode_config(), (en, drc, dn), "INPUT.DECODE_CONFIG");
        assert_eq!(reread(&mut core).decode_config(), (en, drc, dn), "bulk image");
    }
    let st = core.fetch_bitstream_status().unwrap();
    eprintln!("bitstream status: {st:?} (decoding {})", st.is_decoding());
    assert!(core.state.bitstream_supported);
    assert!(st.format <= SPDIF_FORMAT_OTHER);
    assert!(st.data_type == 0xFF || st.data_type < 32);
    let (en, drc, dn) = original;
    core.set_decode_config(en, drc, dn).unwrap();
    assert_eq!(reread(&mut core).decode_config(), original, "restored");
}

/// The whole bulk image goes out and comes back byte for byte, with the new
/// sections changed and then restored.
#[test]
#[ignore]
fn hw_bulk_round_trip_new_sections() {
    let mut core = paged();
    let original = reread(&mut core);
    let mut p = crate::upmix::profiles(&core.state);
    p[1].base[UPMIX_PARAM_STRENGTH as usize] = 44.0;
    p[1].routes[4].out_mask = 0x0010 & ((1u16 << core.state.num_output_channels) - 1);
    p[0].back_offset_ms = 6.0;
    crate::upmix::set_profiles(&mut core.state, &p);
    core.state.spatial_mode = 1;
    core.state.spatial[3] = 17.0;
    core.state.tone_bass_db = -3.5;
    core.state.links[2] = ChannelLink { channels: 0b1100, settings: LINK_S_GAIN, keep: LINK_S_GAIN, ..Default::default() };
    let sound = OFF_BYPASS..OFF_PRESET_OPTIONS;
    let sent = encode_bulk(&core.state);
    core.apply_all_params().expect("apply_all_params");
    let got = reread(&mut core);
    let diff: Vec<usize> = sound.filter(|&i| got.bulk_raw[i] != sent[i]).collect();
    assert!(diff.is_empty(), "the sound sections differ at {diff:?}");
    // Back, and the image is the one we started from
    core.state = original.clone();
    core.apply_all_params().expect("restore");
    let back = reread(&mut core);
    let diff: Vec<usize> = (0..BULK_PARAMS_SIZE).filter(|&i| back.bulk_raw[i] != original.bulk_raw[i]).collect();
    eprintln!("bytes differing after the round trip: {diff:?}");
    assert!(diff.is_empty(), "bulk image not byte-identical at {diff:?}");
}

// ── Control Surfaces, caps v30 ────────────────────────────────────────
// Each test works in a spare binding slot or page slot and puts it back as
// it found it; the device stores each change by itself.

use crate::cs::catalog::{self, noun};
use crate::cs::DisplayPage;

/// A paged board with Control Surfaces read.
fn cs_core() -> DspiCore {
    let mut core = pin_core();
    core.cs_fetch_all().expect("cs_fetch_all");
    assert!(core.cs.supported, "this firmware has no Control Surfaces");
    core
}

fn cs_ok(core: &mut DspiCore, op: serde_json::Value) -> u8 {
    let r = core.cs_apply(&op).expect("cs_apply");
    r["status"].as_u64().unwrap_or(0) as u8
}

/// The first empty binding slot.
fn cs_free_slot(core: &DspiCore) -> usize {
    (0..core.cs.max_bindings as usize).find(|&s| core.cs.bindings[s].kind == 0).expect("no free binding slot")
}

/// The first GPIO the device offers a button in `slot` (CS.BINDING_PIN_AVAIL).
fn cs_free_button_pin(core: &mut DspiCore, slot: usize) -> u8 {
    core.pin_map.watch_cs(slot as u8, true);
    pin_refresh(core, true);
    let a = core.pin_map().cs.get(&(slot as u8, 1)).cloned().expect("no pin answer for a button");
    let free = a.masks.first().and_then(|g| g.first()).map_or(0, |m| m.free);
    *crate::pinmap::pins_in(free).first().expect("no free pin for a button")
}

/// The first unused display page.
fn cs_free_page(core: &DspiCore) -> usize {
    (0..core.cs.display_limits.0.max(1) as usize).find(|&i| core.cs.pages[i].flags & 1 == 0).expect("no free page slot")
}

/// CS.CAPS at v30 with the full noun table, and the catalogue agrees with
/// the device's descriptors (every noun named, the caps-gated rules sane).
#[test]
#[ignore]
fn hw_cs_caps() {
    let core = cs_core();
    let c = &core.cs;
    eprintln!("caps v{}, {} nouns, {} types, {} bindings", c.caps_version, c.nouns.len(), c.types.len(), c.max_bindings);
    assert!(c.caps_version >= 30, "caps v{} (firmware 1.1.7-beta4 reports 30)", c.caps_version);
    assert!(c.nouns.len() >= noun::COUNT, "{} nouns", c.nouns.len());
    let names = catalog::catalog_json()["names"].as_array().unwrap().len();
    assert!(names >= c.nouns.len().min(noun::COUNT));
    let d = |n: u8| c.nouns[n as usize];
    assert_eq!(d(noun::PRESET_SAVE).actions, 1 << catalog::ACT_TRIGGER, "Save Preset is a trigger");
    assert_eq!(d(noun::OUTPUT_LATENCY).kind, catalog::KIND_ENUM);
    assert_eq!(d(noun::OUTPUT_LATENCY).enum_count, 7);
    let radio = d(noun::BT_TITLE).dflags & catalog::NDF_DISPLAY != 0;
    eprintln!("Bluetooth nouns {}", if radio { "offered (radio build)" } else { "absent (no radio)" });
    for n in catalog::BLUETOOTH {
        let nd = d(*n);
        assert_eq!(nd.is_displayable() || nd.is_bindable(), radio, "noun {n} disagrees with the radio build");
    }
    assert_eq!(catalog::scroll_supported(c.caps_version, &c.nouns), radio);
}

/// A binding to each new family, written and read back: Save Preset (Device,
/// trigger), Target Latency (Device, enum Next), and a Bluetooth command
/// where the build has the radio. The slot is cleared afterwards.
#[test]
#[ignore]
fn hw_cs_new_noun_bindings() {
    let mut core = cs_core();
    let slot = cs_free_slot(&core);
    let pin = cs_free_button_pin(&mut core, slot);
    eprintln!("using slot {slot}, GPIO {pin}");
    let mut cases = vec![(noun::PRESET_SAVE, catalog::ACT_TRIGGER), (noun::OUTPUT_LATENCY, 2 /* INC */)];
    if core.cs.nouns[noun::BT_NEXT as usize].is_bindable() {
        cases.push((noun::BT_NEXT, catalog::ACT_TRIGGER));
    }
    for (n, action) in cases {
        let st = cs_ok(&mut core, serde_json::json!({ "op": "binding", "index": slot, "binding": {
            "type": 1, "noun": n, "action": action, "gpio0": pin, "event": 0, "step": 1 } }));
        let b = core.cs.bindings[slot];
        eprintln!("noun {n} action {action}: status {st:#x}, read back {b:?}");
        assert_eq!(st, 0, "noun {n} refused");
        assert_eq!((b.kind, b.noun, b.action, b.gpio[0]), (1, n, action, pin), "noun {n} read back");
    }
    let st = cs_ok(&mut core, serde_json::json!({ "op": "binding", "index": slot, "binding": { "type": 0 } }));
    assert_eq!(st, 0, "clearing slot {slot}");
    assert_eq!(core.cs.bindings[slot].kind, 0);
}

/// An automation, stored and started by the device itself: muting starts it,
/// it turns Loudness on, and the counts say so. Paused, it stays still; an
/// edit it refuses leaves the old one running. Everything is put back.
#[test]
#[ignore]
fn hw_automation_runs_by_itself() {
    let mut core = cs_core();
    core.refresh_params().unwrap();
    let (muted, loud) = (core.state.user_mute, core.state.loudness_enabled);
    let was_armed = core.cs_snapshot()["runs"]["armed"].as_bool().unwrap();
    let empty = |s: &serde_json::Value, i: usize| s["macros"][i]["steps"].as_array().unwrap().is_empty()
        && s["macros"][i]["name"] == "" && s["triggers"][i]["flags"] == 0;
    let snap = core.cs_snapshot();
    let slot = (0..8).find(|&i| empty(&snap, i)).expect("no free automation");
    core.set_user_mute(false).unwrap();
    core.set_loudness(false).unwrap();
    // The board may have them paused (an undo leaves them so)
    core.cs_apply(&serde_json::json!({ "op": "autoArm", "mode": 2 })).unwrap();
    let write = |core: &mut DspiCore, noun: u8| cs_ok(core, serde_json::json!({ "op": "automation", "index": slot,
        "macro": { "name": "hw test", "steps": [{ "noun": noun, "action": 5, "value": 1 }] },
        "trigger": { "flags": 1, "holdOff": 0, "release": 10, "conditions": [],
                     "events": [{ "noun": 2, "op": 1, "flags": 0, "index": 0, "targets": 0, "value": 1 }] } }));
    let runs = |core: &mut DspiCore| {
        cs_ok(core, serde_json::json!({ "op": "autoStatus" }));
        core.cs_snapshot()["runs"]["runs"][slot].as_u64().unwrap()
    };
    let mute_twice = |core: &mut DspiCore| {
        core.set_user_mute(true).unwrap();
        thread::sleep(Duration::from_millis(400));
        core.set_user_mute(false).unwrap();
        thread::sleep(Duration::from_millis(400));
    };
    assert_eq!(write(&mut core, 3), 0);
    let s = core.cs_snapshot();
    assert_eq!((s["macros"][slot]["name"].clone(), s["triggers"][slot]["events"][0]["noun"].clone()), ("hw test".into(), 2.into()));
    let before = runs(&mut core);
    mute_twice(&mut core);
    assert_eq!(runs(&mut core), before + 1, "one mute starts it once");
    core.refresh_params().unwrap();
    assert!(core.state.loudness_enabled, "it turned Loudness on");

    // An automation may not run another: refused, and the old one goes on
    assert_ne!(write(&mut core, 52), 0);
    core.cs_fetch_all().unwrap();
    let s = core.cs_snapshot();
    assert_eq!((s["macros"][slot]["steps"][0]["noun"].clone(), s["triggers"][slot]["flags"].clone()), (3.into(), 1.into()));
    let before = runs(&mut core);
    mute_twice(&mut core);
    assert_eq!(runs(&mut core), before + 1);

    core.cs_apply(&serde_json::json!({ "op": "autoArm", "mode": 0 })).unwrap();
    assert_eq!(core.cs_snapshot()["runs"]["armed"], false);
    mute_twice(&mut core);
    assert_eq!(runs(&mut core), before + 1, "paused");

    core.cs_apply(&serde_json::json!({ "op": "autoArm", "mode": if was_armed { 2 } else { 0 } })).unwrap();
    assert_eq!(cs_ok(&mut core, serde_json::json!({ "op": "automation", "index": slot, "macro": {}, "trigger": {} })), 0);
    core.cs_fetch_all().unwrap();
    assert!(empty(&core.cs_snapshot(), slot));
    core.set_loudness(loud).unwrap();
    core.set_user_mute(muted).unwrap();
}

/// DISPLAY_CONFIG byte 10: each Text Scroll Speed choice is taken and read
/// back; the old value is restored.
#[test]
#[ignore]
fn hw_cs_display_scroll_step() {
    let mut core = cs_core();
    if core.cs.caps_version < 24 {
        eprintln!("caps v{}: no scroll step, skipped", core.cs.caps_version);
        return;
    }
    let before = core.cs.display.scroll_step;
    for &step in &[10u8, 25, 250, 0] {
        let st = cs_ok(&mut core, serde_json::json!({ "op": "displayConfig", "config": { "scrollStep": step } }));
        eprintln!("scroll step {step} ({}): status {st:#x}, read back {}", catalog::scroll_step_label(step), core.cs.display.scroll_step);
        assert_eq!(st, 0);
        assert_eq!(core.cs.display.scroll_step, step);
    }
    // Out of range (1..9) is refused and changes nothing
    let st = cs_ok(&mut core, serde_json::json!({ "op": "displayConfig", "config": { "scrollStep": 5 } }));
    assert_ne!(st, 0, "a 50 ms step should be refused");
    assert_eq!(core.cs.display.scroll_step, 0);
    assert_eq!(cs_ok(&mut core, serde_json::json!({ "op": "displayConfig", "config": { "scrollStep": before } })), 0);
}

/// A page using the band picker (Filter Gain, first channel, band 3, with a
/// bar), then a now-playing text page where the radio is built in; each
/// read back, then the page slot is emptied.
#[test]
#[ignore]
fn hw_cs_display_pages() {
    let mut core = cs_core();
    let i = cs_free_page(&core);
    let page = |noun: u8, targets: u16, index: u8, flags: u8, label: &str| DisplayPage { noun, index, targets, flags, label: label.into() };
    let mut cases = vec![page(noun::FILTER_GAIN, 0b1, 2, 1 | 8, ""), page(noun::OUTPUT_GAIN, 0b110, 0, 1, "Tweeters")];
    if core.cs.nouns[noun::BT_NOW_PLAYING as usize].is_displayable() {
        cases.push(page(noun::BT_NOW_PLAYING, 0, 0, 1 | 8, "")); // the bar plots the track progress
        cases.push(page(noun::BT_TITLE, 0, 0, 1, "Title"));
    }
    for p in cases {
        let st = cs_ok(&mut core, serde_json::json!({ "op": "displayPage", "index": i, "page": p.json() }));
        eprintln!("page {i} = {p:?}: status {st:#x}, read back {:?}", core.cs.pages[i]);
        assert_eq!(st, 0, "page {p:?} refused");
        assert_eq!(core.cs.pages[i], p);
    }
    // v24: a trigger-only noun is not a page
    let st = cs_ok(&mut core, serde_json::json!({ "op": "displayPage", "index": i,
        "page": { "noun": noun::PRESET_SAVE, "targets": 0, "index": 0, "flags": 1 } }));
    assert_ne!(st, 0, "Save Preset accepted as a page");
    assert_eq!(cs_ok(&mut core, serde_json::json!({ "op": "displayPage", "index": i,
        "page": { "noun": 0, "targets": 0, "index": 0, "flags": 0 } })), 0);
    assert_eq!(core.cs.pages[i].flags & 1, 0);
}

/// The device stores a Control Surfaces change by itself, and a hold that is
/// discarded takes one back (what a failed restore relies on).
#[test]
#[ignore]
fn hw_cs_changes_follow_the_hold() {
    let mut core = cs_core();
    let i = cs_free_page(&core);
    let before = core.cs.pages[i].clone();
    let dev = core.device_manager.device().unwrap();
    core.save_now().unwrap();
    thread::sleep(Duration::from_millis(500));
    let hold = crate::saving::SaveHold::begin(&dev).expect("hold");
    let page = DisplayPage { noun: noun::OUTPUT_LATENCY, index: 0, targets: 0, flags: 1, label: "Held".into() };
    assert_eq!(cs_ok(&mut core, serde_json::json!({ "op": "displayPage", "index": i, "page": page.json() })), 0);
    assert_eq!(core.cs.pages[i], page);
    assert!(hold.discard(), "the device did not put its settings back");
    core.cs_fetch_all().unwrap();
    assert_eq!(core.cs.pages[i].flags & 1, before.flags & 1, "the page went back");
}

/// A button on two channels, a macro step and a remote button keep their
/// channel masks.
#[test]
#[ignore]
fn hw_cs_channel_masks() {
    let mut core = cs_core();
    let slot = cs_free_slot(&core);
    let pin = cs_free_button_pin(&mut core, slot);
    let st = cs_ok(&mut core, serde_json::json!({ "op": "binding", "index": slot, "binding": {
        "type": 1, "noun": noun::OUTPUT_MUTE, "action": 4, "gpio0": pin, "targets": 0b1010 } }));
    let b = core.cs.bindings[slot];
    eprintln!("status {st:#x}, {b:?}");
    assert_eq!((st, b.targets, b.flags), (0, 0b1010, 0));
    // A channel the board lacks is refused, and nothing changes
    let st = cs_ok(&mut core, serde_json::json!({ "op": "binding", "index": slot, "binding": {
        "type": 1, "noun": noun::OUTPUT_MUTE, "action": 4, "gpio0": pin, "targets": 0x8000 } }));
    assert_eq!(st, 0x17);
    assert_eq!(cs_ok(&mut core, serde_json::json!({ "op": "binding", "index": slot, "binding": { "type": 0 } })), 0);
}

// ── Radio (Wi-Fi / Bluetooth) ──

/// RADIO.PRESENCE and what the board's radio build answers. On a board
/// without a radio, nothing but the presence check may be sent.
#[test]
#[ignore]
fn hw_radio_presence() {
    let core = paged();
    let dev = core.device_manager.device().expect("device");
    let implements = dev.implements(&vc::RADIO::PRESENCE);
    let raw = dev.get(&vc::RADIO::PRESENCE, 0);
    let present = crate::wifi::radio::radio_present(&dev);
    eprintln!("RADIO.PRESENCE implements {implements:?}, reply {raw:?}, radio present {present}");
    eprintln!("RADIO.WL_SOURCES implements {:?}: {:?}", dev.implements(&vc::RADIO::WL_SOURCES), core.state.wireless_sources);
    eprintln!("state: radio {} bluetooth supported {} enabled {}", core.state.radio_present, core.state.bluetooth_supported, core.state.bluetooth_enabled);
    assert_eq!(core.state.radio_present, present);
    assert_eq!(core.state.wireless_sources_supported, present);
    if !present {
        assert!(!core.state.bluetooth_supported, "no radio: no Bluetooth input");
        assert!(!core.input_source_selectable(INPUT_SOURCE_BLUETOOTH));
    }
}

/// Every GET this board answers, written as JSON to `DSPI_CAPTURE_OUT`
/// (`{"0xIIII:wValue": "hex"}`), for the fake Wi-Fi device's standalone
/// listener (`DSPI_WIFI_FAKE_CAPTURE`). Reads only; skipped without the
/// variable.
#[test]
#[ignore]
fn hw_capture_get_replies() {
    use crate::registry::{flags, AddrKind};
    let Ok(out) = std::env::var("DSPI_CAPTURE_OUT") else {
        eprintln!("set DSPI_CAPTURE_OUT=<file> to capture");
        return;
    };
    let core = paged();
    let dev = core.device_manager.device().expect("device");
    let mut map = serde_json::Map::new();
    for c in vc::ALL.iter().filter(|c| c.get && !c.has_flag(flags::BULK)) {
        if dev.implements(c) == Some(false) {
            continue;
        }
        let values: Vec<u16> = match c.addr {
            AddrKind::None => vec![0],
            AddrKind::Channel => (0..17).collect(),
            AddrKind::Input | AddrKind::Source | AddrKind::Role => (0..8).collect(),
            AddrKind::Output | AddrKind::OutputAll | AddrKind::PinOutput => (0..10).collect(),
            AddrKind::Slot | AddrKind::SpdifRx | AddrKind::I2sPair => (0..4).collect(),
            AddrKind::Index => (0..16).collect(),
            AddrKind::Preset => (0..10).collect(),
            AddrKind::Page => vc::PAGES.iter().map(|p| p.number as u16).collect(),
            AddrKind::CsSlot | AddrKind::CsPage | AddrKind::CsMacro | AddrKind::CsNoun => (0..4).collect(),
            AddrKind::Offset => (0..15).collect(),
            _ => continue,
        };
        for w in values {
            if let Ok(d) = dev.get(c, w) {
                let hex: String = d.iter().map(|b| format!("{b:02x}")).collect();
                map.insert(format!("{:#06x}:{w}", c.id), serde_json::Value::String(hex));
            }
        }
    }
    eprintln!("{} replies captured to {out}", map.len());
    std::fs::write(&out, serde_json::Value::Object(map).to_string()).expect("write capture");
}

// ── Device backup (.dspibackup) ─────────────────────────────────────

/// A backup of the board, as the File menu's Export > Device Backup makes
/// it: every stored preset is loaded in turn, then the board is put back on
/// the preset it was on. Written to
/// `target/hw-device-backup.dspibackup`. Only with DSPI_HW_BACKUP=1 (or
/// `restore`): the sound changes while it runs.
#[test]
#[ignore]
fn hw_device_backup() {
    use crate::backup::{capture, document, Cancel, Progress};
    if !matches!(std::env::var("DSPI_HW_BACKUP").as_deref(), Ok("1") | Ok("restore")) {
        eprintln!("skipped: set DSPI_HW_BACKUP=1");
        return;
    }
    let mut core = paged();
    core.capture_baseline();
    let before_slot = core.state.active_preset_slot;
    let before = core.state.clone();
    let c = std::sync::Mutex::new(core);
    let started = Instant::now();
    let doc = capture(&c, "hwtest", &Cancel::default(), &Progress::default())
        .unwrap_or_else(|e| panic!("backup failed: {}", e.message)).document;
    eprintln!("backup took {:.1} s", started.elapsed().as_secs_f64());
    let text = document::serialize(&doc);
    std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/../target/hw-device-backup.dspibackup"), &text).unwrap();
    eprintln!(
        "{} presets, CS {}, interfaces {}, wireless {}",
        doc.presets.len(),
        doc.control_surfaces.is_some(),
        doc.control_interfaces.is_some(),
        doc.wireless.is_some()
    );
    assert_eq!(document::serialize(&document::deserialize(&text).unwrap()), text);
    // Back on the same preset, with the same live state.
    let mut core = c.into_inner().unwrap();
    let after = reread(&mut core);
    assert_eq!(core.get_preset_active().unwrap(), before_slot);
    assert!(close(after.master_volume_db, before.master_volume_db, 0.06));
    let differ: Vec<usize> =
        (0..BULK_PARAMS_SIZE).filter(|&i| after.bulk_raw[i] != before.bulk_raw[i]).collect();
    eprintln!("bulk bytes differing after the backup: {differ:?}");
}

/// Back up, restore that backup onto the same board, back up again: the two
/// files must hold the same (apart from their times). This rewrites every
/// stored preset (from the backup just taken, written first to
/// `target/hw-device-backup-before-restore.dspibackup`). Only with
/// DSPI_HW_BACKUP=restore.
#[test]
#[ignore]
fn hw_device_backup_restore_round_trip() {
    use crate::backup::tests_engine::{differences, without_times};
    use crate::backup::{capture, document, restore, Cancel, Progress, RestoreOptions};
    if std::env::var("DSPI_HW_BACKUP").as_deref() != Ok("restore") {
        eprintln!("skipped: set DSPI_HW_BACKUP=restore (rewrites every stored preset from a fresh backup)");
        return;
    }
    let mut core = paged();
    core.capture_baseline();
    let c = std::sync::Mutex::new(core);
    let backup = |what: &str| capture(&c, "hwtest", &Cancel::default(), &Progress::default())
        .unwrap_or_else(|e| panic!("{what} failed: {}", e.message)).document;
    let first = backup("backup");
    std::fs::write(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../target/hw-device-backup-before-restore.dspibackup"),
        document::serialize(&first),
    )
    .unwrap();

    let started = Instant::now();
    let report = restore(&c, &first, RestoreOptions::default(), &Cancel::default(), &Progress::default());
    eprintln!("restore took {:.1} s: {:#}", started.elapsed().as_secs_f64(), report.to_json());
    assert!(report.completed(), "{:?}", report.aborted);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    {
        let mut g = c.lock().unwrap();
        g.poll_save_state();
        assert!(!g.sound_changed(), "the restore left the active preset changed: {:?}", g.preset_changes());
    }

    let second = backup("second backup");
    let mut out = Vec::new();
    differences(&without_times(&first), &without_times(&second), "", &mut out);
    assert!(out.is_empty(), "the backups differ:\n{}", out.join("\n"));
}

/// Everything a backup holds, set to something the factory does not have.
/// Returns the preset it ends on, whose wiring is its own.
fn configure_for_backup(core: &mut DspiCore) -> u8 {
    use crate::saving::SAVE_POLICY_AT_SILENCE;
    let ok = |status: u8, what: &str| assert_eq!(status, 0, "{what}");
    pin_refresh(core, true);
    let claimed: Vec<u8> = core.pin_map().claims.iter().map(|c| c.gpio).collect();
    let mut free: Vec<u8> = (2..23u8).chain(26..29).filter(|p| !claimed.contains(p)).collect();
    eprintln!("free pins {free:?}");
    let mut pin = || free.pop().expect("a free pin");

    core.set_device_name("Backup Test").unwrap();
    core.set_source_name(INPUT_SOURCE_USB, "Mac \u{e9}").unwrap();
    core.set_source_name(INPUT_SOURCE_SPDIF, "TV").unwrap();
    core.set_save_policy(SAVE_POLICY_AT_SILENCE, 7).unwrap();
    core.set_startup_volume(1, -33.0).unwrap();
    core.set_lg_sound_sync(true).unwrap();
    core.fetch_output_latency().unwrap();
    let (now, options) = (core.state.latency.requested_id, core.state.latency_options);
    let other = options.iter().find(|o| o.id > now && o.flags & LATENCY_FLAG_STREAM_ONLY == 0).expect("another latency option").id;
    core.set_output_latency(other).unwrap();
    core.set_dac_mute(true, false, pin(), 25, 15).unwrap();

    // The device's wiring
    assert!(core.state.num_output_channels >= 6, "an RP2350");
    ok(core.set_output_slot_count(3).unwrap(), "output count");
    assert!(core.await_output_block());
    ok(core.set_spdif_rx_count(2).unwrap(), "S/PDIF inputs");
    for (param, value) in [(LIMITER_PARAM_THRESHOLD_DB, -4.5), (LIMITER_PARAM_ENABLED, 1.0)] {
        core.set_limiter_param(2, param, value).unwrap();
    }
    let _ = core.set_uart(UartConfig { enabled: true, tx_pin: 0, rx_pin: 1, notify: true, baud: 57600 });
    thread::sleep(Duration::from_millis(300));
    core.fetch_ctrl_ifaces().unwrap();
    eprintln!("UART {:?}", core.state.uart);

    // The controls
    core.cs_fetch_all().unwrap();
    let b = |core: &mut DspiCore, i: usize, v: serde_json::Value| cs_ok(core, serde_json::json!({ "op": "binding", "index": i, "binding": v }));
    let (button, led) = (pin(), pin());
    ok(b(core, 0, serde_json::json!({ "type": 1, "noun": noun::OUTPUT_MUTE, "action": 4, "gpio0": button, "targets": 0b1010 })), "button");
    ok(cs_ok(core, serde_json::json!({ "op": "name", "index": 0, "name": "Mute Subs" })), "its name");
    ok(b(core, 1, serde_json::json!({ "type": 9, "gpio0": led, "index": 0, "onDelay": 5 })), "aux output");
    ok(cs_ok(core, serde_json::json!({ "op": "automation", "index": 2,
        "macro": { "name": "Night", "steps": [{ "noun": noun::OUTPUT_GAIN, "action": 5, "targets": 3, "value": -1536, "preDelay": 50 },
                                              { "noun": 3, "action": 5, "value": 1 }] },
        "trigger": { "flags": 1, "holdOff": 20, "release": 30, "events": [{ "noun": 2, "op": 1, "flags": 0, "index": 0, "targets": 0, "value": 1 }],
                     "conditions": [{ "noun": noun::LEVEL, "op": 4, "flags": 0, "index": 0, "targets": 0x0300, "value": -10240 }] } })), "automation");
    ok(cs_ok(core, serde_json::json!({ "op": "displayPage", "index": 1,
        "page": DisplayPage { noun: noun::OUTPUT_GAIN, index: 0, targets: 0b110, flags: 1, label: "Tweeters".into() }.json() })), "page");
    core.cs_apply(&serde_json::json!({ "op": "autoArm", "mode": 0 })).unwrap();

    // Presets: the usual recall with links and tone, one with its own wiring
    // and volume, and one without a name on another input
    let usual = PRESET_RECALL_INPUT | PRESET_RECALL_USER_VOLUME;
    core.set_preset_recall(usual).unwrap();
    core.set_master_volume(-12.0).unwrap();
    core.set_user_volume(-8.0).unwrap();
    core.set_tone_enabled(true).unwrap();
    core.set_tone_mode(TONE_MODE_QUAD33).unwrap();
    core.set_tone_knob(TONE_KNOB_BASS, 4.5).unwrap();
    core.set_loudness_treble(true).unwrap();
    let ins = core.state.num_input_channels;
    core.set_filter(ins, 1, FilterParams { filter_type: FILTER_PEAKING, freq: 120.0, q: 2.0, gain: -5.5, ..Default::default() }).unwrap();
    core.set_output_gain(1, -3.5).unwrap();
    core.set_output_delay(2, 1.25).unwrap();
    let mut table = core.state.links;
    table[0] = ChannelLink { channels: 0b11 << ins, settings: LINK_S_GAIN, keep: LINK_S_GAIN, ..Default::default() };
    table[0].set_name("Fronts");
    core.set_channel_links(&table, None).unwrap();
    core.set_preset_name(0, "Music").unwrap();
    ok(core.save_preset(0).unwrap(), "preset 1");

    core.set_tone_enabled(false).unwrap();
    ok(core.set_input_source_and_wait(INPUT_SOURCE_SPDIF).unwrap(), "S/PDIF input");
    thread::sleep(Duration::from_millis(1500));
    core.set_matrix_route(1, 3, true, -2.0, true).unwrap();
    ok(core.save_preset(5).unwrap(), "preset 6");
    ok(core.set_input_source_and_wait(INPUT_SOURCE_USB).unwrap(), "USB input");
    thread::sleep(Duration::from_millis(1500));

    core.set_preset_recall(usual | PRESET_RECALL_WIRING | PRESET_RECALL_MASTER_VOLUME).unwrap();
    thread::sleep(Duration::from_millis(500));
    ok(core.set_output_slot_count(2).unwrap(), "its own output count");
    assert!(core.await_output_block());
    core.set_limiter_param(0, LIMITER_PARAM_THRESHOLD_DB, -9.0).unwrap();
    core.set_master_volume(-25.0).unwrap();
    core.set_preset_name(3, "Own Wiring").unwrap();
    ok(core.save_preset(3).unwrap(), "preset 4");
    core.set_preset_startup(0, 3).unwrap();
    settle(core);
    core.save_now().unwrap();
    thread::sleep(Duration::from_millis(1000));
    core.fetch_all().unwrap();
    3
}

/// Configure the board, back it up, erase it, restore the file and compare.
/// Empties the board first and leaves the test's settings on it; the wireless
/// inputs are put back, also when a step fails. Only with DSPI_HW_BACKUP=erase.
#[test]
#[ignore]
fn hw_device_backup_after_erase() {
    use crate::backup::tests_engine::{differences, without_times};
    use crate::backup::{capture, document, restore, Cancel, Progress, RestoreOptions};
    use crate::saving::{ERASE_PRESETS, ERASE_SETTINGS};
    if std::env::var("DSPI_HW_BACKUP").as_deref() != Ok("erase") {
        eprintln!("skipped: set DSPI_HW_BACKUP=erase (empties the board, twice)");
        return;
    }
    let erased = |mut core: DspiCore| {
        core.erase_device(ERASE_PRESETS | ERASE_SETTINGS).expect("STORE.ERASE");
        drop(core);
        thread::sleep(Duration::from_secs(4));
        paged()
    };
    let radio = |core: &DspiCore| core.dev().unwrap().get(&vc::RADIO::WL_SOURCES, 0).ok()
        .and_then(|b| crate::wifi::sources::Sources::decode(&b)).unwrap_or_default();
    let vban = |core: &DspiCore| core.dev().unwrap().get(&vc::RADIO::VBAN_NAME, 0).ok()
        .and_then(|b| crate::wifi::sources::VbanName::decode(&b));
    let set_vban = |core: &DspiCore, name: &str| {
        core.dev().unwrap().set(&vc::RADIO::VBAN_NAME, 0, &crate::wifi::sources::VbanName::payload(name), true)
    };
    let backup = |c: &std::sync::Mutex<DspiCore>, what: &str| capture(c, "hwtest", &Cancel::default(), &Progress::default())
        .unwrap_or_else(|e| panic!("{what} failed: {}", e.message)).document;

    let core = erased(paged());
    let (rows, stream) = (radio(&core), vban(&core));
    drop(core);
    let other_name = if stream.as_ref().is_some_and(|v| v.in_effect == "HwTest") { "HwTest 2" } else { "HwTest" };
    // Each row's auto switch the other way round, then back before the restore
    let flip = |core: &mut DspiCore, flipped: bool| {
        for r in rows.rows.iter().filter(|r| r.is_built() && r.has_auto_switch()) {
            let bits = if flipped { r.in_effect ^ WIRELESS_AUTO_SWITCH } else { r.in_effect };
            core.set_wireless_source(r.index, bits).unwrap_or_else(|e| panic!("wireless row {}: {e:?}", r.index));
        }
        if let Some(v) = &stream {
            assert_eq!(set_vban(core, if flipped { other_name } else { &v.in_effect }), VcStatus::Ok);
        }
    };
    let run = || {
        let mut core = paged();
        flip(&mut core, true);
        let active = configure_for_backup(&mut core);
        let c = std::sync::Mutex::new(core);
        let started = Instant::now();
        let first = backup(&c, "backup");
        eprintln!("backup took {:.1} s", started.elapsed().as_secs_f64());
        let text = document::serialize(&first);
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/../target/hw-configured.dspibackup"), &text).unwrap();
        assert_eq!(first.presets.iter().map(|p| p.slot).collect::<Vec<_>>(), [0, 3, 5]);
        assert!(first.control_surfaces.is_some() && first.control_interfaces.is_some());

        let mut core = erased(c.into_inner().unwrap());
        flip(&mut core, false);
        core.set_preset_name(8, "Stray").unwrap();
        assert_eq!(core.save_preset(8).unwrap(), PRESET_OK);
        core.fetch_all().unwrap();
        core.cs_fetch_all().unwrap();
        let c = std::sync::Mutex::new(core);
        let doc = document::deserialize(&text).unwrap();
        let started = Instant::now();
        let report = restore(&c, &doc, RestoreOptions::default(), &Cancel::default(), &Progress::default());
        eprintln!("restore took {:.1} s: {:#}", started.elapsed().as_secs_f64(), report.to_json());
        assert!(report.completed(), "{:?}", report.aborted);
        assert_eq!(report.skipped, Vec::<String>::new());
        assert_eq!(report.presets_removed, ["\"Stray\" (slot 9)"]);
        let same = |c: &std::sync::Mutex<DspiCore>, what: &str| {
            let mut out = Vec::new();
            differences(&without_times(&first), &without_times(&backup(c, what)), "", &mut out);
            assert!(out.is_empty(), "{what}: the backups differ:\n{}", out.join("\n"));
        };
        same(&c, "right after");
        {
            let mut core = c.lock().unwrap();
            assert_eq!(core.get_preset_active().unwrap(), active);
            core.poll_save_state();
            assert!(!core.sound_changed() && !core.saving_counts_down(), "{:?}", core.saving());
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
    let mut core = paged();
    flip(&mut core, false);
    thread::sleep(Duration::from_millis(500));
    let settings = |s: &crate::wifi::sources::Sources| s.rows.iter().map(|r| r.in_effect).collect::<Vec<_>>();
    assert_eq!(settings(&radio(&core)), settings(&rows), "wireless inputs put back");
    assert_eq!(vban(&core).map(|v| v.in_effect), stream.map(|v| v.in_effect), "stream name put back");
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

// ── Firmware 1.1.7 beta 4: tone, links, output block, saving ─────────

/// Tone controls and the treble half of loudness.
#[test]
#[ignore]
fn hw_tone_and_loudness_treble() {
    let mut core = paged();
    let o = core.state.clone();
    for (mode, mask, knobs) in [(TONE_MODE_QUAD33, 0x0003, [4.5, -6.0, 1.5]), (TONE_MODE_STANDARD, 0x00FF, [-12.0, 12.0, 0.0])] {
        core.set_tone_enabled(true).unwrap();
        core.set_tone_mode(mode).unwrap();
        core.set_tone_mask(mask).unwrap();
        for (k, db) in [TONE_KNOB_BASS, TONE_KNOB_TREBLE, TONE_KNOB_TILT].into_iter().zip(knobs) {
            core.set_tone_knob(k, db).unwrap();
        }
        core.set_loudness_treble(mode != TONE_MODE_STANDARD).unwrap();
        let want = core.state.clone();
        let got = reread(&mut core);
        let of = |s: &DspState| (s.tone_enabled, s.tone_mode, s.tone_output_mask, s.tone_bass_db, s.tone_treble_db, s.tone_tilt_db, s.loudness_treble);
        assert_eq!(of(&got), of(&want));
        assert_eq!((got.tone_mode, got.tone_bass_db, got.tone_treble_db), (mode, knobs[0], knobs[1]));
    }
    core.set_tone_knob(TONE_KNOB_BASS, 99.0).unwrap();
    assert_eq!(reread(&mut core).tone_bass_db, TONE_RANGE_DB);
    core.state = o;
    core.apply_all_params().unwrap();
}

/// What the state shows after writes to linked channels is what the device
/// did, for every linked setting, and its own notifications agree.
#[test]
#[ignore]
fn hw_channel_links() {
    let mut core = paged();
    let original = core.state.clone();
    let first = core.state.num_input_channels;
    let compare = |core: &mut DspiCore, what: &str| {
        settle(core);
        thread::sleep(Duration::from_millis(250));
        let shown = core.state.clone();
        core.process_notifications();
        let told = core.state.clone();
        core.refresh_params().unwrap();
        let held = core.state.clone();
        for (which, s) in [("the prediction", &shown), ("the notifications", &told)] {
            let n = s.num_output_channels as usize;
            for o in 0..n {
                assert!(close(s.output_gain_db[o], held.output_gain_db[o], 0.02), "{what}: {which}, gain {o}: {} / {}", s.output_gain_db[o], held.output_gain_db[o]);
                assert!(close(s.output_delay_ms[o], held.output_delay_ms[o], 0.03), "{what}: {which}, delay {o}: {} / {}", s.output_delay_ms[o], held.output_delay_ms[o]);
            }
            assert_eq!(s.output_muted, held.output_muted, "{what}: {which}, mutes");
            for i in 0..s.num_input_channels as usize {
                assert!(close(s.input_preamp_db[i], held.input_preamp_db[i], 0.02), "{what}: {which}, trim {i}");
            }
            for c in 0..s.num_channels as usize {
                for b in 0..BANDS_PER_CHANNEL {
                    assert!(crate::links::bands_agree(&s.filters[c][b], &held.filters[c][b]), "{what}: {which}, channel {c} band {b}");
                }
            }
            assert_eq!(s.links, held.links, "{what}: {which}, links");
        }
        held
    };
    let mut t = crate::links::LinkTable::default();
    t[0] = ChannelLink { channels: 0b0011 << first, settings: LINK_S_OUTPUTS, keep: LINK_S_GAIN | LINK_S_DELAY, eq_bands: 0x0FFF, ..Default::default() };
    t[0].set_name("Woofers");
    t[1] = crate::links::starting(&t, 0b11, true);
    // Linked already: each write moves the other output, and the step the
    // device announces for output 2 is older than our own write of it
    core.set_channel_links(&Default::default(), None).unwrap();
    let mut before = crate::links::LinkTable::default();
    before[0] = t[0];
    core.set_channel_links(&before, None).unwrap();
    compare(&mut core, "a link without matching");
    core.set_output_gain(0, -3.0).unwrap();
    core.set_output_gain(1, -5.0).unwrap();
    let s = compare(&mut core, "both ends of a link in turn");
    assert!(close(s.output_gain_db[1], -5.0, 0.02), "{}", s.output_gain_db[1]);
    core.set_channel_links(&Default::default(), None).unwrap();
    core.set_output_gain(0, -3.0).unwrap();
    core.set_output_gain(1, -5.0).unwrap();
    core.set_channel_links(&t, Some((0, first))).expect("LINK.ENTRY, MATCH");
    let s = compare(&mut core, "linking");
    assert_eq!(s.links[0].name_str(), "Woofers");
    core.set_output_gain(0, -9.0).unwrap();
    let s = compare(&mut core, "gain");
    assert!(close(s.output_gain_db[1], -11.0, 0.02), "they keep their 2 dB: {}", s.output_gain_db[1]);
    // The first to reach the end stops the others
    core.set_output_gain(1, 12.0).unwrap();
    core.set_output_gain(0, 12.0).unwrap();
    compare(&mut core, "the end of the range");
    core.set_channel_gain_alone(first, -20.0).unwrap();
    core.set_output_delay_alone(1, 3.0).unwrap();
    compare(&mut core, "one alone");
    core.set_output_delay(0, 1.5).unwrap();
    core.set_output_mute(1, true).unwrap();
    core.set_filter(first + 1, 4, FilterParams { filter_type: FILTER_PEAKING, freq: 900.0, q: 1.2, gain: 3.0, qp: 0.707, bypass: false }).unwrap();
    core.set_input_preamp(1, -4.0).unwrap();
    compare(&mut core, "delay, mute, a band and a trim");
    // A drag: many steps, the partner never shows an older one afterwards
    core.note_link_drag(true);
    for k in 0..60 {
        core.set_output_gain(0, -40.0 + k as f32 * 0.5).unwrap();
        core.process_notifications();
        thread::sleep(Duration::from_millis(10));
    }
    core.note_link_drag(false);
    core.set_output_gain(0, -10.5).unwrap();
    compare(&mut core, "a drag");
    // The device refuses what the table check refuses
    let mut bad = core.state.links;
    bad[3] = bad[0];
    assert!(core.set_channel_links(&bad, None).is_err());
    core.set_channel_links(&Default::default(), None).unwrap();
    core.state = original;
    core.apply_all_params().unwrap();
}

/// Run `n` output slots and wait for them; returns how many ran before. Only
/// a slot in use claims its pins and counts as PWM.
fn run_slots(core: &mut DspiCore, n: u8) -> u8 {
    let was = core.state.output_slot_count;
    if n != was {
        assert_eq!(core.set_output_slot_count(n).unwrap(), PIN_CONFIG_SUCCESS, "{n} slots");
        assert!(core.await_output_block(), "{n} slots never ran");
        eprintln!("{n} output slots run, {was} before");
    }
    was
}

/// The number of running output slots, and the main outputs' switch.
#[test]
#[ignore]
fn hw_output_block() {
    let mut core = paged();
    let slots = core.state.num_pin_outputs;
    let was = (core.state.output_slot_count, core.state.outputs_on);
    for n in [slots - 1, 1, slots] {
        assert_eq!(core.set_output_slot_count(n).unwrap(), PIN_CONFIG_SUCCESS);
        let started = Instant::now();
        assert!(core.await_output_block(), "{n} slots never ran");
        eprintln!("{n} slots after {:?}", started.elapsed());
        assert_eq!(reread(&mut core).output_slot_count, n);
    }
    assert_eq!(core.set_output_slot_count(slots + 1).unwrap(), PIN_CONFIG_INVALID_PARAM);
    assert_eq!(core.has_output_switch(), core.state.platform_id == 1);
    if core.has_output_switch() {
        for on in [false, true] {
            assert_eq!(core.set_outputs_enabled(on).unwrap(), PIN_CONFIG_SUCCESS);
            assert!(core.await_output_block());
            assert_eq!(reread(&mut core).outputs_on, on);
        }
        core.set_outputs_enabled(was.1).unwrap();
        core.await_output_block();
    }
    core.set_output_slot_count(was.0).unwrap();
    assert!(core.await_output_block());
}

/// The device saves its settings by itself; the policy, the volume at
/// startup, the LED and what a hold does with them.
#[test]
#[ignore]
fn hw_saving() {
    let mut core = paged();
    let was = (*core.saving(), core.state.startup_volume_mode, core.state.startup_volume_db);
    eprintln!("{:?}", was.0);
    assert!(was.0.supported);
    core.set_save_policy(crate::saving::SAVE_POLICY_DELAY, 2).unwrap();
    core.set_startup_volume(1, -33.0).unwrap();
    core.set_led_mode(1).unwrap();
    thread::sleep(Duration::from_millis(200));
    core.fetch_all().unwrap();
    let s = *core.saving();
    assert_eq!((s.policy_mode, s.policy_seconds, s.led_mode), (crate::saving::SAVE_POLICY_DELAY, 2, 1));
    assert_eq!((core.state.startup_volume_mode, core.state.startup_volume_db), (1, -33.0));
    assert!(core.saving_counts_down(), "a save is due: {s:?}");
    let deadline = Instant::now() + Duration::from_secs(6);
    while core.saving_counts_down() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(500));
        core.poll_save_state();
    }
    assert_eq!(core.saving().status, crate::saving::SAVE_STATUS_SAVED, "{:?}", core.saving());

    // A hold that is saved, and one that is discarded
    let dev = core.device_manager.device().unwrap();
    let hold = crate::saving::SaveHold::begin(&dev).unwrap();
    core.set_startup_volume(1, -20.0).unwrap();
    assert!(hold.save());
    let hold = crate::saving::SaveHold::begin(&dev).unwrap();
    core.set_startup_volume(1, -50.0).unwrap();
    assert!(hold.discard());
    core.fetch_all().unwrap();
    assert_eq!(core.state.startup_volume_db, -20.0, "the discarded one went back to the saved one");

    core.set_led_mode(was.0.led_mode).unwrap();
    core.set_startup_volume(was.1, was.2).unwrap();
    core.set_save_policy(was.0.policy_mode, was.0.policy_seconds).unwrap();
    core.save_now().unwrap();
}

/// What a preset brings back, taking a save back, and a reset of the sound.
/// Uses the last preset slot.
#[test]
#[ignore]
fn hw_preset_recall_undo_reset() {
    let mut core = paged();
    let slot = (MAX_PRESETS - 1) as u8;
    let active = core.get_preset_active().unwrap();
    core.set_bypass(false).unwrap();
    core.set_output_gain(0, -6.0).unwrap();
    assert_eq!(core.save_preset(slot).unwrap(), PRESET_OK);
    core.set_output_gain(0, -12.0).unwrap();
    assert_eq!(core.save_preset(slot).unwrap(), PRESET_OK);
    core.get_preset_directory().unwrap();
    let s = *core.saving();
    assert_eq!((s.undo_kind, s.undo_slot), (crate::saving::PRESET_UNDO_SAVE, slot));
    assert_eq!(core.undo_preset(s.undo_kind, s.undo_slot), crate::saving::UNDO_DONE);
    thread::sleep(Duration::from_millis(500));
    assert!(close(reread(&mut core).output_gain_db[0], -6.0, 0.02), "the first save is back");
    assert_eq!(core.undo_preset(s.undo_kind, s.undo_slot), crate::saving::UNDO_SUPERSEDED, "once only");

    // The recall is the preset's, saved with it
    let usual = core.state.preset_recall;
    core.set_preset_recall(PRESET_RECALL_MASTER_VOLUME).unwrap();
    assert_eq!(reread(&mut core).preset_recall, PRESET_RECALL_MASTER_VOLUME);
    core.set_preset_recall(usual | PRESET_RECALL_WIRING).unwrap();
    assert_eq!(reread(&mut core).preset_recall, usual | PRESET_RECALL_WIRING);
    core.set_preset_recall(usual).unwrap();

    let before = reread(&mut core);
    assert_eq!(core.reset_sound().unwrap(), FLASH_OK);
    let after = reread(&mut core);
    assert_eq!(after.output_gain_db[0], 0.0);
    assert_eq!((after.input_source, after.user_volume_db, after.master_volume_db), (before.input_source, before.user_volume_db, before.master_volume_db));
    assert_eq!(&after.bulk_raw[OFF_WIRING..OFF_WIRING + wiring::SIZE], &before.bulk_raw[OFF_WIRING..OFF_WIRING + wiring::SIZE]);
    assert!(core.sound_changed(), "a reset is not saved");
    assert_eq!(core.delete_preset(slot).unwrap(), PRESET_OK);
    if active != slot {
        core.load_preset(active).unwrap();
    }
}

/// Settings undo (macOS SettingsHistory): a step of each kind goes back on the
/// board, the outputs running again before the undo returns.
#[test]
#[ignore]
fn hw_settings_undo() {
    use crate::history::{Entry, HISTORY_CONTROLS, HISTORY_DEVICE, HISTORY_WIRING};
    let mut core = paged();
    core.cs_fetch_all().expect("CS caps");
    let before = reread(&mut core);
    let slots = before.num_pin_outputs;
    let volume = if before.startup_volume_db == -41.0 { -42.0 } else { -41.0 };

    core.history_record(HISTORY_DEVICE);
    core.set_startup_volume(1, volume).unwrap();
    core.history_record(HISTORY_WIRING);
    let count = if before.output_slot_count == slots { 1 } else { slots };
    assert_eq!(core.set_output_slot_count(count).unwrap(), PIN_CONFIG_SUCCESS);
    assert!(core.await_output_block());
    // Refused: nothing to go back to
    thread::sleep(Duration::from_millis(1100));
    core.history_record(HISTORY_WIRING);
    assert_eq!(core.set_output_slot_count(slots + 1).unwrap(), PIN_CONFIG_INVALID_PARAM);
    core.history_drop_unchanged();
    let now = reread(&mut core);
    assert_eq!((now.output_slot_count, now.startup_volume_db), (count, volume));

    let Some(Entry::Wiring(io, decode)) = core.history_begin() else { panic!("a wiring step") };
    let problems = core.restore_wiring(*io, decode);
    core.history_end();
    assert!(problems.is_empty(), "{problems:?}");
    let now = reread(&mut core);
    assert_eq!((now.output_slot_count, now.output_pins, now.startup_volume_db), (before.output_slot_count, before.output_pins, volume));

    let Some(Entry::Device(old)) = core.history_begin() else { panic!("a device step") };
    let problems = core.restore_device_settings(&old);
    core.history_end();
    assert!(problems.is_empty(), "{problems:?}");
    let now = reread(&mut core);
    assert_eq!((now.startup_volume_mode, now.startup_volume_db), (before.startup_volume_mode, before.startup_volume_db));
    assert!(core.history_last().is_none());

    // The controls: recorded, and unchanged ones are no step
    core.history_record(HISTORY_CONTROLS);
    assert_eq!(core.history_last(), Some(HISTORY_CONTROLS));
    core.history_drop_unchanged();
    assert!(core.history_last().is_none());
}

/// Undo brings an edited automation back with its events, and leaves Automatic
/// Runs as it was.
#[test]
#[ignore]
fn hw_automation_undo() {
    use crate::cs::config::ControlsConfig;
    let mut core = cs_core();
    let before = ControlsConfig::from_state(&core.cs).unwrap();
    let slot = (0..before.macros.len()).find(|&i| before.macros[i] == Default::default() && before.triggers[i] == Default::default())
        .expect("no free automation");
    let write = |core: &mut DspiCore, name: &str, noun: u8| cs_ok(core, serde_json::json!({ "op": "automation", "index": slot,
        "macro": { "name": name, "steps": [{ "noun": noun, "action": 5, "value": 1 }] },
        "trigger": { "flags": 1, "holdOff": 0, "release": 10, "conditions": [],
                     "events": [{ "noun": 2, "op": 1, "flags": 0, "index": 0, "targets": 0, "value": 1 }] } }));
    let undo = |core: &mut DspiCore, target: &ControlsConfig| {
        let live = ControlsConfig::from_state(&core.cs).unwrap();
        let dev = core.dev().unwrap();
        let problems = crate::cs::CsIo { dev: &dev, cs: &mut core.cs }.write_controls(target, &live, || true);
        assert!(problems.is_empty(), "{problems:?}");
        core.cs_fetch_all().unwrap();
        assert!(ControlsConfig::from_state(&core.cs).as_ref() == Some(target), "the device holds something else");
    };
    assert_eq!(write(&mut core, "one", 3), 0);
    core.cs_fetch_all().unwrap();
    let first = ControlsConfig::from_state(&core.cs).unwrap();
    assert_eq!(write(&mut core, "two", 6), 0);
    undo(&mut core, &first);
    assert!(core.cs.triggers[slot].is_enabled());
    undo(&mut core, &ControlsConfig { armed: first.armed.map(|a| !a), ..first.clone() });
    undo(&mut core, &before);
}

/// INPUT.SOURCES agrees with the block switches.
#[test]
#[ignore]
fn hw_input_sources() {
    let mut core = paged();
    core.fetch_input_sources().expect("INPUT.SOURCES");
    let s = &core.state;
    eprintln!("sources valid {:#06x}, selectable {:#06x}", s.input_sources_valid, s.input_sources_selectable);
    assert!(s.input_sources_supported);
    assert_eq!(s.input_sources_selectable & !s.input_sources_valid, 0);
    assert!(core.input_source_selectable(INPUT_SOURCE_USB));
    assert_eq!(core.input_source_selectable(INPUT_SOURCE_I2S), s.input_enable_mask & INPUT_ENABLE_I2S != 0);
    assert_eq!(core.input_source_selectable(INPUT_SOURCE_BLUETOOTH), s.bluetooth_supported && s.bluetooth_enabled);
}

/// STORE.ERASE of the presets and the settings (never the wireless part): the
/// board restarts with nothing stored. Only with DSPI_HW_ERASE=1.
#[test]
#[ignore]
fn hw_erase() {
    use crate::saving::{ERASE_PRESETS, ERASE_SETTINGS};
    if std::env::var("DSPI_HW_ERASE").as_deref() != Ok("1") {
        eprintln!("skipped: set DSPI_HW_ERASE=1 (empties every preset and the device settings)");
        return;
    }
    let mut core = paged();
    core.set_device_name("Erase me").unwrap();
    core.save_preset(1).unwrap();
    core.erase_device(ERASE_PRESETS | ERASE_SETTINGS).expect("STORE.ERASE");
    drop(core);
    thread::sleep(Duration::from_secs(4));
    let mut core = paged();
    core.fetch_device_name().unwrap();
    assert_eq!(core.state.device_name, [0; NAME_LEN]);
    assert_eq!(core.get_preset_directory().unwrap().occupied_mask & 2, 0);
}
