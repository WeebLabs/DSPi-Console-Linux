//! The paged vendor protocol's command registry (firmware 1.1.7).
//!
//! Every command is a 16-bit id `(page << 8) | number`. On USB the number is
//! bRequest and the page travels in the high byte of wIndex, the vendor
//! interface (2) in its low byte. The command table is generated at build
//! time from `core/protocol/dspi_commands.json`, a verbatim copy of the
//! firmware's registry (`build.rs`); `vc::PAGE::NAME` constants mirror the
//! macOS Console's `VC.PAGE.NAME`.
//!
//! Keep commands in `VendorCommand` end to end: an 8-bit opcode silently
//! drops the page and lands the request on page 0, which has no commands.

/// Registry flag bits (`VendorCommandFlags` on macOS).
pub mod flags {
    pub const USB_ONLY: u8 = 1 << 0;
    pub const SET_USB_ONLY: u8 = 1 << 1;
    pub const BULK: u8 = 1 << 2;
    /// OK means "queued for the main loop"; confirm by reading back.
    pub const DEFERRED: u8 = 1 << 3;
    pub const FLASH: u8 = 1 << 4;
    pub const RESTART: u8 = 1 << 5;
    pub const KEEPALIVE: u8 = 1 << 6;
    /// A SET a wireless source may not send (VC_ERR_BLOCKED).
    pub const WIRED_ONLY: u8 = 1 << 7;
}

/// What wValue addresses. `None` commands require wValue 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddrKind {
    None,
    Channel,
    Input,
    Output,
    OutputAll,
    Slot,
    PinOutput,
    Preset,
    ChannelBand,
    InputOutput,
    Source,
    SpdifRx,
    I2sPair,
    Role,
    CsSlot,
    CsSlotType,
    CsSub,
    CsGroup,
    CsMacro,
    CsMacroStep,
    CsPage,
    CsNoun,
    Page,
    PageCommand,
    Offset,
    Index,
}

/// Length of a command's GET reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GetLen {
    /// No GET.
    None,
    /// Always exactly this many bytes (zero-filled by the firmware).
    Fixed(u16),
    /// Depends on the platform or the request, at most `VC_REPLY_MAX`.
    Var,
}

/// Longest GET reply of a variable-length command (firmware `VC_REPLY_MAX`).
pub const VC_REPLY_MAX: u16 = 256;

/// One paged vendor command and everything the registry says about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VendorCommand {
    pub id: u16,
    pub page_name: &'static str,
    pub name: &'static str,
    pub get: bool,
    pub set: bool,
    pub addr: AddrKind,
    pub get_len: GetLen,
    /// Accepted SET payload length range (both 0 for a zero-length action and
    /// for BULK commands, whose SET takes 1..bulk_cap bytes).
    pub set_min: u8,
    pub set_max: u8,
    pub flags: u8,
    /// Firmware build condition, or None when every build has the command.
    pub build: Option<&'static str>,
}

impl VendorCommand {
    pub const fn page(&self) -> u8 {
        (self.id >> 8) as u8
    }

    pub const fn number(&self) -> u8 {
        self.id as u8
    }

    /// wIndex on USB: the page in the high byte, the vendor interface (2) in the low byte.
    pub const fn usb_index(&self) -> u16 {
        ((self.page() as u16) << 8) | crate::protocol::VENDOR_INTERFACE as u16
    }

    pub const fn has_flag(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    pub const fn is_bulk(&self) -> bool {
        self.has_flag(flags::BULK)
    }

    /// wLength for a GET: the fixed reply length, or `VC_REPLY_MAX`.
    pub const fn reply_len(&self) -> u16 {
        match self.get_len {
            GetLen::Fixed(n) => n,
            GetLen::Var => VC_REPLY_MAX,
            GetLen::None => 0,
        }
    }

    /// `PAGE.NAME`, as macOS logs and shows it.
    pub fn qualified_name(&self) -> String {
        format!("{}.{}", self.page_name, self.name)
    }
}

impl std::fmt::Display for VendorCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.page_name, self.name)
    }
}

/// One page of the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageInfo {
    pub number: u8,
    pub name: &'static str,
    pub revision: u8,
}

/// Generated command constants: `vc::SYS::PROTOCOL_INFO`, `vc::ALL`, `vc::PAGES`.
pub mod vc {
    use super::{flags, AddrKind, GetLen, PageInfo, VendorCommand};
    include!(concat!(env!("OUT_DIR"), "/vendor_commands.rs"));
}

/// The registry entry for an id.
pub fn lookup(id: u16) -> Option<&'static VendorCommand> {
    vc::ALL.iter().find(|c| c.id == id)
}

/// Whether a SET only says "hold this value", so that a newer one to the same
/// command and address makes one still waiting pointless (Link spec 9.1.3).
/// Pages of values only: structure, pins, storage, radio, measurement and
/// diagnostics keep every write, and so do the LINK page's table edits, where
/// the order matters. Writes with no payload are actions.
pub fn coalesces_repeats(id: u16, payload: &[u8]) -> bool {
    const VALUE_PAGES: [u8; 5] = [
        vc::ROUTE::USER_VOLUME.page(),
        vc::FILTER::BAND.page(),
        vc::DYN::LIMITER_ENABLE.page(),
        vc::FX::SUBHARM_SOLO.page(),
        vc::CS::BINDING.page(),
    ];
    const KEEPS_EVERY: u8 = flags::BULK | flags::FLASH | flags::RESTART | flags::KEEPALIVE
        | flags::USB_ONLY | flags::SET_USB_ONLY | flags::WIRED_ONLY;
    !payload.is_empty()
        && (VALUE_PAGES.contains(&((id >> 8) as u8))
            || id == vc::LINK::CHANNEL_GAIN.id
            || id == vc::LINK::CHANNEL_DELAY.id)
        && lookup(id).is_some_and(|c| c.set && c.flags & KEEPS_EVERY == 0)
}

/// `PAGE.NAME` for an id, or its hex.
pub fn name_of(id: u16) -> String {
    lookup(id).map(|c| c.qualified_name()).unwrap_or_else(|| format!("0x{id:04X}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// macOS `testControlSurfaceRecordRows`: the records changed their layout,
    /// so they have new ids, and nothing may reach the old ones.
    #[test]
    fn control_surface_records_have_their_new_rows() {
        let rows = [
            (vc::CS::BINDING, 0x0A23, 24, 24),
            (vc::CS::IR_CMD, 0x0A34, 16, 16),
            (vc::CS::MACRO_HEADER, 0x0A51, 36, 36),
            (vc::CS::MACRO, 0x0A53, 132, 0),
            (vc::CS::MACRO_STEP, 0x0A54, 12, 12),
            (vc::CS::DISPLAY_PAGE, 0x0A74, 24, 24),
            (vc::CS::CAPS, 0x0A10, 51, 0),
            (vc::CS::EXT_STATUS, 0x0A13, 12, 0),
        ];
        for (c, id, get, set) in rows {
            assert_eq!((c.id, c.get_len, c.set_min, c.set_max), (id, GetLen::Fixed(get), set, set), "{c}");
        }
        for old in [0x0A20, 0x0A30, 0x0A40, 0x0A50, 0x0A52, 0x0A72] {
            assert!(lookup(old).is_none(), "0x{old:04X}");
        }
    }

    /// macOS `testActionsAndStructureKeepEveryWrite`.
    #[test]
    fn only_plain_values_coalesce() {
        let p = [1u8, 0, 0, 0];
        for c in [
            vc::SYS::STATS_RESET,
            vc::MEAS::SIGGEN_CONFIG,
            vc::INPUT::SPDIF_RX_ENABLE,
            vc::RADIO::BT_REMOTE,
            vc::STORE::ALL_PARAMS_CHUNK,
            vc::SYS::DEVICE_NAME,
            vc::LINK::ENTRY,
            vc::LINK::MATCH,
        ] {
            assert!(!coalesces_repeats(c.id, &p), "{c}");
        }
        for c in [vc::ROUTE::MASTER_VOLUME, vc::FILTER::BAND, vc::LINK::CHANNEL_GAIN, vc::LINK::CHANNEL_DELAY] {
            assert!(coalesces_repeats(c.id, &p), "{c}");
            assert!(!coalesces_repeats(c.id, &[]), "{c}: no payload is an action");
        }
    }

    /// The generated table must say exactly what the registry file says
    /// (the macOS `VendorCommandsTests` drift check).
    #[test]
    fn generated_table_matches_the_registry() {
        let json: serde_json::Value =
            serde_json::from_str(include_str!("../protocol/dspi_commands.json")).unwrap();
        let mut n = 0;
        for page in json["pages"].as_array().unwrap() {
            let pnum = page["page"].as_u64().unwrap() as u8;
            let info = vc::PAGES.iter().find(|p| p.number == pnum).expect("page in table");
            assert_eq!(info.name, page["mnemonic"].as_str().unwrap());
            assert_eq!(info.revision as u64, page["revision"].as_u64().unwrap());
            for c in page["commands"].as_array().unwrap() {
                n += 1;
                let id = c["id"].as_u64().unwrap() as u16;
                let cmd = lookup(id).unwrap_or_else(|| panic!("0x{id:04x} missing"));
                assert_eq!(cmd.page(), pnum);
                assert_eq!(cmd.number() as u64, c["cmd"].as_u64().unwrap());
                assert_eq!(cmd.name, c["name"].as_str().unwrap());
                assert_eq!(cmd.page_name, info.name);
                assert_eq!(cmd.get, c["get"].as_bool().unwrap());
                assert_eq!(cmd.set, c["set"].as_bool().unwrap());
                assert_eq!(cmd.set_min as u64, c["set_min"].as_u64().unwrap());
                assert_eq!(cmd.set_max as u64, c["set_max"].as_u64().unwrap());
                assert_eq!(cmd.build, c["build"].as_str());
                match (cmd.get_len, &c["get_len"]) {
                    (GetLen::Fixed(a), v) if v.is_u64() => assert_eq!(a as u64, v.as_u64().unwrap()),
                    (GetLen::Var, v) => assert_eq!(v.as_str(), Some("var")),
                    (GetLen::None, _) => assert!(!cmd.get),
                    (l, v) => panic!("{cmd}: get_len {l:?} vs {v}"),
                }
                let names = ["USB_ONLY", "SET_USB_ONLY", "BULK", "DEFERRED", "FLASH", "RESTART", "KEEPALIVE", "WIRED_ONLY"];
                let mut bits = 0u8;
                for f in c["flags"].as_array().unwrap() {
                    bits |= 1 << names.iter().position(|x| *x == f.as_str().unwrap()).unwrap();
                }
                assert_eq!(cmd.flags, bits, "{cmd} flags");
                let addr = format!("{:?}", cmd.addr);
                assert!(!addr.is_empty());
            }
        }
        assert_eq!(n, vc::ALL.len());
        assert_eq!(n, 347);
        assert_eq!(vc::PAGES.len(), 15);
    }

    #[test]
    fn known_rows() {
        let p = vc::SYS::PROTOCOL_INFO;
        assert_eq!((p.id, p.get_len, p.addr), (0x0110, GetLen::Fixed(16), AddrKind::None));
        assert_eq!(p.usb_index(), 0x0102);
        assert_eq!(p.number(), 0x10);
        let b = vc::FILTER::BAND;
        assert_eq!((b.id, b.get_len, b.set_min, b.set_max), (0x0610, GetLen::Fixed(16), 16, 16));
        assert!(b.has_flag(flags::DEFERRED));
        assert_eq!(b.addr, AddrKind::ChannelBand);
        let c = vc::STORE::ALL_PARAMS_CHUNK;
        assert_eq!(c.id, 0x0241);
        assert!(c.is_bulk() && c.has_flag(flags::USB_ONLY));
        assert_eq!(c.addr, AddrKind::Offset);
        assert_eq!(vc::STORE::ALL_PARAMS.get_len, GetLen::Fixed(5692));
        assert_eq!(vc::SYS::ENTER_BOOTLOADER.id, 0x0130);
        assert_eq!(vc::SYS::LAST_RESULT.id, 0x0114);
        assert_eq!(vc::MEAS::LEVELS.get_len, GetLen::Var);    }
}
