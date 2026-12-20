//! The vendored DSPi-Link fixtures (`third_party/dspi-link/fixtures`), the
//! same files the macOS and Windows Consoles test against: every frame
//! byte-exact both ways, every message round-tripped, and the device
//! captures decoded (Windows `LinkFixtureTests`, macOS
//! `LinkFixtureGeneratorTests`).

use std::path::PathBuf;

use serde_json::Value;

use super::frames::{CmdRequest, CmdResponse, Direction, Frame};
use super::hub::device::PlatformReply;
use super::messages::*;
use super::policy::Role;
use super::status::LinkStatus;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../third_party/dspi-link/fixtures")
}

fn read(rel: &str) -> Vec<u8> {
    std::fs::read(fixtures().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn json(rel: &str) -> Value {
    serde_json::from_slice(&read(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn num(v: &Value, k: &str) -> u64 {
    v[k].as_u64().unwrap_or_else(|| panic!("{k} in {v}"))
}

// ── Frames ──

#[test]
fn every_frame_fixture_decodes_as_described_and_re_encodes_byte_exact() {
    let doc = json("frames/frames.json");
    let frames = doc["frames"].as_array().unwrap();
    let mut described = std::collections::HashSet::new();
    for f in frames {
        let file = f["file"].as_str().unwrap();
        described.insert(file.to_string());
        let bytes = read(&format!("frames/{file}"));
        assert_eq!(bytes, unhex(f["hex"].as_str().unwrap()), "{file}: hex and .bin agree");
        let frame = Frame::decode(&bytes).unwrap_or_else(|e| panic!("{file}: {e:?}"));
        match (f["type"].as_str().unwrap(), &frame) {
            ("cmd_request", Frame::CmdRequest(r)) => {
                let dir = if f["direction"] == "set" { Direction::Set } else { Direction::Get };
                assert_eq!(r.tag as u64, num(f, "tag"), "{file}");
                assert_eq!(r.handle as u64, num(f, "handle"));
                assert_eq!(r.direction, dir);
                assert_eq!(r.b_request as u64, num(f, "bRequest"));
                assert_eq!(r.w_value as u64, num(f, "wValue"));
                assert_eq!(r.w_index as u64, num(f, "wIndex"));
                assert_eq!(r.w_length as u64, num(f, "wLength"));
                assert_eq!(r.payload, f["payload_hex"].as_str().map(unhex).unwrap_or_default());
            }
            ("cmd_response", Frame::CmdResponse(r)) => {
                assert_eq!(r.tag as u64, num(f, "tag"));
                assert_eq!(r.status.0 as u64, num(f, "status"));
                assert_eq!(r.payload, f["payload_hex"].as_str().map(unhex).unwrap_or_default());
            }
            ("notify", Frame::Notify(n)) => {
                assert_eq!(n.tag as u64, num(f, "tag"));
                assert_eq!(n.handle as u64, num(f, "handle"));
                assert_eq!(n.origin as u64, num(f, "origin"));
                let p = &f["packet"];
                assert_eq!(n.packet[0] as u64, num(p, "version"));
                assert_eq!(n.packet[1] as u64, num(p, "event"));
                assert_eq!(n.packet[3] as u64, num(p, "seq"));
                assert_eq!(u16::from_le_bytes([n.packet[4], n.packet[5]]) as u64, num(p, "wire_offset"));
                assert_eq!(u16::from_le_bytes([n.packet[6], n.packet[7]]) as u64, num(p, "wire_size"));
                assert_eq!(n.packet[8] as u64, num(p, "source"));
                assert!(super::hub::is_host_sourced(&n.packet));
            }
            ("poll", Frame::Poll(p)) => {
                assert_eq!(p.tag as u64, num(f, "tag"));
                assert_eq!(p.handle as u64, num(f, "handle"));
                assert_eq!(p.slot as u64, num(f, "slot"));
                assert_eq!(p.payload.len() as u64, num(f, "payload_length"));
            }
            ("fwdata", Frame::FwData(d)) => {
                assert_eq!(d.tag as u64, num(f, "tag"));
                assert_eq!(d.offset as u64, num(f, "offset"));
                assert_eq!(d.data, unhex(f["data_hex"].as_str().unwrap()));
            }
            ("fwdata_ack", Frame::FwDataAck(a)) => {
                assert_eq!(a.tag as u64, num(f, "tag"));
                assert_eq!(a.offset as u64, num(f, "offset"));
                assert_eq!(a.status.0 as u64, num(f, "status"));
            }
            ("resync", Frame::Resync(r)) => {
                assert_eq!(r.handle as u64, num(f, "handle"));
                assert_eq!(r.reason as u64, num(f, "reason"));
            }
            (t, other) => panic!("{file}: described as {t}, decoded as {other:?}"),
        }
        assert_eq!(frame.encode().unwrap(), bytes, "{file}: re-encodes byte-exact");
    }
    // Every .bin in the folder is described.
    for entry in std::fs::read_dir(fixtures().join("frames")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if name.ends_with(".bin") {
            assert!(described.contains(&name), "{name} is not in frames.json");
        }
    }
    assert_eq!(described.len(), 9);
}

/// Built from fields, the spec 11 examples encode to the fixture bytes.
#[test]
fn the_spec_examples_encode_from_fields() {
    let set = CmdRequest::set(7, 0, 0x50, 0, 0x0502, vec![0x00, 0x00, 0xA0, 0xC1]);
    assert_eq!(Frame::CmdRequest(set).encode().unwrap(), read("frames/cmd_request_set_master_volume.bin"));
    let get = CmdRequest::for_command(8, 1, 0x0120, Direction::Get, 0, 7, vec![]);
    assert_eq!(Frame::CmdRequest(get).encode().unwrap(), read("frames/cmd_request_get_platform.bin"));
    let denied = CmdResponse { tag: 9, status: LinkStatus::DENIED, payload: vec![] };
    assert_eq!(Frame::CmdResponse(denied).encode().unwrap(), read("frames/cmd_response_denied.bin"));
}

// ── Messages ──

fn message_files() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(fixtures().join("messages"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".json"))
        .collect();
    v.sort();
    v
}

#[test]
fn every_message_fixture_round_trips() {
    let files = message_files();
    assert_eq!(files.len(), 36);
    for file in files {
        let original = json(&format!("messages/{file}"));
        let m = Message::from_value(original.clone()).unwrap_or_else(|e| panic!("{file}: {e:?}"));
        assert!(!matches!(m, Message::Unknown { .. }), "{file} decoded as unknown");
        assert_eq!(m.type_name(), original["t"].as_str().unwrap(), "{file}");
        assert_eq!(m.to_value(), original, "{file}: re-encodes to the same JSON");
        // And through the text form.
        let again = Message::decode(&m.encode()).unwrap();
        assert_eq!(again, m, "{file}");
    }
}

fn ok_body<T: serde::de::DeserializeOwned>(file: &str) -> T {
    match Message::from_value(json(&format!("messages/{file}"))).unwrap() {
        Message::Ok(ok) => ok.decode_body().unwrap_or_else(|e| panic!("{file}: {e}")),
        other => panic!("{file}: {other:?}"),
    }
}

#[test]
fn ok_bodies_decode() {
    let auth: AuthOkBody = ok_body("auth_ok.json");
    assert_eq!(auth.session, 12);
    assert_eq!(auth.role, Role::Control);
    let policy = auth.policy.unwrap();
    assert_eq!(policy.denied_commands(), vec![(0x0130, Direction::Set), (0x0230, Direction::Set)]);
    assert_eq!(policy.denied, Some(vec![]));

    let list: DeviceListBody = ok_body("device_list_ok.json");
    let d = &list.devices[0];
    assert_eq!(d.protocol, Some(DeviceProtocol { major: 1, minor: 0 }));
    assert!(d.speaks_paged());
    assert_eq!(d.state, Some(DeviceState::Online));
    assert_eq!(d.link, Some(LinkKind::Usb));
    assert_eq!(d.wire_version, Some(32));

    let clients: AuthListBody = ok_body("auth_list_ok.json");
    assert_eq!(clients.clients.len(), 2);
    assert_eq!(clients.clients[0].online, Some(true));
    assert_eq!(clients.clients[1].last_seen, None);

    let polls: PollSubscribeBody = ok_body("poll_subscribe_ok.json");
    assert_eq!(polls.granted, vec![PollGrant { slot: 0, hz: 10 }, PollGrant { slot: 1, hz: 12 }]);

    let config: HubConfigBody = ok_body("hub_config_get_ok.json");
    assert_eq!(config.config["uart"]["baud"], 1_000_000);
    assert_eq!(config.config["led"]["pin"], Value::Null);
    assert_eq!(config.options.unwrap()["uart"]["baud"].as_array().unwrap().len(), 5);

    let scan: WifiScanBody = ok_body("hub_wifi_scan_ok.json");
    let current = scan.current.unwrap();
    assert_eq!((current.ssid.as_deref(), current.rssi), (Some("Home"), Some(-50)));
    assert_eq!(scan.networks.len(), 3);
    assert_eq!(scan.networks[2].secure, Some(false));

    let set: HubAuthSetBody = ok_body("hub_auth_set_ok.json");
    assert!(set.token.unwrap().len() > 20);
}

#[test]
fn hub_admin_messages_decode() {
    let m = |f: &str| Message::from_value(json(&format!("messages/{f}"))).unwrap();
    match m("hello_hub_bridge.json") {
        Message::HelloHub(h) => {
            assert_eq!(h.hub.kind, HubKind::Bridge);
            assert!(h.pin_source_is_fixed());
            assert!(h.supports("hub_update"));
            assert_eq!(h.limits.unwrap().max_inflight, Some(4));
            assert_eq!(h.auth, AuthMode::Pin);
        }
        other => panic!("{other:?}"),
    }
    match m("hub_auth_set_pin.json") {
        Message::HubAuthSet(s) => {
            assert_eq!(s.mode, AuthMode::Pin);
            assert_eq!(s.pin.as_deref(), Some("482913"));
            assert!(!format!("{s:?}").contains("482913"), "the PIN stays out of logs");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(m("hub_auth_set_none.json"), Message::HubAuthSet(s) if s.mode == AuthMode::None));
    assert!(matches!(m("hub_config_set.json"), Message::HubConfigSet(s) if s.config["uart"]["baud"] == 921600));
    assert!(matches!(m("hub_config_get.json"), Message::HubConfigGet(_)));
    assert!(matches!(m("hub_config_changed.json"), Message::HubConfigChanged(_)));
    assert!(matches!(m("hub_wifi_scan.json"), Message::HubWifiScan(_)));
    assert!(matches!(m("hub_wifi_join.json"), Message::HubWifiJoin(_)));
    assert!(matches!(m("hub_restart.json"), Message::HubRestart(_)));
    assert!(matches!(m("hub_reset.json"), Message::HubReset(_)));
    assert!(matches!(m("hub_update.json"), Message::HubUpdate(_)));
    assert!(matches!(m("hub_update_done.json"), Message::HubUpdateDone(_)));
    match m("err_bad_field.json") {
        Message::Err(e) => {
            assert_eq!(e.code, "bad_request");
            assert!(e.field.is_some());
        }
        other => panic!("{other:?}"),
    }
}

// ── Device captures ──

#[test]
fn the_device_captures_decode() {
    let capture = json("device/capture.json");

    let platform = read("device/platform.bin");
    assert_eq!(platform, unhex(capture["platform"]["raw_hex"].as_str().unwrap()));
    let p = PlatformReply::parse(&platform).unwrap();
    assert_eq!(p.platform as u64, num(&capture["platform"], "platform"));
    assert_eq!(p.firmware(), capture["platform"]["fw"].as_str().unwrap());
    assert_eq!(p.beta.map(u64::from), capture["platform"]["fw_beta"].as_u64());
    assert_eq!(p.outputs as u64, num(&capture["platform"], "outputs"));

    let bulk = read("device/bulk_v32.bin");
    assert_eq!(bulk.len() as u64, num(&capture["bulk"], "size"));
    assert_eq!(bulk[0] as u64, num(&capture["bulk"], "wire_version"));

    // peaks[num_channels] u16, cpu0 u8, cpu1 u8, clip_flags u32,
    // active_input_channels u8.
    let status = read("device/status_wvalue9.bin");
    let s = &capture["status"];
    assert_eq!(status.len() as u64, num(s, "size"));
    let channels = num(&capture["bulk"], "num_channels") as usize;
    let at = channels * 2;
    assert_eq!(status[at] as u64, num(s, "cpu0"));
    assert_eq!(status[at + 1] as u64, num(s, "cpu1"));
    let clip = u32::from_le_bytes(status[at + 2..at + 6].try_into().unwrap());
    assert_eq!(clip as u64, num(s, "clip_flags"));
    assert_eq!(status[at + 6] as u64, num(s, "active_input_channels"));
    assert_eq!(at + 7, status.len());

    // The bulk read the hub serves is the blob the firmware sent: through
    // the chunked session it comes back whole.
    let device = super::hub::device::fake::FakeHubDevice::new("0123456789ABCDEF");
    device.set_blob(bulk.clone());
    use super::hub::device::HubDevice;
    let r = device.execute(&CmdRequest::for_command(1, 0, 0x0240, Direction::Get, 0, u16::MAX, vec![]));
    assert_eq!(r.payload, bulk);
}
