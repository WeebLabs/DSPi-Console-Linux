//! Status codes of a tunnelled command (Link spec 8.1) and the close codes a
//! hub uses (spec 5).
//!
//! A status travels as one byte. Codes 0x00..0x7F are the firmware's (its
//! transport statuses 0x00..0x0A and its `VC_ERR_*` result codes 0x10..0x1A)
//! and are forwarded verbatim; 0x80 and above are Link's own. The type is a
//! byte newtype rather than a closed enum so a code this build does not name
//! survives a decode/encode round trip and can be shown in hex (spec 8.1: "a
//! client shows an unknown code in hex and treats it as a final refusal").

use std::fmt;

/// One command's status byte.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct LinkStatus(pub u8);

impl LinkStatus {
    // Firmware transport statuses (CTRL_STATUS_*).
    pub const OK: Self = Self(0x00);
    pub const BUSY: Self = Self(0x01);
    pub const ERROR: Self = Self(0x02);
    pub const BLOCKED: Self = Self(0x03);
    pub const BULK_LOCKED: Self = Self(0x04);
    pub const CRC_ERROR: Self = Self(0x05);
    pub const OVERSIZE: Self = Self(0x06);
    pub const FRAME_ERROR: Self = Self(0x07);
    /// Wi-Fi only; consumed by a hub, never forwarded (spec 9.1.2).
    pub const AUTH: Self = Self(0x08);
    pub const DISABLED: Self = Self(0x09);
    pub const IN_USE: Self = Self(0x0A);

    // Paged protocol result codes (firmware 1.1.7 `VC_ERR_*`).
    pub const VC_UNKNOWN: Self = Self(0x10);
    pub const VC_DIRECTION: Self = Self(0x11);
    pub const VC_LENGTH: Self = Self(0x12);
    pub const VC_ADDRESS: Self = Self(0x13);
    pub const VC_VALUE: Self = Self(0x14);
    pub const VC_UNSUPPORTED: Self = Self(0x15);
    pub const VC_BLOCKED: Self = Self(0x16);
    pub const VC_BUSY: Self = Self(0x17);
    pub const VC_STATE: Self = Self(0x18);
    pub const VC_PIN_INVALID: Self = Self(0x19);
    pub const VC_PIN_IN_USE: Self = Self(0x1A);

    // Link-level codes.
    pub const NO_DEVICE: Self = Self(0x80);
    pub const DENIED: Self = Self(0x81);
    pub const TIMEOUT: Self = Self(0x82);
    pub const TOO_LARGE: Self = Self(0x83);
    pub const RATE_LIMITED: Self = Self(0x84);
    pub const LOCKED: Self = Self(0x85);
    pub const UNSUPPORTED: Self = Self(0x86);
    pub const BAD_FRAME: Self = Self(0x87);

    pub const fn raw(self) -> u8 {
        self.0
    }

    pub fn is_ok(self) -> bool {
        self == Self::OK
    }

    /// The spec 8.1 name, or `None` for a code this build does not know.
    pub fn name(self) -> Option<&'static str> {
        Some(match self.0 {
            0x00 => "OK",
            0x01 => "BUSY",
            0x02 => "ERROR",
            0x03 => "BLOCKED",
            0x04 => "BULK_LOCKED",
            0x05 => "CRC_ERROR",
            0x06 => "OVERSIZE",
            0x07 => "FRAME_ERROR",
            0x08 => "AUTH",
            0x09 => "DISABLED",
            0x0A => "IN_USE",
            0x10 => "VC_ERR_UNKNOWN",
            0x11 => "VC_ERR_DIRECTION",
            0x12 => "VC_ERR_LENGTH",
            0x13 => "VC_ERR_ADDRESS",
            0x14 => "VC_ERR_VALUE",
            0x15 => "VC_ERR_UNSUPPORTED",
            0x16 => "VC_ERR_BLOCKED",
            0x17 => "VC_ERR_BUSY",
            0x18 => "VC_ERR_STATE",
            0x19 => "VC_ERR_PIN_INVALID",
            0x1A => "VC_ERR_PIN_IN_USE",
            0x80 => "NO_DEVICE",
            0x81 => "DENIED",
            0x82 => "TIMEOUT",
            0x83 => "TOO_LARGE",
            0x84 => "RATE_LIMITED",
            0x85 => "LOCKED",
            0x86 => "UNSUPPORTED",
            0x87 => "BAD_FRAME",
            _ => return None,
        })
    }

    /// Whether this build names the code.
    pub fn is_known(self) -> bool {
        self.name().is_some()
    }

    /// A paged-protocol refusal (`VC_ERR_*`): the device refused the request
    /// and changed nothing.
    pub fn is_device_refusal(self) -> bool {
        (0x10..=0x1A).contains(&self.0)
    }

    /// The codes a client resends unchanged (spec 8.1): BUSY, BULK_LOCKED,
    /// VC_ERR_BUSY and RATE_LIMITED. CRC_ERROR is also safe to resend (the
    /// device did not run the frame). TIMEOUT is not: the command may have run.
    pub fn is_retryable(self) -> bool {
        matches!(self, Self::BUSY | Self::BULK_LOCKED | Self::CRC_ERROR | Self::VC_BUSY | Self::RATE_LIMITED)
    }
}

impl fmt::Debug for LinkStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(n) => write!(f, "{n}(0x{:02X})", self.0),
            None => write!(f, "0x{:02X}", self.0),
        }
    }
}

impl fmt::Display for LinkStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl From<u8> for LinkStatus {
    fn from(v: u8) -> Self {
        Self(v)
    }
}

/// The control-plane error codes of spec 7.1, as they travel.
pub mod error_code {
    pub const UNAUTHENTICATED: &str = "unauthenticated";
    pub const DENIED: &str = "denied";
    pub const BAD_REQUEST: &str = "bad_request";
    pub const UNKNOWN_TYPE: &str = "unknown_type";
    pub const NO_DEVICE: &str = "no_device";
    pub const LOCKED: &str = "locked";
    pub const BUSY: &str = "busy";
    pub const RATE_LIMITED: &str = "rate_limited";
    pub const UNSUPPORTED: &str = "unsupported";
    pub const INTERNAL: &str = "internal";
}

/// The spec 7.1 code for a failing command's status, for `poll.error`,
/// `device.snapshot` and `lock.*` replies (the macOS hub's `pollErrorCode`).
/// Anything without a closer match is `internal`.
pub fn error_code_for(status: LinkStatus) -> &'static str {
    match status {
        LinkStatus::NO_DEVICE => error_code::NO_DEVICE,
        LinkStatus::BUSY | LinkStatus::VC_BUSY | LinkStatus::TIMEOUT => error_code::BUSY,
        LinkStatus::RATE_LIMITED => error_code::RATE_LIMITED,
        LinkStatus::LOCKED => error_code::LOCKED,
        LinkStatus::DENIED => error_code::DENIED,
        LinkStatus::UNSUPPORTED
        | LinkStatus::VC_UNKNOWN
        | LinkStatus::VC_DIRECTION
        | LinkStatus::VC_BLOCKED => error_code::UNSUPPORTED,
        _ => error_code::INTERNAL,
    }
}

/// WebSocket close codes a hub sends (spec 5).
pub mod close_code {
    /// Normal close.
    pub const NORMAL: u16 = 1000;
    /// Keepalive failure: no inbound frame for 30 s.
    pub const GOING_AWAY: u16 = 1001;
    /// The client stopped reading: unwritable for 10 s.
    pub const STALLED: u16 = 1011;
    /// The client sent faster than the hub takes its messages.
    pub const TRY_AGAIN_LATER: u16 = 1013;
    /// Protocol error. Clients do not reconnect.
    pub const PROTOCOL_ERROR: u16 = 4000;
    /// Authentication timeout or failure limit.
    pub const AUTH_TIMEOUT: u16 = 4001;
    /// Token revoked.
    pub const REVOKED: u16 = 4002;
    /// Hub shutting down. Clients reconnect with backoff.
    pub const SHUTTING_DOWN: u16 = 4003;

    /// Whether a client should not reconnect after this code (1000, 4000).
    pub fn is_final(code: u16) -> bool {
        matches!(code, NORMAL | PROTOCOL_ERROR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_codes_survive_and_print_in_hex() {
        let s = LinkStatus(0x42);
        assert!(!s.is_known());
        assert_eq!(format!("{s:?}"), "0x42");
        assert_eq!(format!("{:?}", LinkStatus::LOCKED), "LOCKED(0x85)");
    }

    #[test]
    fn retryable_set_is_the_spec_list() {
        for s in [LinkStatus::BUSY, LinkStatus::BULK_LOCKED, LinkStatus::VC_BUSY, LinkStatus::RATE_LIMITED] {
            assert!(s.is_retryable(), "{s:?}");
        }
        for s in [LinkStatus::TIMEOUT, LinkStatus::LOCKED, LinkStatus::DENIED, LinkStatus::VC_VALUE, LinkStatus(0x42)] {
            assert!(!s.is_retryable(), "{s:?}");
        }
    }

    /// The macOS hub's `pollErrorCode` table (LinkHubTests
    /// testPollErrorCodesUseTheSpecVocabulary).
    #[test]
    fn error_codes_use_the_spec_vocabulary() {
        assert_eq!(error_code_for(LinkStatus::NO_DEVICE), "no_device");
        assert_eq!(error_code_for(LinkStatus::TIMEOUT), "busy");
        assert_eq!(error_code_for(LinkStatus::BUSY), "busy");
        assert_eq!(error_code_for(LinkStatus::VC_BUSY), "busy");
        assert_eq!(error_code_for(LinkStatus::RATE_LIMITED), "rate_limited");
        assert_eq!(error_code_for(LinkStatus::LOCKED), "locked");
        assert_eq!(error_code_for(LinkStatus::DENIED), "denied");
        assert_eq!(error_code_for(LinkStatus::UNSUPPORTED), "unsupported");
        assert_eq!(error_code_for(LinkStatus::VC_UNKNOWN), "unsupported");
        assert_eq!(error_code_for(LinkStatus::ERROR), "internal");
        assert_eq!(error_code_for(LinkStatus::VC_VALUE), "internal");
    }

    #[test]
    fn device_refusals_are_the_vc_range() {
        assert!(LinkStatus::VC_UNKNOWN.is_device_refusal());
        assert!(LinkStatus::VC_PIN_IN_USE.is_device_refusal());
        assert!(!LinkStatus::ERROR.is_device_refusal());
        assert!(!LinkStatus::LOCKED.is_device_refusal());
    }
}
