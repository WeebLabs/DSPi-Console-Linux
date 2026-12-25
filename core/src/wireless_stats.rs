//! System Statistics' health rows for the wireless inputs (macOS
//! `WirelessStats.swift`). Layouts are the firmware's RADIO page replies.

use serde_json::{json, Value};

use crate::protocol::{INPUT_SOURCE_AIRPLAY, INPUT_SOURCE_BLUETOOTH, INPUT_SOURCE_VBAN};
use crate::registry::{vc, VendorCommand};
use crate::transport::{Device, VcStatus};

const BT_AUDIO_LEN: u16 = 256;
const BT_AAC_LEN: u16 = 48;
const BT_APTX_LEN: u16 = 32;
const AIRPLAY_STATUS_LEN: u16 = 156;
const AIRPLAY_STREAM_LEN: u16 = 240;
const WIFI_STATUS_LEN: u16 = 40;
const VBAN_STATUS_LEN: u16 = 134;

const GREY: &str = "grey";
const GREEN: &str = "green";
const YELLOW: &str = "yellow";
const ORANGE: &str = "orange";
const RED: &str = "red";

const NOT_INPUT_NOTE: &str = "Counters show while VBAN is the input source.";
const NONE: &str = "-";

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn i32_at(b: &[u8], o: usize) -> i32 {
    u32_at(b, o) as i32
}
fn ip(b: &[u8]) -> String {
    format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
}
fn named(names: &[&str], i: u8) -> String {
    names.get(i as usize).map_or_else(|| format!("State {i}"), |n| n.to_string())
}

fn row(title: &str, value: impl Into<String>) -> Value {
    json!({"title": title, "value": value.into()})
}
/// Orange while `alert`.
fn counter(title: &str, value: String, alert: bool) -> Value {
    json!({"title": title, "value": value, "tint": if alert { ORANGE } else { "" }})
}
fn state(title: &str, value: String, dot: &str) -> Value {
    json!({"title": title, "value": value, "dot": dot})
}
fn tipped(title: &str, value: String, tip: String) -> Value {
    json!({"title": title, "value": value, "tip": tip})
}
fn ms(us: u32) -> String {
    format!("{:.1} ms", us as f64 / 1000.0)
}
fn ppm(x100: i32) -> String {
    format!("{:+.2} ppm", x100 as f64 / 100.0)
}

/// RADIO.BT_AUDIO_STATUS (256 B), the codec from RADIO.BT_AAC_STATUS (48 B)
/// or RADIO.BT_APTX_STATUS (32 B).
fn bluetooth(b: &[u8], aac: Option<&[u8]>, aptx: Option<&[u8]>) -> Option<Value> {
    if b.len() < 228 {
        return None;
    }
    let (connected, streaming) = (b[0] & 0x08 != 0, b[0] & 0x20 != 0);
    let playout = named(&["Idle", "Filling", "Playing", "Underrun", "Refilling"], b[168]);
    let dot = match b[168] {
        2 => GREEN,
        1 | 4 => ORANGE,
        3 => RED,
        _ => GREY,
    };
    let rate = |name: &str, bits: u32| if bits > 0 { format!("{name} {:.0} kbit/s", bits as f64 / 1000.0) } else { name.to_string() };
    let codec = match (aac.filter(|a| a.len() >= 12), aptx.filter(|a| a.len() >= 8)) {
        (Some(a), _) if a[1] == 1 => rate("AAC", u32_at(a, 8)),
        // Both replies name the configured codec; only this one has its rate.
        (_, Some(a)) if a[1] == 2 => rate("aptX HD", u32_at(a, 4)),
        (_, Some(a)) if a[1] == 3 => rate("aptX", u32_at(a, 4)),
        _ if !streaming && b[18] == 0 => NONE.into(),
        // SBC frame header byte 2 is the bitpool of the newest frame.
        _ if b[23] != 0 => format!("SBC, bitpool {}", b[23]),
        _ => "SBC".into(),
    };
    let signal = if b[167] == 0x80 { NONE.into() } else { format!("{} dBm", b[167] as i8) };
    let underruns = u32_at(b, 184);
    Some(json!({"title": "BLUETOOTH INPUT", "rows": [
        state("Playout", if connected { playout } else { "No Phone".into() }, dot),
        row("Codec", codec),
        row("Phone Signal", signal),
        row("Buffer", format!("{:.1} / {} ms", u16_at(b, 180) as f64 / 10.0, u16_at(b, 178))),
        row("Lowest Fill", format!("{} frames", u16_at(b, 172))),
        counter("Underruns", format!("{underruns} ({} ms)", u32_at(b, 188)), underruns > 0),
        row("Late Frames Dropped", u32_at(b, 192).to_string()),
        row("Sequence Gaps", u32_at(b, 40).to_string()),
        row("Bad Frames", u32_at(b, 212).to_string()),
        row("Longest Arrival Gap", ms(u32_at(b, 52))),
        row("Clock Trim", ppm(i32_at(b, 216))),
        row("Decode CPU", format!("{:.1}%", u16_at(b, 220) as f64 / 10.0)),
    ]}))
}

/// The Wi-Fi link, from RADIO.WIFI_STATUS.
fn wifi_rows(w: Option<&[u8]>) -> [Value; 3] {
    let w = w.filter(|w| w.len() >= 18);
    let signal = w.filter(|w| w[0] == 3).map_or_else(
        || NONE.to_string(),
        |w| {
            let dbm = w[4] as i8;
            let word = if dbm >= -60 { "Good" } else if dbm >= -72 { "Fair" } else { "Weak" };
            format!("{dbm} dBm ({word})")
        },
    );
    let channel = w.filter(|w| w[5] != 0).map_or_else(|| NONE.to_string(), |w| w[5].to_string());
    [row("Wi-Fi Signal", signal), row("Wi-Fi Channel", channel), row("Wi-Fi Drops", w.map_or(0, |w| u16_at(w, 16)).to_string())]
}

fn network_playout(state: u8) -> String {
    named(&["Idle", "Timing", "Running", "Resyncing", "Prefilling"], state)
}

/// RADIO.AIRPLAY_STATUS (156 B), RADIO.AIRPLAY_STREAM session 0 (240 B) and
/// the Wi-Fi link.
fn airplay(b: &[u8], stream: Option<&[u8]>, wifi: Option<&[u8]>) -> Option<Value> {
    if b.len() < 100 {
        return None;
    }
    /// One ALAC packet: 352 frames at 44.1 kHz.
    const PACKET_MS: f64 = 352.0 / 44.1;
    let (session, playout) = (b[1], b[93]);
    let dot = match session {
        4 if playout == 2 => GREEN,
        0 => GREY,
        _ => ORANGE,
    };
    let r = stream.filter(|r| r.len() >= 72);
    let r16 = |o| r.map_or(0, |r| u16_at(r, o));
    // Session counters from byte 72, in radio/ap_recv.h AP_S_* order.
    let count = |i: usize| match r {
        Some(r) if i < u16_at(r, 2) as usize && 76 + 4 * i <= r.len() => u32_at(r, 72 + 4 * i),
        _ => 0,
    };
    let (missed, underruns) = (count(3), count(4));
    let mut rows = vec![
        state("Session", named(&["Idle", "Connected", "Announced", "Set Up", "Streaming"], session), dot),
        row("Sender", if session != 0 { ip(&b[4..8]) } else { NONE.into() }),
        row("Playout", network_playout(playout)),
        row("Latency", format!("{} ms", r16(6))),
        row("Buffer", format!("{:.0} ms", r16(14) as f64 * PACKET_MS)),
        counter("Underruns", underruns.to_string(), underruns > 0),
        counter("Missed Audio", format!("{:.0} ms", missed as f64 * PACKET_MS), missed > 0),
        row("Resends", format!("{} of {}", count(13), count(12))),
        row("Longest Arrival Gap", ms(u32_at(b, 24))),
        row("Worst Lateness", ms(u32_at(b, 40))),
        row("Sender Clock", ppm(r.map_or(0, |r| i32_at(r, 28)))),
    ];
    rows.extend(wifi_rows(wifi));
    Some(json!({"title": "AIRPLAY INPUT", "rows": rows}))
}

/// RADIO.VBAN_STATUS (134 B) and the Wi-Fi link. Bytes 1 to 131 read zero
/// unless VBAN is the input, so only byte 0 is read then.
fn vban(b: &[u8], wifi: Option<&[u8]>) -> Option<Value> {
    if b.len() < VBAN_STATUS_LEN as usize {
        return None;
    }
    let (is_input, live, settling) = (b[0] & 0x04 != 0, b[0] & 0x10 != 0, b[0] & 0x20 != 0);
    let word = |text: &str, dot| state("Stream", text.into(), dot);
    if !is_input {
        return Some(json!({"title": "VBAN INPUT", "note": NOT_INPUT_NOTE, "rows": [word("Not the input", GREY)]}));
    }
    let playout = network_playout(b[1]);
    let stream = match (live, settling, b[1]) {
        (false, ..) => word("No Stream", GREY),
        (_, true, _) => word("Settling", YELLOW),
        (.., 2) => word("Playing", GREEN),
        _ => word(&playout, ORANGE),
    };
    let rate = u32_at(b, 28);
    let frames_ms = |frames: u32| if rate > 0 { frames as f64 * 1000.0 / rate as f64 } else { 0.0 };
    let when_live = |text: String| if live { text } else { NONE.to_string() };
    let name = String::from_utf8_lossy(&b[12..28]).trim_end_matches('\0').to_string();
    let c: Vec<u32> = (0..10).map(|i| u32_at(b, 44 + 4 * i)).collect();
    let (lost, late, reordered, dup, foreign, refused, bad) = (c[2], c[3], c[4], c[5], c[6], c[7], c[8]);
    let ignored = dup.wrapping_add(foreign).wrapping_add(refused).wrapping_add(bad);
    let underruns = u32_at(b, 100);
    let mut rows = vec![
        stream,
        row("Stream Name", if live && !name.is_empty() { name } else { NONE.into() }),
        row("Sender", when_live(format!("{}:{}", ip(&b[4..8]), u16_at(b, 8)))),
        row("Format", if live && rate > 0 { format!("{:.1} kHz, {} ch", rate as f64 / 1000.0, b[2]) } else { NONE.into() }),
        row("Packet Size", when_live(format!("{} frames", u16_at(b, 10)))),
        row("Playout", playout),
        row("Latency", format!("{} ms, most {}", u16_at(b, 32), u16_at(b, 34))),
        row("Buffer", format!("{:.0} ms", frames_ms(u32_at(b, 40)))),
        counter("Underruns", format!("{underruns} ({:.0} ms)", frames_ms(u32_at(b, 104))), underruns > 0),
        counter("Lost Packets", lost.to_string(), lost > 0),
        row("Late Packets", late.to_string()),
        row("Reordered", reordered.to_string()),
        tipped("Ignored Packets", ignored.to_string(), format!("Duplicates {dup}, other senders {foreign}, wrong format {refused}, malformed {bad}")),
        tipped("Longest Arrival Gap", if settling { "Settling".into() } else { ms(u32_at(b, 84)) }, "Measured from 5 s after each stream starts".into()),
        tipped("Resyncs", u32_at(b, 108).to_string(), "Times playback was placed in the buffer. Each stream start counts 2.".into()),
        row("Clock Trim", ppm(i32_at(b, 116))),
    ];
    rows.extend(wifi_rows(wifi));
    Some(json!({"title": "VBAN INPUT", "can_clear": true, "rows": rows}))
}

/// The section for input `source`: `{title, rows: [{title, value, dot?,
/// tint?, tip?}], note?, can_clear?}`. `Ok(None)`: no such section; an error
/// (a lost poll) keeps what was shown.
pub fn read(dev: &Device, source: u8) -> Result<Option<Value>, ()> {
    let main = |cmd: &VendorCommand, len| match dev.poll(cmd, 0, len) {
        Ok(d) => Ok(Some(d)),
        Err(e) if e.status() == Some(VcStatus::Timeout) => Err(()),
        Err(_) => Ok(None),
    };
    let also = |cmd: &VendorCommand, len| dev.poll(cmd, 0, len).ok();
    let codec = |cmd: &VendorCommand, len| (dev.implements(cmd) == Some(true)).then(|| also(cmd, len)).flatten();
    Ok(match source {
        INPUT_SOURCE_BLUETOOTH => main(&vc::RADIO::BT_AUDIO_STATUS, BT_AUDIO_LEN)?.and_then(|b| {
            let aac = codec(&vc::RADIO::BT_AAC_STATUS, BT_AAC_LEN);
            let aptx = codec(&vc::RADIO::BT_APTX_STATUS, BT_APTX_LEN);
            bluetooth(&b, aac.as_deref(), aptx.as_deref())
        }),
        INPUT_SOURCE_AIRPLAY => main(&vc::RADIO::AIRPLAY_STATUS, AIRPLAY_STATUS_LEN)?.and_then(|b| {
            let stream = also(&vc::RADIO::AIRPLAY_STREAM, AIRPLAY_STREAM_LEN);
            airplay(&b, stream.as_deref(), also(&vc::RADIO::WIFI_STATUS, WIFI_STATUS_LEN).as_deref())
        }),
        INPUT_SOURCE_VBAN => {
            main(&vc::RADIO::VBAN_STATUS, VBAN_STATUS_LEN)?.and_then(|b| vban(&b, also(&vc::RADIO::WIFI_STATUS, WIFI_STATUS_LEN).as_deref()))
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::GetLen;
    use crate::transport::mock::{device, MockTransport};

    fn put16(b: &mut [u8], o: usize, v: u16) {
        b[o..o + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put32(b: &mut [u8], o: usize, v: u32) {
        b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn of<'a>(v: &'a Value, title: &str) -> &'a Value {
        v["rows"].as_array().unwrap().iter().find(|r| r["title"] == title).unwrap_or_else(|| panic!("no row {title}"))
    }
    fn val<'a>(v: &'a Value, title: &str) -> &'a str {
        of(v, title)["value"].as_str().unwrap()
    }

    #[test]
    fn lengths_match_the_registry() {
        for (cmd, len) in [
            (&vc::RADIO::BT_AUDIO_STATUS, BT_AUDIO_LEN),
            (&vc::RADIO::BT_AAC_STATUS, BT_AAC_LEN),
            (&vc::RADIO::BT_APTX_STATUS, BT_APTX_LEN),
            (&vc::RADIO::AIRPLAY_STATUS, AIRPLAY_STATUS_LEN),
            (&vc::RADIO::VBAN_STATUS, VBAN_STATUS_LEN),
            (&vc::RADIO::WIFI_STATUS, WIFI_STATUS_LEN),
        ] {
            assert_eq!(cmd.get_len, GetLen::Fixed(len), "{:#06x}", cmd.id);
        }
    }

    #[test]
    fn bluetooth_playout_and_sbc() {
        let mut b = vec![0u8; 256];
        b[0] = 0x28;
        (b[18], b[23]) = (0x21, 53);
        put32(&mut b, 40, 7);
        put32(&mut b, 52, 41_500);
        b[167] = -58i8 as u8;
        b[168] = 2;
        put16(&mut b, 172, 9);
        put16(&mut b, 178, 120);
        put16(&mut b, 180, 1_125);
        for (o, v) in [(184, 3), (188, 45), (192, 2), (212, 1), (216, -1_234i32 as u32)] {
            put32(&mut b, o, v);
        }
        put16(&mut b, 220, 87);
        let s = bluetooth(&b, None, None).unwrap();
        let expect = [
            ("Playout", "Playing"),
            ("Codec", "SBC, bitpool 53"),
            ("Phone Signal", "-58 dBm"),
            ("Buffer", "112.5 / 120 ms"),
            ("Lowest Fill", "9 frames"),
            ("Underruns", "3 (45 ms)"),
            ("Late Frames Dropped", "2"),
            ("Sequence Gaps", "7"),
            ("Bad Frames", "1"),
            ("Longest Arrival Gap", "41.5 ms"),
            ("Clock Trim", "-12.34 ppm"),
            ("Decode CPU", "8.7%"),
        ];
        assert_eq!(s["rows"].as_array().unwrap().len(), expect.len());
        for (t, v) in expect {
            assert_eq!(val(&s, t), v, "{t}");
        }
        assert_eq!((of(&s, "Playout")["dot"].as_str(), of(&s, "Underruns")["tint"].as_str()), (Some(GREEN), Some(ORANGE)));
    }

    #[test]
    fn bluetooth_codecs_and_no_phone() {
        let mut b = vec![0u8; 256];
        assert_eq!(val(&bluetooth(&b, None, None).unwrap(), "Playout"), "No Phone");
        assert_eq!(val(&bluetooth(&b, None, None).unwrap(), "Codec"), "-");
        (b[0], b[167]) = (0x28, 0x80);
        let codec = |n: u8, bits: u32| {
            let mut aac = vec![0u8; 48];
            aac[1] = n;
            put32(&mut aac, 8, if n == 1 { bits } else { 0 });
            let mut aptx = vec![0u8; 32];
            aptx[1] = n;
            put32(&mut aptx, 4, if n > 1 { bits } else { 0 });
            val(&bluetooth(&b, Some(&aac), Some(&aptx)).unwrap(), "Codec").to_string()
        };
        assert_eq!(codec(1, 255_600), "AAC 256 kbit/s");
        assert_eq!(codec(1, 0), "AAC");
        assert_eq!(codec(2, 576_000), "aptX HD 576 kbit/s");
        assert_eq!(codec(3, 352_800), "aptX 353 kbit/s");
        assert_eq!(codec(0, 0), "SBC");
        assert_eq!(val(&bluetooth(&b, None, None).unwrap(), "Phone Signal"), "-");
        assert!(bluetooth(&b[..100], None, None).is_none());
    }

    fn joined(rssi: i8, channel: u8, drops: u16) -> Vec<u8> {
        let mut w = vec![0u8; 40];
        (w[0], w[4], w[5]) = (3, rssi as u8, channel);
        put16(&mut w, 16, drops);
        w
    }

    #[test]
    fn airplay_session_stream_and_wifi() {
        let mut st = vec![0u8; 156];
        st[1] = 4;
        st[4..8].copy_from_slice(&[192, 168, 1, 20]);
        put32(&mut st, 24, 88_000);
        put32(&mut st, 40, 12_500);
        st[93] = 2;
        let mut sr = vec![0u8; 240];
        put16(&mut sr, 2, 17);
        put16(&mut sr, 6, 150);
        put16(&mut sr, 14, 18);
        put32(&mut sr, 28, -310i32 as u32);
        for (i, v) in [(3, 4), (4, 1), (12, 30), (13, 28)] {
            put32(&mut sr, 72 + 4 * i, v);
        }
        let s = airplay(&st, Some(&sr), Some(&joined(-67, 36, 2))).unwrap();
        for (t, v) in [
            ("Session", "Streaming"),
            ("Sender", "192.168.1.20"),
            ("Playout", "Running"),
            ("Latency", "150 ms"),
            ("Buffer", "144 ms"),
            ("Underruns", "1"),
            ("Missed Audio", "32 ms"),
            ("Resends", "28 of 30"),
            ("Longest Arrival Gap", "88.0 ms"),
            ("Worst Lateness", "12.5 ms"),
            ("Sender Clock", "-3.10 ppm"),
            ("Wi-Fi Signal", "-67 dBm (Fair)"),
            ("Wi-Fi Channel", "36"),
            ("Wi-Fi Drops", "2"),
        ] {
            assert_eq!(val(&s, t), v, "{t}");
        }
        // Idle: no peer; not joined: no signal; no stream reply: zeros.
        let mut st = vec![0u8; 156];
        st[4] = 10;
        let mut w = joined(-50, 0, 0);
        w[0] = 2;
        let s = airplay(&st, None, Some(&w)).unwrap();
        assert_eq!((val(&s, "Sender"), val(&s, "Wi-Fi Signal"), val(&s, "Resends"), val(&s, "Wi-Fi Channel")), ("-", "-", "0 of 0", "-"));
    }

    /// 'Bench1' from 192.168.1.24:65450, 48 kHz, 12 s in.
    fn bench() -> Vec<u8> {
        let mut b = vec![0u8; 134];
        b[..4].copy_from_slice(&[0x1D, 2, 2, 1]);
        b[4..8].copy_from_slice(&[192, 168, 1, 24]);
        put16(&mut b, 8, 65450);
        put16(&mut b, 10, 256);
        b[12..18].copy_from_slice(b"Bench1");
        put32(&mut b, 28, 48000);
        put16(&mut b, 32, 250);
        put16(&mut b, 34, 258);
        for (o, v) in [(36, 12936), (40, 11607), (44, 2245), (48, 2361740), (84, 13480), (108, 2), (116, 133), (128, 3)] {
            put32(&mut b, o, v);
        }
        b
    }

    #[test]
    fn vban_reading() {
        let s = vban(&bench(), Some(&joined(-55, 6, 0))).unwrap();
        for (t, v) in [
            ("Stream", "Playing"),
            ("Stream Name", "Bench1"),
            ("Sender", "192.168.1.24:65450"),
            ("Format", "48.0 kHz, 2 ch"),
            ("Packet Size", "256 frames"),
            ("Playout", "Running"),
            ("Latency", "250 ms, most 258"),
            ("Buffer", "242 ms"),
            ("Underruns", "0 (0 ms)"),
            ("Longest Arrival Gap", "13.5 ms"),
            ("Resyncs", "2"),
            ("Clock Trim", "+1.33 ppm"),
            ("Wi-Fi Signal", "-55 dBm (Good)"),
        ] {
            assert_eq!(val(&s, t), v, "{t}");
        }
        assert_eq!(s["can_clear"], true);
        assert!(vban(&bench()[..133], None).is_none());
        // Every counter at its own offset.
        let mut b = bench();
        for i in 0..10 {
            put32(&mut b, 44 + 4 * i, i as u32 + 1);
        }
        put32(&mut b, 100, 11);
        put32(&mut b, 104, 4800);
        put32(&mut b, 116, -250i32 as u32);
        let s = vban(&b, None).unwrap();
        assert_eq!((val(&s, "Lost Packets"), val(&s, "Late Packets"), val(&s, "Reordered"), val(&s, "Ignored Packets")), ("3", "4", "5", "30"));
        assert_eq!(of(&s, "Ignored Packets")["tip"], "Duplicates 6, other senders 7, wrong format 8, malformed 9");
        assert_eq!((val(&s, "Underruns"), val(&s, "Clock Trim")), ("11 (100 ms)", "-2.50 ppm"));
    }

    #[test]
    fn vban_states() {
        let with = |flags: u8, playout: u8| {
            let mut b = bench();
            (b[0], b[1]) = (flags, playout);
            vban(&b, None).unwrap()
        };
        let s = with(0x3D, 2);
        assert_eq!((val(&s, "Stream"), val(&s, "Longest Arrival Gap")), ("Settling", "Settling"));
        let s = with(0x0D, 0);
        assert_eq!((val(&s, "Stream"), val(&s, "Sender"), val(&s, "Packet Size")), ("No Stream", "-", "-"));
        assert_eq!(val(&with(0x1D, 4), "Stream"), "Prefilling");
        let s = with(0x03, 2);
        assert_eq!((val(&s, "Stream"), s["note"].as_str(), s["rows"].as_array().unwrap().len()), ("Not the input", Some(NOT_INPUT_NOTE), 1));
        assert!(s.get("can_clear").is_none());
    }

    #[test]
    fn only_the_selected_input_is_read_and_a_lost_poll_keeps_the_view() {
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let n = asked.clone();
        let (dev, _) = device(MockTransport::new(move |r| {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if r.id() == vc::RADIO::VBAN_STATUS.id { Ok(bench()) } else { Err(VcStatus::Timeout) }
        }));
        assert_eq!(read(&dev, 0), Ok(None));
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0, "USB: nothing asked");
        let s = read(&dev, INPUT_SOURCE_VBAN).unwrap().unwrap();
        assert_eq!(val(&s, "Wi-Fi Signal"), "-", "a side read lost costs only its rows");
        assert_eq!(read(&dev, INPUT_SOURCE_AIRPLAY), Err(()));
    }
}
