//! Opt-in tests against a real DSPi on the USB bus (after the macOS
//! Console's live sweep tests). They change the board's settings and leave it
//! with them; they never touch the preset slots other than the last one,
//! except `hw_device_backup_restore_round_trip` (DSPI_HW_BACKUP=restore),
//! which rewrites every slot from a backup it takes first.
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

/// The bulk image decodes to a sane V38 model.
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
        s.input_enable_mask, s.spdif_rx_count, s.decode_config_p1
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
    // Every raw byte we did not model round-trips untouched
    assert_eq!(&got.bulk_raw[OFF_UPMIX2..OFF_UPMIX2 + 116], &original.bulk_raw[OFF_UPMIX2..OFF_UPMIX2 + 116]);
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
    core.reset_buffer_stats().unwrap();
    eprintln!("core 1 mode {}", core.fetch_core1_mode().unwrap());

    let caps = core.fetch_siggen_caps().expect("siggen caps");
    eprintln!("siggen: {} types", caps.type_count);
    let mut cfg = core.fetch_siggen_config().unwrap();
    cfg.signal_type = 0;
    cfg.channel_mask = 0b1;
    cfg.level_db = -60.0;
    cfg.duration_ms = 0;
    core.set_siggen_config(&cfg).unwrap();
    core.siggen_control(SIGGEN_CTL_START).unwrap();
    thread::sleep(Duration::from_millis(300));
    let s = core.fetch_siggen_status().unwrap();
    eprintln!("siggen status {s:?}");
    assert_ne!(s.state, 0, "generator should be running");
    core.siggen_control(SIGGEN_CTL_STOP_NOW).unwrap();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(core.fetch_siggen_status().unwrap().state, 0);
}

#[test]
#[ignore]
fn hw_rta() {
    let mut core = paged();
    // Something to analyse with no host streaming: pink noise on output 1
    let mut cfg = core.fetch_siggen_config().unwrap();
    cfg.signal_type = 1;
    cfg.channel_mask = 0b1;
    cfg.level_db = -50.0;
    cfg.duration_ms = 0;
    core.set_siggen_config(&cfg).unwrap();
    core.siggen_control(SIGGEN_CTL_START).unwrap();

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
    core.siggen_control(SIGGEN_CTL_STOP_NOW).unwrap();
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
/// (src/testdata/v38_rp2350.bin). Some sections are filled first so the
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
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/testdata/v38_rp2350.bin");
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
    let doc = parse(include_str!("testdata/macos_1.1.7.dspipreset")).unwrap();
    let r = core.import_preset(&doc, IMPORT_HARDWARE | IMPORT_VOLUMES).expect("import 1.1.7 file");
    eprintln!("1.1.7 file: {:#?}", r.lines);
    let got = reread(&mut core);
    eprintln!(
        "types {:?} pins {:?} R {:?} levels {:?} mask {} count {} source {} decode {:?} limiter {:?} groups {:?}",
        got.output_types, got.output_pins, got.output_pins_r, got.pwm_levels, got.input_enable_mask, got.spdif_rx_count,
        got.input_source, got.decode_config_p1, got.limiter_enabled, got.limiter_link_group
    );
    assert_eq!(got.spdif_rx_count, 2);
    assert_ne!(got.input_enable_mask & INPUT_ENABLE_I2S, 0, "I2S block on");
    assert_eq!(got.decode_config_p1, [1, 3, 1]);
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
    core.factory_reset().expect("factory reset");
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
    let slot = core.state.num_pin_outputs - 1;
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
    // Every pin output slot holds its pin (fn OUTPUT or PWM, active)
    for slot in 0..core.state.num_pin_outputs {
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
    let slot = core.state.num_pin_outputs - 1;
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
        seen.decode_config_p1 = [0; 3];
        decode_bulk(&img, &mut seen).unwrap();
        assert_eq!(seen.decode_config(), (en, drc, dn), "notifications ({n} patches)");
        core.state.decode_config_p1 = [0; 3];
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
    let (en, _, _) = core.state.decode_config();
    core.state.decode_config_p1 = [(!en) as u8 + 1, 3, 1];
    let sent = encode_bulk(&core.state);
    core.apply_all_params().expect("apply_all_params");
    let got = reread(&mut core);
    let r = OFF_UPMIX..OFF_UPMIX + 44;
    assert_eq!(&got.bulk_raw[r.clone()], &sent[r], "upmix section");
    let r = OFF_UPMIX2..BULK_PARAMS_SIZE;
    assert_eq!(&got.bulk_raw[r.clone()], &sent[r], "upmix v2, spatial and decode sections");
    // Back, and the image is the one we started from
    core.state = original.clone();
    core.apply_all_params().expect("restore");
    let back = reread(&mut core);
    let diff: Vec<usize> = (0..BULK_PARAMS_SIZE).filter(|&i| back.bulk_raw[i] != original.bulk_raw[i]).collect();
    eprintln!("bytes differing after the round trip: {diff:?}");
    assert!(diff.is_empty(), "bulk image not byte-identical at {diff:?}");
}

// ── Control Surfaces, caps v21–v24 ────────────────────────────────────────
// Each test works in a spare binding slot or page slot and puts it back as
// it found it, so the configuration reads clean afterwards if it was clean
// before. Only `hw_cs_save_revert` saves, and only an unchanged
// configuration.

use crate::cs::catalog::{self, noun};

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
    (0..core.cs.display_limits.0.max(1) as usize).find(|&i| core.cs.pages[i][3] & 1 == 0).expect("no free page slot")
}

/// CS.CAPS at v24 with the full noun table, and the catalogue agrees with
/// the device's descriptors (every noun named, the caps-gated rules sane).
#[test]
#[ignore]
fn hw_cs_caps_v24() {
    let core = cs_core();
    let c = &core.cs;
    eprintln!("caps v{}, {} nouns, {} types, {} bindings", c.caps_version, c.nouns.len(), c.types.len(), c.max_bindings);
    assert!(c.caps_version >= 24, "caps v{} (firmware 1.1.7-beta3 reports 24)", c.caps_version);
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
        let nd = d(n);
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
    let mut cases = vec![[noun::FILTER_GAIN, 0, 2, 1 | 8]];
    if core.cs.nouns[noun::BT_NOW_PLAYING as usize].is_displayable() {
        cases.push([noun::BT_NOW_PLAYING, 0, 0, 1 | 8]); // the bar plots the track progress
        cases.push([noun::BT_TITLE, 0, 0, 1]);
    }
    for p in cases {
        let st = cs_ok(&mut core, serde_json::json!({ "op": "displayPage", "index": i,
            "page": { "noun": p[0], "target": p[1], "index": p[2], "flags": p[3] } }));
        eprintln!("page {i} = {p:?}: status {st:#x}, read back {:?}", core.cs.pages[i]);
        assert_eq!(st, 0, "page {p:?} refused");
        assert_eq!(core.cs.pages[i], p);
    }
    // v24: a trigger-only noun is not a page
    let st = cs_ok(&mut core, serde_json::json!({ "op": "displayPage", "index": i,
        "page": { "noun": noun::PRESET_SAVE, "target": 0, "index": 0, "flags": 1 } }));
    assert_ne!(st, 0, "Save Preset accepted as a page");
    assert_eq!(cs_ok(&mut core, serde_json::json!({ "op": "displayPage", "index": i,
        "page": { "noun": 0, "target": 0, "index": 0, "flags": 0 } })), 0);
    assert_eq!(core.cs.pages[i], [0, 0, 0, 0]);
}

/// Revert drops an applied edit; Save of the unchanged configuration
/// succeeds and leaves it clean. Skipped when the board holds unsaved CS
/// edits (a revert would lose them).
#[test]
#[ignore]
fn hw_cs_save_revert() {
    let mut core = cs_core();
    if core.cs.unsaved() {
        eprintln!("the board has unsaved Control Surfaces edits: skipped");
        return;
    }
    let i = cs_free_page(&core);
    let before = core.cs.pages[i];
    assert_eq!(cs_ok(&mut core, serde_json::json!({ "op": "displayPage", "index": i,
        "page": { "noun": noun::OUTPUT_LATENCY, "target": 0, "index": 0, "flags": 1 } })), 0);
    assert!(core.cs.unsaved(), "an applied page should read unsaved");
    let st = cs_ok(&mut core, serde_json::json!({ "op": "revert" }));
    eprintln!("revert: status {st:#x}, page {i} {:?}", core.cs.pages[i]);
    assert_eq!(st, 0);
    assert_eq!(core.cs.pages[i], before);
    assert!(!core.cs.unsaved());
    let st = cs_ok(&mut core, serde_json::json!({ "op": "save" }));
    eprintln!("save: status {st:#x}");
    assert_eq!(st, 0);
    assert!(!core.cs.unsaved());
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
    eprintln!("RADIO.BT_CONFIG implements {:?}", dev.implements(&vc::RADIO::BT_CONFIG));
    eprintln!("state: radio {} bluetooth supported {} enabled {}", core.state.radio_present, core.state.bluetooth_supported, core.state.bluetooth_enabled);
    assert_eq!(core.state.radio_present, present);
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
            AddrKind::CsSlot | AddrKind::CsPage | AddrKind::CsGroup | AddrKind::CsMacro | AddrKind::CsNoun => (0..4).collect(),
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
/// the preset it was on, with any unsaved changes. Written to
/// `target/hw-device-backup.dspibackup`. Only with DSPI_HW_BACKUP=1 (or
/// `restore`): the sound changes while it runs.
#[test]
#[ignore]
fn hw_device_backup() {
    use crate::backup::{capture, document, Cancel, CaptureInput, Progress};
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
    let doc = capture(&c, &CaptureInput { app_version: "hwtest".into(), links: 0 }, &Cancel::default(), &Progress::default())
        .unwrap_or_else(|e| panic!("backup failed: {}", e.message));
    eprintln!("backup took {:.1} s", started.elapsed().as_secs_f64());
    let text = document::serialize(&doc);
    std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/../target/hw-device-backup.dspibackup"), &text).unwrap();
    eprintln!(
        "{} presets, live section {}, warnings {:?}, CS {}, interfaces {}, wireless {}",
        doc.presets.as_ref().map_or(0, Vec::len),
        doc.live.is_some(),
        doc.meta.warnings,
        doc.control_surfaces.is_some(),
        doc.control_interfaces.is_some(),
        doc.wireless.is_some()
    );
    assert_eq!(document::deserialize(&text).unwrap(), doc);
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
    use crate::backup::{capture, document, restore, Cancel, CaptureInput, Progress, RestoreOptions};
    if std::env::var("DSPI_HW_BACKUP").as_deref() != Ok("restore") {
        eprintln!("skipped: set DSPI_HW_BACKUP=restore (rewrites every stored preset from a fresh backup)");
        return;
    }
    // As the app has it after a connect: the live state is the active
    // preset's until something changes (else the first backup keeps a live
    // section and the second, after the restore set a baseline, does not)
    let mut core = paged();
    core.capture_baseline();
    let c = std::sync::Mutex::new(core);
    let input = CaptureInput { app_version: "hwtest".into(), links: 0 };
    let first = capture(&c, &input, &Cancel::default(), &Progress::default())
        .unwrap_or_else(|e| panic!("backup failed: {}", e.message));
    std::fs::write(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../target/hw-device-backup-before-restore.dspibackup"),
        document::serialize(&first),
    )
    .unwrap();

    let started = Instant::now();
    let report = restore(&c, &first, RestoreOptions::default(), &Cancel::default(), &Progress::default());
    eprintln!("restore took {:.1} s: {:#}", started.elapsed().as_secs_f64(), report.to_json());
    assert!(report.completed, "{:?}", report.abort_reason);
    assert!(report.failed().is_empty(), "{:?}", report.failed());

    let second = capture(&c, &input, &Cancel::default(), &Progress::default())
        .unwrap_or_else(|e| panic!("second backup failed: {}", e.message));
    let mut out = Vec::new();
    differences(&without_times(&first), &without_times(&second), "", &mut out);
    // Control Surfaces changes the board had not saved are saved by the
    // restore (its notes say so), so the second backup finds none
    let saved_cs = report.notes().iter().any(|n| n.contains("unsaved Control Surfaces changes"));
    out.retain(|d| !(saved_cs && d.starts_with(".controlSurfaces.hadUnsavedChanges: true / false")));
    assert!(out.is_empty(), "the backups differ:\n{}", out.join("\n"));
}
