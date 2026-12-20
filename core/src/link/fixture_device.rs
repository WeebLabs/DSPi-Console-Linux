//! A board made of the spec's device captures
//! (`third_party/dspi-link/fixtures/device`), for running the hub without
//! hardware: `DSPI_LINK_FAKE_DEVICE=1` attaches one when sharing starts.
//!
//! It answers `SYS.PLATFORM`, `SYS.SERIAL` and `SYS.DEVICE_NAME` from the
//! capture, serves the V32 bulk image through `STORE.ALL_PARAMS_CHUNK`
//! sessions (a chunked write replaces it), `MEAS.LEVELS` with the captured
//! status frame, any other GET with zeros and any other SET with OK.

use std::sync::{Arc, Mutex};

use super::frames::{CmdRequest, CmdResponse, Direction};
use super::hub::device::{cmd, decode_name_field, HubDevice, HubDeviceInfo, BULK_HEADER_LEN, DEVICE_NAME_LEN};
use super::messages::DeviceProtocol;
use super::status::LinkStatus;

pub const FIXTURE_BULK: &[u8] = include_bytes!("../../../third_party/dspi-link/fixtures/device/bulk_v32.bin");
pub const FIXTURE_PLATFORM: &[u8] = include_bytes!("../../../third_party/dspi-link/fixtures/device/platform.bin");
pub const FIXTURE_STATUS: &[u8] = include_bytes!("../../../third_party/dspi-link/fixtures/device/status_wvalue9.bin");
pub const FIXTURE_SERIAL: &str = "0123456789ABCDEF";

/// The environment switch that serves this device.
pub const FAKE_DEVICE_ENV: &str = "DSPI_LINK_FAKE_DEVICE";

pub fn fake_device_requested() -> bool {
    std::env::var(FAKE_DEVICE_ENV).is_ok_and(|v| !v.is_empty() && v != "0")
}

struct State {
    blob: Vec<u8>,
    incoming: Vec<u8>,
    name: [u8; DEVICE_NAME_LEN],
}

pub struct FixtureDevice {
    state: Mutex<State>,
    generation: u64,
}

impl FixtureDevice {
    pub fn new() -> Arc<Self> {
        let mut name = [0u8; DEVICE_NAME_LEN];
        let n = b"Fixture DSPi";
        name[..n.len()].copy_from_slice(n);
        Arc::new(FixtureDevice {
            state: Mutex::new(State { blob: FIXTURE_BULK.to_vec(), incoming: Vec::new(), name }),
            generation: crate::transport::next_generation(),
        })
    }

    /// The bulk image as it stands (tests).
    pub fn blob(&self) -> Vec<u8> {
        self.state.lock().unwrap().blob.clone()
    }

    fn get(&self, request: &CmdRequest) -> Result<Vec<u8>, LinkStatus> {
        let len = request.w_length as usize;
        let st = self.state.lock().unwrap();
        let mut out = match request.command_id() {
            cmd::SYS_PLATFORM => FIXTURE_PLATFORM.to_vec(),
            cmd::SYS_SERIAL => {
                let mut s = FIXTURE_SERIAL.as_bytes().to_vec();
                s.resize(16, 0);
                s
            }
            cmd::SYS_DEVICE_NAME => st.name.to_vec(),
            cmd::MEAS_LEVELS => FIXTURE_STATUS.to_vec(),
            cmd::STORE_ALL_PARAMS_CHUNK => {
                let offset = request.w_value as usize;
                if offset >= st.blob.len() {
                    return Err(LinkStatus::VC_ADDRESS);
                }
                st.blob[offset..st.blob.len().min(offset + len)].to_vec()
            }
            cmd::STORE_ALL_PARAMS => st.blob.clone(),
            _ => vec![0; len],
        };
        out.truncate(len);
        Ok(out)
    }

    fn set(&self, request: &CmdRequest) -> LinkStatus {
        let mut st = self.state.lock().unwrap();
        match request.command_id() {
            cmd::SYS_DEVICE_NAME => {
                let mut name = [0u8; DEVICE_NAME_LEN];
                let n = request.payload.len().min(DEVICE_NAME_LEN - 1);
                name[..n].copy_from_slice(&request.payload[..n]);
                st.name = name;
            }
            cmd::STORE_ALL_PARAMS_CHUNK => {
                let offset = request.w_value as usize;
                if offset == 0 {
                    st.incoming.clear();
                }
                if offset != st.incoming.len() {
                    st.incoming.clear();
                    return LinkStatus::VC_STATE;
                }
                st.incoming.extend_from_slice(&request.payload);
                if st.incoming.len() >= BULK_HEADER_LEN {
                    let total = u16::from_le_bytes([st.incoming[6], st.incoming[7]]) as usize;
                    if st.incoming.len() >= total {
                        let mut image = std::mem::take(&mut st.incoming);
                        image.truncate(total);
                        st.blob = image;
                    }
                }
            }
            _ => {}
        }
        LinkStatus::OK
    }
}

impl HubDevice for FixtureDevice {
    fn info(&self) -> HubDeviceInfo {
        let mut info = HubDeviceInfo::new(FIXTURE_SERIAL).with_platform(FIXTURE_PLATFORM);
        info.wire_version = FIXTURE_BULK.first().copied();
        info.board_name = Some(decode_name_field(&self.state.lock().unwrap().name));
        info.protocol = Some(DeviceProtocol { major: 1, minor: 3 });
        info
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn is_connected(&self) -> bool {
        true
    }

    fn control(&self, request: &CmdRequest) -> CmdResponse {
        let tag = request.tag;
        match request.direction {
            Direction::Get => match self.get(request) {
                Ok(payload) => CmdResponse { tag, status: LinkStatus::OK, payload },
                Err(status) => CmdResponse { tag, status, payload: vec![] },
            },
            Direction::Set => CmdResponse { tag, status: self.set(request), payload: vec![] },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_whole_blob_reads_back_through_chunks() {
        let d = FixtureDevice::new();
        let r = d.execute(&CmdRequest::for_command(1, 0, cmd::STORE_ALL_PARAMS, Direction::Get, 0, 8192, vec![]));
        assert_eq!(r.status, LinkStatus::OK);
        assert_eq!(r.payload, FIXTURE_BULK);
    }

    #[test]
    fn a_chunked_write_replaces_the_image() {
        let d = FixtureDevice::new();
        let mut image = FIXTURE_BULK.to_vec();
        image[100] ^= 0xFF;
        let r = d.execute(&CmdRequest::for_command(2, 0, cmd::STORE_ALL_PARAMS, Direction::Set, 0, image.len() as u16, image.clone()));
        assert_eq!(r.status, LinkStatus::OK);
        assert_eq!(d.blob(), image);
    }

    #[test]
    fn identity_comes_from_the_capture() {
        let info = FixtureDevice::new().info();
        assert_eq!(info.serial, FIXTURE_SERIAL);
        assert_eq!(info.platform, 1);
        assert_eq!(info.firmware.as_deref(), Some("1.1.6"));
        assert_eq!(info.firmware_beta, Some(5));
        assert_eq!(info.outputs, 9);
        assert_eq!(info.wire_version, Some(32));
    }
}
