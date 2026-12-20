//! Binary data-plane frames (Link spec 8): a 4-byte header `type, flags,
//! tag u16` followed by a per-type body, little-endian throughout.
//!
//! Port of the macOS Console's `LinkFrames.swift`, with the Windows Console's
//! error detail (the tag and type of a frame that failed to decode, so a hub
//! can answer UNSUPPORTED or BAD_FRAME under the sender's tag) and its refusal
//! to encode a payload a u16 length cannot describe.

use std::fmt;

use super::status::LinkStatus;

/// Frame type byte (spec 8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameType {
    CmdRequest = 0x01,
    CmdResponse = 0x81,
    Notify = 0x02,
    Poll = 0x03,
    FwData = 0x04,
    FwDataAck = 0x84,
    Resync = 0x05,
}

impl FrameType {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0x01 => Self::CmdRequest,
            0x81 => Self::CmdResponse,
            0x02 => Self::Notify,
            0x03 => Self::Poll,
            0x04 => Self::FwData,
            0x84 => Self::FwDataAck,
            0x05 => Self::Resync,
            _ => return None,
        })
    }
}

/// The USB transfer direction a CMD states (spec 8.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Direction {
    /// Host to device, bmRequestType 0x41.
    Set = 0,
    /// Device to host, bmRequestType 0xC1.
    Get = 1,
}

impl Direction {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Set),
            1 => Some(Self::Get),
            _ => None,
        }
    }
}

/// Session id as carried in NOTIFY `origin` (0 = unknown).
pub type SessionId = u16;

/// The paged command id a request addresses: `(page << 8) | command`.
pub fn command_id(b_request: u8, w_index: u16) -> u16 {
    (w_index & 0xFF00) | b_request as u16
}

/// Why a frame failed to decode or encode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameErrorKind {
    /// A frame type this build does not know. A receiver drops these (spec
    /// 10), and a hub answers one from a client below 0x80 with UNSUPPORTED.
    UnknownType,
    /// The frame ends before its header or body does.
    Truncated,
    /// A CMD request whose direction byte is neither 0 nor 1.
    UnknownDirection,
    /// Encoding only: a payload longer than a u16 length can describe.
    Oversize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameError {
    pub kind: FrameErrorKind,
    /// The offending byte (type or direction), else 0.
    pub value: u8,
    /// The frame type byte, when at least one byte arrived.
    pub frame_type: Option<u8>,
    /// The sender's tag, when the whole header arrived.
    pub tag: Option<u16>,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            FrameErrorKind::UnknownType => write!(f, "unknown frame type 0x{:02X}", self.value),
            FrameErrorKind::Truncated => write!(f, "truncated frame"),
            FrameErrorKind::UnknownDirection => write!(f, "unknown direction {}", self.value),
            FrameErrorKind::Oversize => write!(f, "payload too large to frame"),
        }
    }
}

impl std::error::Error for FrameError {}

/// CMD request (type 0x01, spec 8.2).
///
/// For a SET, `w_length` is the payload length and the encoder always writes
/// `payload.len()`; for a GET it is the number of bytes requested and no
/// payload is written. Build one with [`CmdRequest::set`] or
/// [`CmdRequest::get`] so the two agree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CmdRequest {
    pub tag: u16,
    pub handle: u8,
    pub direction: Direction,
    pub b_request: u8,
    pub w_value: u16,
    pub w_index: u16,
    pub w_length: u16,
    pub payload: Vec<u8>,
}

impl CmdRequest {
    pub fn set(tag: u16, handle: u8, b_request: u8, w_value: u16, w_index: u16, payload: Vec<u8>) -> Self {
        Self {
            tag,
            handle,
            direction: Direction::Set,
            b_request,
            w_value,
            w_index,
            w_length: payload.len().min(u16::MAX as usize) as u16,
            payload,
        }
    }

    pub fn get(tag: u16, handle: u8, b_request: u8, w_value: u16, w_index: u16, w_length: u16) -> Self {
        Self { tag, handle, direction: Direction::Get, b_request, w_value, w_index, w_length, payload: Vec::new() }
    }

    /// A request for paged command `id`: `bRequest = id & 0xFF`,
    /// `wIndex = (id & 0xFF00) | 2` (spec 8.2).
    pub fn for_command(tag: u16, handle: u8, id: u16, direction: Direction, w_value: u16, w_length: u16, payload: Vec<u8>) -> Self {
        let w_index = (id & 0xFF00) | 2;
        match direction {
            Direction::Set => Self::set(tag, handle, id as u8, w_value, w_index, payload),
            Direction::Get => Self::get(tag, handle, id as u8, w_value, w_index, w_length),
        }
    }

    /// The paged command this request addresses; page 0 for a 1.1.6-style
    /// request. Pages reuse command numbers, so tables key on this.
    pub fn command_id(&self) -> u16 {
        command_id(self.b_request, self.w_index)
    }

    pub fn is_paged(&self) -> bool {
        self.w_index >> 8 != 0
    }

    /// Bytes requested (GET) or carried (SET), as the encoder would write it.
    pub fn effective_length(&self) -> usize {
        match self.direction {
            Direction::Set => self.payload.len(),
            Direction::Get => self.w_length as usize,
        }
    }
}

/// CMD response (type 0x81).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CmdResponse {
    pub tag: u16,
    pub status: LinkStatus,
    pub payload: Vec<u8>,
}

/// NOTIFY (type 0x02, spec 8.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifyFrame {
    /// Per-session Link sequence, not the firmware's `seq`.
    pub tag: u16,
    pub handle: u8,
    pub origin: SessionId,
    /// Verbatim v2 notification packet, first byte 0x02.
    pub packet: Vec<u8>,
}

/// POLL (type 0x03, spec 8.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PollFrame {
    pub tag: u16,
    pub handle: u8,
    pub slot: u8,
    pub payload: Vec<u8>,
}

/// FWDATA chunk (type 0x04, spec 8.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FwDataFrame {
    pub tag: u16,
    pub offset: u32,
    pub data: Vec<u8>,
}

/// FWDATA ack (type 0x84).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FwDataAck {
    pub tag: u16,
    pub offset: u32,
    pub status: LinkStatus,
}

/// RESYNC reasons (spec 8.6). Kept raw in the frame so an unknown one decodes.
pub mod resync_reason {
    pub const NOTIFICATIONS_DROPPED: u8 = 0;
    pub const DEVICE_REATTACHED: u8 = 1;
    pub const CACHE_REBUILT: u8 = 2;
}

/// RESYNC (type 0x05). The header tag is written as 0 and ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResyncFrame {
    pub handle: u8,
    pub reason: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    CmdRequest(CmdRequest),
    CmdResponse(CmdResponse),
    Notify(NotifyFrame),
    Poll(PollFrame),
    FwData(FwDataFrame),
    FwDataAck(FwDataAck),
    Resync(ResyncFrame),
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    frame_type: Option<u8>,
    tag: Option<u16>,
}

impl<'a> Reader<'a> {
    fn err(&self, kind: FrameErrorKind, value: u8) -> FrameError {
        FrameError { kind, value, frame_type: self.frame_type, tag: self.tag }
    }
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], FrameError> {
        if self.data.len() - self.pos < n {
            return Err(self.err(FrameErrorKind::Truncated, 0));
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, FrameError> {
        Ok(self.bytes(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, FrameError> {
        let b = self.bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, FrameError> {
        let b = self.bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn rest(&mut self) -> Vec<u8> {
        let s = self.data[self.pos..].to_vec();
        self.pos = self.data.len();
        s
    }
}

fn len16(n: usize) -> Result<u16, FrameError> {
    u16::try_from(n).map_err(|_| FrameError { kind: FrameErrorKind::Oversize, value: 0, frame_type: None, tag: None })
}

impl Frame {
    pub fn frame_type(&self) -> FrameType {
        match self {
            Frame::CmdRequest(_) => FrameType::CmdRequest,
            Frame::CmdResponse(_) => FrameType::CmdResponse,
            Frame::Notify(_) => FrameType::Notify,
            Frame::Poll(_) => FrameType::Poll,
            Frame::FwData(_) => FrameType::FwData,
            Frame::FwDataAck(_) => FrameType::FwDataAck,
            Frame::Resync(_) => FrameType::Resync,
        }
    }

    /// Decodes one frame. Flags and reserved bytes are ignored; bytes after a
    /// length-prefixed payload are ignored too (the length rules).
    pub fn decode(data: &[u8]) -> Result<Frame, FrameError> {
        let mut r = Reader { data, pos: 0, frame_type: None, tag: None };
        let raw_type = r.u8()?;
        r.frame_type = Some(raw_type);
        let _flags = r.u8()?;
        let tag = r.u16()?;
        r.tag = Some(tag);
        let ty = FrameType::from_u8(raw_type).ok_or_else(|| r.err(FrameErrorKind::UnknownType, raw_type))?;
        Ok(match ty {
            FrameType::CmdRequest => {
                let handle = r.u8()?;
                let raw_dir = r.u8()?;
                let direction =
                    Direction::from_u8(raw_dir).ok_or_else(|| r.err(FrameErrorKind::UnknownDirection, raw_dir))?;
                let b_request = r.u8()?;
                let _reserved = r.u8()?;
                let w_value = r.u16()?;
                let w_index = r.u16()?;
                let w_length = r.u16()?;
                let payload = match direction {
                    Direction::Set => r.bytes(w_length as usize)?.to_vec(),
                    Direction::Get => Vec::new(),
                };
                Frame::CmdRequest(CmdRequest { tag, handle, direction, b_request, w_value, w_index, w_length, payload })
            }
            FrameType::CmdResponse => {
                let status = LinkStatus(r.u8()?);
                let _reserved = r.u8()?;
                let length = r.u16()?;
                Frame::CmdResponse(CmdResponse { tag, status, payload: r.bytes(length as usize)?.to_vec() })
            }
            FrameType::Notify => {
                let handle = r.u8()?;
                let _reserved = r.u8()?;
                let origin = r.u16()?;
                Frame::Notify(NotifyFrame { tag, handle, origin, packet: r.rest() })
            }
            FrameType::Poll => {
                let handle = r.u8()?;
                let slot = r.u8()?;
                let length = r.u16()?;
                Frame::Poll(PollFrame { tag, handle, slot, payload: r.bytes(length as usize)?.to_vec() })
            }
            FrameType::FwData => {
                let offset = r.u32()?;
                Frame::FwData(FwDataFrame { tag, offset, data: r.rest() })
            }
            FrameType::FwDataAck => {
                let offset = r.u32()?;
                let status = LinkStatus(r.u8()?);
                Frame::FwDataAck(FwDataAck { tag, offset, status })
            }
            FrameType::Resync => {
                let handle = r.u8()?;
                let reason = r.u8()?;
                Frame::Resync(ResyncFrame { handle, reason })
            }
        })
    }

    /// Encodes the frame. Fails only for a payload a u16 length cannot
    /// describe. A SET's `wLength` is recomputed from its payload, so a field
    /// changed after construction cannot ship a lying length.
    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        let mut out = Vec::with_capacity(16);
        out.push(self.frame_type() as u8);
        out.push(0); // flags
        match self {
            Frame::CmdRequest(f) => {
                out.extend_from_slice(&f.tag.to_le_bytes());
                out.push(f.handle);
                out.push(f.direction as u8);
                out.push(f.b_request);
                out.push(0);
                out.extend_from_slice(&f.w_value.to_le_bytes());
                out.extend_from_slice(&f.w_index.to_le_bytes());
                match f.direction {
                    Direction::Set => {
                        out.extend_from_slice(&len16(f.payload.len())?.to_le_bytes());
                        out.extend_from_slice(&f.payload);
                    }
                    Direction::Get => out.extend_from_slice(&f.w_length.to_le_bytes()),
                }
            }
            Frame::CmdResponse(f) => {
                out.extend_from_slice(&f.tag.to_le_bytes());
                out.push(f.status.0);
                out.push(0);
                out.extend_from_slice(&len16(f.payload.len())?.to_le_bytes());
                out.extend_from_slice(&f.payload);
            }
            Frame::Notify(f) => {
                out.extend_from_slice(&f.tag.to_le_bytes());
                out.push(f.handle);
                out.push(0);
                out.extend_from_slice(&f.origin.to_le_bytes());
                out.extend_from_slice(&f.packet);
            }
            Frame::Poll(f) => {
                out.extend_from_slice(&f.tag.to_le_bytes());
                out.push(f.handle);
                out.push(f.slot);
                out.extend_from_slice(&len16(f.payload.len())?.to_le_bytes());
                out.extend_from_slice(&f.payload);
            }
            Frame::FwData(f) => {
                out.extend_from_slice(&f.tag.to_le_bytes());
                out.extend_from_slice(&f.offset.to_le_bytes());
                out.extend_from_slice(&f.data);
            }
            Frame::FwDataAck(f) => {
                out.extend_from_slice(&f.tag.to_le_bytes());
                out.extend_from_slice(&f.offset.to_le_bytes());
                out.push(f.status.0);
            }
            Frame::Resync(f) => {
                out.extend_from_slice(&0u16.to_le_bytes());
                out.push(f.handle);
                out.push(f.reason);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn round_trips(f: Frame) {
        let wire = f.encode().unwrap();
        assert_eq!(Frame::decode(&wire).unwrap(), f);
    }

    /// Spec 11.1: ROUTE.MASTER_VOLUME (0x0550) to -20 dB.
    #[test]
    fn worked_example_set_master_volume() {
        let f = CmdRequest::for_command(7, 0, 0x0550, Direction::Set, 0, 0, (-20.0f32).to_le_bytes().to_vec());
        assert_eq!(f.w_index, 0x0502);
        assert_eq!(f.b_request, 0x50);
        assert_eq!(Frame::CmdRequest(f).encode().unwrap(), hex("01 00 07 00 00 00 50 00 00 00 02 05 04 00 00 00 A0 C1"));
        assert_eq!(
            Frame::CmdResponse(CmdResponse { tag: 7, status: LinkStatus::OK, payload: vec![] }).encode().unwrap(),
            hex("81 00 07 00 00 00 00 00")
        );
    }

    #[test]
    fn worked_example_get_platform() {
        let f = CmdRequest::for_command(8, 1, 0x0120, Direction::Get, 0, 7, vec![]);
        assert_eq!(f.command_id(), 0x0120);
        assert!(f.is_paged());
        assert_eq!(Frame::CmdRequest(f).encode().unwrap(), hex("01 00 08 00 01 01 20 00 00 00 02 01 07 00"));
    }

    #[test]
    fn a_set_counts_its_payload_and_ignores_a_lying_length() {
        let mut f = CmdRequest::set(1, 0, 0x42, 0, 0x0102, vec![1, 2, 3]);
        assert_eq!(f.w_length, 3);
        f.w_length = 99;
        let wire = Frame::CmdRequest(f).encode().unwrap();
        assert_eq!(&wire[12..14], &[3, 0]);
        match Frame::decode(&wire).unwrap() {
            Frame::CmdRequest(r) => assert_eq!(r.w_length, 3),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_get_carries_no_payload() {
        let mut f = CmdRequest::get(1, 0, 0x43, 0, 0x0102, 64);
        f.payload = vec![1, 2];
        let wire = Frame::CmdRequest(f).encode().unwrap();
        assert_eq!(wire.len(), 14);
        assert_eq!(&wire[12..14], &[64, 0]);
    }

    #[test]
    fn every_frame_type_round_trips() {
        round_trips(Frame::CmdRequest(CmdRequest::set(1, 0, 0xD2, 0, 2, vec![0, 0, 0xA0, 0xC1])));
        round_trips(Frame::CmdRequest(CmdRequest::get(9, 3, 0x10, 5, 0x0902, 300)));
        round_trips(Frame::CmdResponse(CmdResponse { tag: 1, status: LinkStatus::DENIED, payload: vec![] }));
        round_trips(Frame::CmdResponse(CmdResponse { tag: 1, status: LinkStatus::OK, payload: vec![1, 2, 3] }));
        round_trips(Frame::Notify(NotifyFrame { tag: 2, handle: 0, origin: 4, packet: vec![0x02, 0x01] }));
        round_trips(Frame::Poll(PollFrame { tag: 77, handle: 0, slot: 15, payload: vec![0xA5; 80] }));
        round_trips(Frame::FwData(FwDataFrame { tag: 4, offset: 8, data: vec![1, 2, 3] }));
        round_trips(Frame::FwDataAck(FwDataAck { tag: 4, offset: 8, status: LinkStatus::OK }));
        round_trips(Frame::Resync(ResyncFrame { handle: 0, reason: 0 }));
        round_trips(Frame::Resync(ResyncFrame { handle: 3, reason: 9 })); // unknown reason kept
    }

    #[test]
    fn reserved_bytes_are_zero_and_ignored() {
        let wire = Frame::CmdRequest(CmdRequest::get(1, 0, 0x7F, 0, 0, 6)).encode().unwrap();
        assert_eq!(wire[1], 0);
        assert_eq!(wire[7], 0);
        let mut noisy = wire.clone();
        noisy[1] = 0xFF;
        noisy[7] = 0xFF;
        assert_eq!(Frame::decode(&noisy).unwrap().encode().unwrap(), wire);
    }

    #[test]
    fn an_unknown_frame_type_is_a_distinct_error() {
        for raw in [0x00u8, 0x06, 0x7F, 0x85, 0xFF] {
            let e = Frame::decode(&[raw, 0, 0, 0, 0, 0]).unwrap_err();
            assert_eq!(e.kind, FrameErrorKind::UnknownType);
            assert_eq!(e.value, raw);
        }
    }

    #[test]
    fn truncation_fails() {
        let header = [0x01u8, 0x00, 0x07, 0x00];
        for n in 0..4 {
            assert_eq!(Frame::decode(&header[..n]).unwrap_err().kind, FrameErrorKind::Truncated);
        }
        let full = hex("01 00 07 00 00 00 D2 00 00 00 02 00 04 00 00 00 A0 C1");
        for n in 4..full.len() {
            assert_eq!(Frame::decode(&full[..n]).unwrap_err().kind, FrameErrorKind::Truncated, "{n}");
        }
        assert_eq!(Frame::decode(&hex("81 00 08 00 00 00 06 00 01 01")).unwrap_err().kind, FrameErrorKind::Truncated);
    }

    #[test]
    fn an_unknown_status_still_decodes() {
        match Frame::decode(&hex("81 00 07 00 88 00 00 00")).unwrap() {
            Frame::CmdResponse(r) => {
                assert_eq!(r.tag, 7);
                assert_eq!(r.status, LinkStatus(0x88));
                assert!(!r.status.is_known());
            }
            other => panic!("{other:?}"),
        }
        match Frame::decode(&hex("84 00 03 00 00 00 00 00 08")).unwrap() {
            Frame::FwDataAck(a) => assert_eq!(a.status, LinkStatus(0x08)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_unknown_direction_fails() {
        let e = Frame::decode(&hex("01 00 01 00 00 09 42 00 00 00 02 00 00 00")).unwrap_err();
        assert_eq!(e.kind, FrameErrorKind::UnknownDirection);
        assert_eq!(e.value, 9);
    }

    #[test]
    fn a_decode_failure_keeps_the_tag() {
        let e = Frame::decode(&hex("06 00 34 12 00")).unwrap_err();
        assert_eq!((e.kind, e.frame_type, e.tag), (FrameErrorKind::UnknownType, Some(6), Some(0x1234)));
        let e = Frame::decode(&hex("01 00 07 00 00 09 42 00 00 00 02 00 00 00")).unwrap_err();
        assert_eq!((e.frame_type, e.tag), (Some(1), Some(7)));
        let e = Frame::decode(&hex("01 00 07 00 00 00 D2")).unwrap_err();
        assert_eq!((e.kind, e.tag), (FrameErrorKind::Truncated, Some(7)));
        assert_eq!(Frame::decode(&hex("01 00 07")).unwrap_err().tag, None);
    }

    #[test]
    fn an_oversized_payload_refuses_to_encode() {
        let big = Frame::CmdResponse(CmdResponse { tag: 1, status: LinkStatus::OK, payload: vec![0; 65536] });
        assert_eq!(big.encode().unwrap_err().kind, FrameErrorKind::Oversize);
        let poll = Frame::Poll(PollFrame { tag: 1, handle: 0, slot: 0, payload: vec![0; 70000] });
        assert!(poll.encode().is_err());
        let set = Frame::CmdRequest(CmdRequest::set(1, 0, 0x42, 0, 0, vec![0; 70000]));
        assert!(set.encode().is_err());
        let max = Frame::CmdResponse(CmdResponse { tag: 1, status: LinkStatus::OK, payload: vec![0; 65535] });
        assert_eq!(max.encode().unwrap().len(), 65535 + 8);
    }

    #[test]
    fn decodes_from_a_slice_of_a_larger_buffer() {
        let mut padded = vec![0xEE, 0xEE, 0xEE];
        padded.extend(hex("81 00 07 00 00 00 00 00"));
        match Frame::decode(&padded[3..]).unwrap() {
            Frame::CmdResponse(r) => assert_eq!((r.tag, r.status), (7, LinkStatus::OK)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn type_and_direction_values() {
        assert_eq!(FrameType::CmdRequest as u8, 0x01);
        assert_eq!(FrameType::CmdResponse as u8, 0x81);
        assert_eq!(FrameType::Notify as u8, 0x02);
        assert_eq!(FrameType::Poll as u8, 0x03);
        assert_eq!(FrameType::FwData as u8, 0x04);
        assert_eq!(FrameType::FwDataAck as u8, 0x84);
        assert_eq!(FrameType::Resync as u8, 0x05);
        assert_eq!(Direction::Set as u8, 0);
        assert_eq!(Direction::Get as u8, 1);
    }
}
