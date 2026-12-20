//! Opt-in tests against a real DSPi on the USB bus (after the macOS
//! Console's live sweep tests). They change the board's settings and leave it
//! with them; they never touch the preset slots other than the last one.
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
use crate::transport::{DeviceError, LinkStatus, ProtocolState};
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
    assert!(status.is_some() && status != Some(LinkStatus::Ok));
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
    // preset source) and followed by a re-read
    thread::sleep(Duration::from_millis(300));
    let r = core.process_notifications();
    eprintln!("after load: flags {:#x}", r.flags);
    assert_ne!(r.flags & crate::notify::NOTIFY_PRESET, 0);
    assert_ne!(r.flags & crate::notify::NOTIFY_REFRESHED, 0);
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
