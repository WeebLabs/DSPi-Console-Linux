//! The fake Wi-Fi device as a standalone listener, for driving the Console
//! app against it without radio hardware. Test-only: it lives in the test
//! binary (the firmware's `ctrl_wire.c` is linked nowhere else) and runs
//! only when asked for, as an ignored test:
//!
//! ```text
//! DSPI_WIFI_FAKE_DEVICE=1 cargo test --release wifi_fake_device_listener -- --ignored --nocapture
//! ```
//!
//! - `DSPI_WIFI_FAKE_DEVICE`: `1` (127.0.0.1:43715), a port, or `ip:port`.
//! - `DSPI_WIFI_FAKE_SERIAL`: the serial (16 hex digits; default
//!   `FA4E0000C0DE0001`). `DSPI_WIFI_FAKE_NAME`: the device name.
//! - `DSPI_WIFI_FAKE_TOKEN`: 16 hex digits for a token; without it the device
//!   is in open mode (any Console, no token).
//! - `DSPI_WIFI_FAKE_CAPTURE`: a JSON capture of a real board's GET replies
//!   (`hw_capture_get_replies`), so the Console reads what a board answers;
//!   without one, unknown GETs answer zeros.
//! - `DSPI_WIFI_FAKE_CONTROL`: a file polled every 200 ms; each line is a
//!   command, and the file is removed once read: `silent` / `loud` (stop and
//!   resume answering: link loss and recovery), `notify <hex>` (push a v2
//!   notification), `bt <link> <play>` (a BT_STATE notification),
//!   `holder` (print who holds control), `quit`.
//! - `DSPI_WIFI_FAKE_BLE`: a file to write a D-Bus address to. The same
//!   device is then also in Bluetooth range of a stand-in for BlueZ on that
//!   private bus: run the app with `DSPI_BLUEZ_BUS` set to it. More commands:
//!   `wifi off|on` (the network path alone), `ble off|on` (out of range and
//!   back), `radio off|on` (the computer's Bluetooth).
//! - `DSPI_WIFI_FAKE_SECONDS`: stop after this long (default: run until
//!   `quit` or the process is killed).
//!
//! The parameter image is a real RP2350 V38 capture; MEAS.LEVELS and the
//! analyser's band frames move, so meters and the analyser have something to
//! show through telemetry.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{FakeDevice, Faults, Model, WireConfig, ANY};
use crate::registry::vc;
use crate::wifi::clock::SystemClock;

pub const ENV: &str = "DSPI_WIFI_FAKE_DEVICE";
const IMAGE: &[u8] = include_bytes!("../../testdata/v42_rp2350.bin");
/// The RP2350 image's channel count (MEAS.LEVELS answers 16 × 2 + 7 bytes)
const CHANNELS: usize = 16;

fn hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

fn bind_addr(v: &str) -> SocketAddrV4 {
    let default = SocketAddrV4::new(Ipv4Addr::LOCALHOST, crate::wifi::wire::DEFAULT_PORT);
    if v == "1" || v.eq_ignore_ascii_case("true") {
        return default;
    }
    if let Ok(port) = v.parse::<u16>() {
        return SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    }
    v.parse::<SocketAddrV4>().unwrap_or(default)
}

/// `{"0x0910:0": "hex", ...}` from `hw_capture_get_replies`.
fn load_capture(path: &str) -> HashMap<(u16, u16), Vec<u8>> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("capture {path}: {e}"));
    let v: serde_json::Value = serde_json::from_str(&text).expect("capture JSON");
    let mut out = HashMap::new();
    for (k, d) in v.as_object().expect("capture object") {
        let Some((id, w)) = k.split_once(':') else { continue };
        let (Ok(id), Ok(w)) = (u16::from_str_radix(id.trim_start_matches("0x"), 16), w.parse::<u16>()) else { continue };
        if let Some(b) = d.as_str().and_then(hex) {
            out.insert((id, w), b);
        }
    }
    out
}

/// A Console-sized board: the V42 image, a radio with Bluetooth on, and
/// every other GET answered.
fn model(serial: &str, name: &str, capture: Option<&str>) -> Model {
    let mut m = Model::new(serial);
    m.name = name.to_string();
    m.fill_unknown = true;
    m.image = IMAGE.to_vec();
    if let Some(path) = capture {
        let cap = load_capture(path);
        eprintln!("fake device: {} captured replies from {path}", cap.len());
        m.regs.extend(cap);
    }
    // The identity this fake answers, over whatever the capture said.
    let (a, b, c, d) = m.firmware;
    m.regs.insert((vc::SYS::PLATFORM.id, ANY), vec![m.platform, a, (b << 4) | c, 9, b, c, d]);
    m.regs.remove(&(vc::SYS::PLATFORM.id, 0));
    // A Wi-Fi board has its radio, and Bluetooth sink + discoverable +
    // connectable on, two pairings.
    m.regs.insert((vc::RADIO::PRESENCE.id, ANY), vec![0, 3, 0, 0, 0, 0, 0, 0]);
    m.regs.remove(&(vc::RADIO::PRESENCE.id, 0));
    m.regs.insert((vc::RADIO::WL_SOURCES.id, ANY), vec![3, 4, 0, 0, 0x07, 0x07, 0x0F, 0, 0, 0, 0x0B, 0, 0, 0, 0x09, 0]);
    m.regs.remove(&(vc::RADIO::WL_SOURCES.id, 0));
    let mut bt = vec![0u8; 256];
    bt[0] = 0x01;
    bt[25] = 2;
    m.regs.insert((vc::RADIO::BT_AUDIO_STATUS.id, ANY), bt);
    m.regs.remove(&(vc::RADIO::BT_AUDIO_STATUS.id, 0));
    m.rta_live = true;
    m
}

/// Meters that move: a slow sine per channel, CPU about 30 %.
fn levels(t: f32) -> Vec<u8> {
    let mut v = vec![0u8; CHANNELS * 2 + 7];
    for ch in 0..CHANNELS {
        let level = 0.25 + 0.2 * (t * 1.3 + ch as f32 * 0.7).sin();
        let raw = (level.clamp(0.0, 1.0) * 32767.0) as u16;
        v[ch * 2..ch * 2 + 2].copy_from_slice(&raw.to_le_bytes());
    }
    let off = CHANNELS * 2;
    v[off] = (28.0 + 6.0 * (t * 0.4).sin()) as u8;
    v[off + 1] = (22.0 + 5.0 * (t * 0.3).cos()) as u8;
    v[off + 6] = 2;
    v
}

/// A band frame for `ch` with `bands` bands: a pink-ish slope that drifts.
fn band_frame(ch: u8, bands: usize, seq: u8, t: f32) -> Vec<u8> {
    let mut v = vec![0u8; 8 + 2 * bands];
    v[0] = crate::rta::RTA_VERSION;
    v[1] = ch;
    v[2] = seq;
    v[3] = bands as u8;
    for b in 0..bands {
        let x = b as f32 / bands.max(1) as f32;
        let level = 150.0 - 70.0 * x + 18.0 * (t * 1.7 + x * 9.0 + ch as f32).sin();
        v[8 + b] = level.clamp(0.0, 255.0) as u8;
        v[8 + bands + b] = (level + 12.0).clamp(0.0, 255.0) as u8;
    }
    v
}

#[test]
#[ignore]
fn wifi_fake_device_listener() {
    let Ok(spec) = std::env::var(ENV) else {
        eprintln!("set {ENV}=1 (or a port, or ip:port) to run the fake Wi-Fi device");
        return;
    };
    let bind = bind_addr(&spec);
    let serial = std::env::var("DSPI_WIFI_FAKE_SERIAL").unwrap_or_else(|_| "FA4E0000C0DE0001".into());
    let name = std::env::var("DSPI_WIFI_FAKE_NAME").unwrap_or_else(|_| "Fake Wi-Fi DSPi".into());
    let token: Option<[u8; 8]> = std::env::var("DSPI_WIFI_FAKE_TOKEN").ok().and_then(|t| hex(&t)).and_then(|b| b.try_into().ok());
    let capture = std::env::var("DSPI_WIFI_FAKE_CAPTURE").ok();
    let control = std::env::var("DSPI_WIFI_FAKE_CONTROL").ok();
    let run_for = std::env::var("DSPI_WIFI_FAKE_SECONDS").ok().and_then(|s| s.parse::<u64>().ok()).map(Duration::from_secs);

    let m = model(&serial, &name, capture.as_deref());
    let bands = m
        .regs
        .get(&(vc::MEAS::RTA_CAPS.id, 0))
        .or_else(|| m.regs.get(&(vc::MEAS::RTA_CAPS.id, ANY)))
        .and_then(|b| crate::rta::Caps::parse(b))
        .map(|c| c.max_bands as usize);
    let dev = FakeDevice::start_at(
        bind,
        m,
        WireConfig { enabled: true, open: token.is_none(), token },
        Faults::default(),
        Arc::new(SystemClock::new()),
    );
    let bluez = std::env::var("DSPI_WIFI_FAKE_BLE").ok().map(|path| {
        use crate::ble::mock_bluez::{bus_or_skip, MockBluez};
        let m = MockBluez::with_device(bus_or_skip("wifi_fake_device_listener", "").expect("dbus-daemon"), &dev);
        std::fs::write(&path, m.address()).expect("the bus address file");
        eprintln!("fake device: also over Bluetooth, on {}", m.address());
        m
    });
    eprintln!(
        "fake Wi-Fi DSPi {serial} \"{name}\" listening on {} ({}){}",
        dev.addr(),
        if token.is_some() { "token" } else { "open mode" },
        bands.map(|n| format!(", analyser {n} bands")).unwrap_or_default()
    );

    let started = Instant::now();
    let mut last_holder: Option<String> = None;
    let mut seq: u8 = 0;
    let mut notify_seq: u8 = 0;
    let mut next_control = Instant::now();
    let mut sets_seen = 0usize;
    loop {
        if run_for.is_some_and(|d| started.elapsed() >= d) {
            break;
        }
        let t = started.elapsed().as_secs_f32();
        seq = seq.wrapping_add(1);
        {
            let mut m = dev.model();
            // Over whatever the capture said (the board's idle meters)
            m.regs.insert((vc::MEAS::LEVELS.id, 0), levels(t));
            if let Some(n) = bands {
                for ch in 0..CHANNELS as u16 {
                    m.regs.insert((vc::MEAS::RTA_BANDS.id, ch), band_frame(ch as u8, n, seq, t));
                }
            }
            // Report the SETs the device took (no payloads: a passphrase or
            // token is never printed, though this fake never gets one).
            for (id, w, _) in m.sets.iter().skip(sets_seen) {
                let n = crate::registry::lookup(*id).map(|c| format!("{}.{}", c.page_name, c.name)).unwrap_or_else(|| format!("{id:#06x}"));
                eprintln!("fake device: SET {n} wValue {w}");
            }
            sets_seen = m.sets.len();
        }
        let holder = dev.holder().map(|(port, _, name)| format!("{name} (port {port})"));
        if holder != last_holder {
            eprintln!("fake device: control {}", holder.as_deref().map(|h| format!("held by {h}")).unwrap_or_else(|| "free".into()));
            last_holder = holder;
        }
        if let Some(path) = control.as_deref().filter(|_| Instant::now() >= next_control) {
            next_control = Instant::now() + Duration::from_millis(200);
            if let Ok(text) = std::fs::read_to_string(path) {
                let _ = std::fs::remove_file(path);
                for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    let mut w = line.split_whitespace();
                    match w.next() {
                        Some("silent") => {
                            dev.faults().silent = true;
                            eprintln!("fake device: silent");
                        }
                        Some("loud") => {
                            dev.faults().silent = false;
                            eprintln!("fake device: answering again");
                        }
                        Some("wifi") => dev.faults().deaf_to = (w.next() == Some("off")).then_some(Ipv4Addr::LOCALHOST),
                        Some("ble") => {
                            let off = w.next() == Some("off");
                            if let Some(m) = &bluez {
                                m.set_away(crate::ble::mock_bluez::DSPI_ADDRESS, off);
                                if off {
                                    dev.ble_air().drop_link();
                                }
                            }
                        }
                        Some("radio") => {
                            let on = w.next() != Some("off");
                            if let Some(m) = &bluez {
                                m.power(on);
                            }
                        }
                        Some("notify") => match w.next().and_then(hex) {
                            Some(p) => dev.push_notification(p),
                            None => eprintln!("fake device: notify <hex>"),
                        },
                        Some("bt") => {
                            let link = w.next().and_then(|v| v.parse::<u8>().ok()).unwrap_or(3);
                            let play = w.next().and_then(|v| v.parse::<u8>().ok()).unwrap_or(1);
                            notify_seq = notify_seq.wrapping_add(1);
                            dev.push_notification(vec![2, 0x13, 0, notify_seq, link, play, 0, 0xFF]);
                            eprintln!("fake device: BT_STATE link {link} play {play}");
                        }
                        Some("holder") => eprintln!("fake device: holder {:?}", dev.holder().map(|h| h.2)),
                        Some("quit") => return,
                        _ => eprintln!("fake device: unknown command {line:?}"),
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
