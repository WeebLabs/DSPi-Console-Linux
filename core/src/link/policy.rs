//! The hub's command authorization table (Link spec 6.3, 9.3): every paged
//! firmware command by its id `(page << 8) | command`, with a class for each
//! direction it has. The table is `third_party/dspi-link/policy/commands.json`,
//! the copy every DSPi Link hub and client embeds.
//!
//! Classified by command id, never by `bRequest` alone (every page reuses the
//! command numbers). Spec 10 rule 7: an id or direction the table does not
//! list is config, so admin only. Port of the macOS Console's `LinkPolicy`.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::frames::{CmdRequest, Direction};
use crate::protocol::{OFF_FLAGS, WIRE_FLAG_DEVICE};
use crate::registry::vc;

/// What a session may do (spec 6.3), least to most privileged. The serde
/// names are the wire strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Read-direction commands, polls, notifications.
    Viewer,
    /// A viewer plus control SETs (EQ, routing, volumes, presets, DSP).
    Control,
    /// Everything, including config.
    Admin,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Viewer, Role::Control, Role::Admin];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Control => "control",
            Role::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "viewer" => Some(Role::Viewer),
            "control" => Some(Role::Control),
            "admin" => Some(Role::Admin),
            _ => None,
        }
    }

    /// Roles are cumulative: a rank comparison.
    pub fn permits(self, class: CommandClass) -> bool {
        match self {
            Role::Viewer => class == CommandClass::Read,
            Role::Control => class != CommandClass::Config,
            Role::Admin => true,
        }
    }
}

/// How much authority a command needs (spec 6.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandClass {
    Read,
    Control,
    Config,
}

/// The classes of one row, per direction.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Classes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub get: Option<CommandClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<CommandClass>,
}

/// One row of the table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandEntry {
    pub id: u16,
    /// `PAGE.NAME`, for logs and UI.
    pub name: String,
    pub classes: Classes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl CommandEntry {
    pub fn class_for(&self, direction: Direction) -> Option<CommandClass> {
        match direction {
            Direction::Get => self.classes.get,
            Direction::Set => self.classes.set,
        }
    }

    pub fn has(&self, direction: Direction) -> bool {
        self.class_for(direction).is_some()
    }

    /// The directions this row lists, GET first.
    pub fn directions(&self) -> Vec<Direction> {
        [Direction::Get, Direction::Set].into_iter().filter(|d| self.has(*d)).collect()
    }
}

#[derive(Debug)]
pub enum PolicyError {
    Json(serde_json::Error),
    DuplicateId(u16),
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PolicyError::Json(e) => write!(f, "commands.json: {e}"),
            PolicyError::DuplicateId(id) => write!(f, "commands.json: duplicate id 0x{id:04X}"),
        }
    }
}

impl std::error::Error for PolicyError {}

/// Bit 0 of the bulk header's flags, at block byte 12. A chunk starts at
/// block offset wValue, and small chunks can split the header.
fn carries_device_flag(request: &CmdRequest) -> bool {
    if request.direction != Direction::Set {
        return false;
    }
    let start = match request.command_id() {
        id if id == vc::STORE::ALL_PARAMS.id => 0,
        id if id == vc::STORE::ALL_PARAMS_CHUNK.id => request.w_value as usize,
        _ => return false,
    };
    OFF_FLAGS
        .checked_sub(start)
        .and_then(|i| request.payload.get(i))
        .is_some_and(|b| b & WIRE_FLAG_DEVICE as u8 != 0)
}

#[derive(Deserialize)]
struct Document {
    spec_version: String,
    #[serde(default)]
    firmware: Option<String>,
    generated: String,
    commands: Vec<CommandEntry>,
}

/// The parsed table and the questions a hub asks of it.
#[derive(Clone, Debug)]
pub struct Policy {
    spec_version: String,
    firmware: Option<String>,
    generated: String,
    entries: Vec<CommandEntry>,
    by_id: HashMap<u16, usize>,
}

/// The table as vendored.
pub const EMBEDDED_JSON: &str = include_str!("../../../third_party/dspi-link/policy/commands.json");

impl Policy {
    /// Parses a table. A duplicate id is an error (as on Windows), so a bad
    /// merge upstream cannot silently pick one class.
    pub fn parse(json: &str) -> Result<Policy, PolicyError> {
        let doc: Document = serde_json::from_str(json).map_err(PolicyError::Json)?;
        let mut by_id = HashMap::with_capacity(doc.commands.len());
        for (i, e) in doc.commands.iter().enumerate() {
            if by_id.insert(e.id, i).is_some() {
                return Err(PolicyError::DuplicateId(e.id));
            }
        }
        Ok(Policy {
            spec_version: doc.spec_version,
            firmware: doc.firmware,
            generated: doc.generated,
            entries: doc.commands,
            by_id,
        })
    }

    /// The embedded table, or `None` if it failed to parse (a build error in
    /// practice; the tests load it). A hub without a table uses
    /// [`Policy::empty`], which only admins pass.
    pub fn embedded() -> Option<&'static Policy> {
        static P: OnceLock<Option<Policy>> = OnceLock::new();
        P.get_or_init(|| match Policy::parse(EMBEDDED_JSON) {
            Ok(p) => Some(p),
            Err(e) => {
                log::error!("link: {e}");
                None
            }
        })
        .as_ref()
    }

    /// The embedded table, or [`Policy::empty`] if it failed to parse, shared.
    pub fn shared() -> std::sync::Arc<Policy> {
        static P: OnceLock<std::sync::Arc<Policy>> = OnceLock::new();
        P.get_or_init(|| std::sync::Arc::new(Policy::embedded().cloned().unwrap_or_else(Policy::empty))).clone()
    }

    /// No rows: everything is config, so only admin passes. The fail-safe
    /// fallback, never "permit all".
    pub fn empty() -> Policy {
        Policy { spec_version: "0".into(), firmware: None, generated: String::new(), entries: vec![], by_id: HashMap::new() }
    }

    pub fn spec_version(&self) -> &str {
        &self.spec_version
    }

    pub fn firmware(&self) -> Option<&str> {
        self.firmware.as_deref()
    }

    pub fn generated(&self) -> &str {
        &self.generated
    }

    pub fn entries(&self) -> &[CommandEntry] {
        &self.entries
    }

    pub fn entry(&self, id: u16) -> Option<&CommandEntry> {
        self.by_id.get(&id).map(|&i| &self.entries[i])
    }

    /// Fails safe: an unlisted id, or an unlisted direction of a listed one,
    /// is config. Page 0 lists nothing.
    pub fn classify(&self, id: u16, direction: Direction) -> CommandClass {
        self.entry(id).and_then(|e| e.class_for(direction)).unwrap_or(CommandClass::Config)
    }

    pub fn is_allowed(&self, role: Role, id: u16, direction: Direction) -> bool {
        role.permits(self.classify(id, direction))
    }

    /// The class of one actual request (spec 9.3). A bulk SET whose header
    /// has the device flag also applies the wiring, so that one is config.
    pub fn classify_request(&self, request: &CmdRequest) -> CommandClass {
        if carries_device_flag(request) {
            CommandClass::Config
        } else {
            self.classify(request.command_id(), request.direction)
        }
    }

    /// Every listed `(id, direction)` this role may not use, sorted by id,
    /// GET before SET within an id: the auth `ok`'s `policy.denied_ids`
    /// (spec 7.3). Unlisted ids are not listed; the fail-safe rule denies
    /// them already.
    pub fn denied(&self, role: Role) -> Vec<(u16, Direction)> {
        let mut rows: Vec<&CommandEntry> = self.entries.iter().collect();
        rows.sort_by_key(|e| e.id);
        let mut out = Vec::new();
        for e in rows {
            for d in e.directions() {
                if !role.permits(e.class_for(d).unwrap_or(CommandClass::Config)) {
                    out.push((e.id, d));
                }
            }
        }
        out
    }

    /// `denied` as the wire's `[[id, dir], ...]` with dir 0 = SET, 1 = GET.
    pub fn denied_ids(&self, role: Role) -> Vec<[u16; 2]> {
        self.denied(role).into_iter().map(|(id, d)| [id, d as u16]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Direction::{Get, Set};

    fn policy() -> &'static Policy {
        Policy::embedded().expect("commands.json parses")
    }

    #[test]
    fn the_embedded_table_loads() {
        let p = policy();
        assert_eq!(p.spec_version(), "1.3");
        assert!(!p.generated().is_empty());
        assert!(p.entries().len() > 250);
        let mut seen = std::collections::HashSet::new();
        for e in p.entries() {
            assert!(seen.insert(e.id), "{}: duplicate", e.name);
            assert!(!e.name.is_empty());
            assert!(e.classes.get.is_some() || e.classes.set.is_some(), "{}", e.name);
            assert_ne!(e.id >> 8, 0, "{}: page 0 has no commands", e.name);
        }
    }

    #[test]
    fn parse_rejects_duplicate_ids() {
        let json = r#"{"spec_version":"1.3","generated":"x","commands":[
            {"id":2320,"name":"A","classes":{"get":"read"}},
            {"id":2320,"name":"B","classes":{"get":"read"}}]}"#;
        assert!(matches!(Policy::parse(json), Err(PolicyError::DuplicateId(2320))));
    }

    #[test]
    fn an_unknown_id_is_config() {
        let p = policy();
        assert!(p.entry(0x0000).is_none());
        assert!(p.entry(0x0050).is_none());
        assert_eq!(p.classify(0x0050, Get), CommandClass::Config);
        assert_eq!(p.classify(0x0000, Set), CommandClass::Config);
    }

    #[test]
    fn a_direction_the_table_does_not_list_is_config() {
        let p = policy();
        assert_eq!(p.classify(0x0910, Get), CommandClass::Read);
        assert_eq!(p.classify(0x0910, Set), CommandClass::Config);
        assert!(!p.is_allowed(Role::Control, 0x0910, Set));
    }

    /// macOS `testControlSurfaceRecordsAreConfig`: what decides which pins a
    /// board drives and what its controls do, under the ids of the new
    /// layouts; the old ones are gone.
    #[test]
    fn control_surface_records_are_config() {
        let p = policy();
        for c in [vc::CS::BINDING, vc::CS::IR_CMD, vc::CS::MACRO_HEADER, vc::CS::MACRO_STEP, vc::CS::DISPLAY_PAGE] {
            assert_eq!(p.classify(c.id, Set), CommandClass::Config, "{c}");
        }
        for old in [0x0A20, 0x0A30, 0x0A40, 0x0A50, 0x0A52, 0x0A72] {
            assert!(p.entry(old).is_none(), "0x{old:04X}");
            assert_eq!(p.classify(old, Get), CommandClass::Config);
        }
    }

    #[test]
    fn spot_checks() {
        let p = policy();
        let cases = [
            (0x0130, Set, CommandClass::Config),  // SYS.ENTER_BOOTLOADER
            (0x0124, Set, CommandClass::Control), // SYS.DEVICE_NAME
            (0x0124, Get, CommandClass::Read),
            (0x0240, Get, CommandClass::Read), // STORE.ALL_PARAMS
            (0x0240, Set, CommandClass::Control),
            (0x0420, Set, CommandClass::Config), // OUTPUT.LATENCY
            (0x0420, Get, CommandClass::Read),
            (0x0560, Set, CommandClass::Control), // ROUTE.USER_VOLUME
            (0x0610, Set, CommandClass::Control), // FILTER.BAND
            (0x0610, Get, CommandClass::Read),
            (0x0710, Set, CommandClass::Control), // DYN.LIMITER_ENABLE
            (0x0910, Get, CommandClass::Read),    // MEAS.LEVELS
        ];
        for (id, d, c) in cases {
            assert_eq!(p.classify(id, d), c, "0x{id:04X} {d:?}");
        }
    }

    /// Spec 6.3: every GET is read, and no SET is.
    #[test]
    fn every_get_is_read_and_no_set_is() {
        for e in policy().entries() {
            if let Some(c) = e.classes.get {
                assert_eq!(c, CommandClass::Read, "{}", e.name);
            }
            if let Some(c) = e.classes.set {
                assert_ne!(c, CommandClass::Read, "{}", e.name);
            }
        }
    }

    #[test]
    fn a_rows_classes_are_per_direction() {
        let p = Policy::parse(
            r#"{"spec_version":"1.3","generated":"x","commands":[
            {"id":1808,"name":"DYN.LIMITER_ENABLE","classes":{"set":"control","get":"read"}},
            {"id":2320,"name":"MEAS.LEVELS","classes":{"get":"read"}}]}"#,
        )
        .unwrap();
        assert_eq!(p.classify(1808, Get), CommandClass::Read);
        assert_eq!(p.classify(1808, Set), CommandClass::Control);
        assert_eq!(p.classify(2320, Set), CommandClass::Config);
    }

    #[test]
    fn role_permissions() {
        let p = policy();
        assert!(!p.is_allowed(Role::Viewer, 0x0610, Set));
        assert!(p.is_allowed(Role::Viewer, 0x0610, Get));
        assert!(p.is_allowed(Role::Control, 0x0610, Set));
        assert!(!p.is_allowed(Role::Control, 0x0130, Set));
        for e in p.entries() {
            for d in e.directions() {
                assert!(p.is_allowed(Role::Admin, e.id, d), "{}", e.name);
            }
        }
        assert!(p.is_allowed(Role::Admin, 0x0000, Set));
    }

    #[test]
    fn denied_lists() {
        let p = policy();
        let viewer = p.denied(Role::Viewer);
        assert!(!viewer.is_empty());
        for &(id, d) in &viewer {
            assert_ne!(p.classify(id, d), CommandClass::Read);
            assert_eq!(d, Set, "a viewer is denied SETs only");
        }
        assert!(viewer.contains(&(0x0610, Set)));
        assert!(viewer.windows(2).all(|w| w[0].0 <= w[1].0), "sorted by id");
        assert!(p.denied(Role::Admin).is_empty());
        let control = p.denied(Role::Control);
        for &(id, d) in &control {
            assert_eq!(p.classify(id, d), CommandClass::Config);
        }
        assert!(control.iter().any(|&(id, _)| id == 0x0130));
        let wire = p.denied_ids(Role::Control);
        assert!(wire.contains(&[0x0130, 0]));
        assert!(wire.contains(&[0x0231, 0]));
    }

    #[test]
    fn the_empty_table_fails_safe() {
        let e = Policy::empty();
        assert!(!e.is_allowed(Role::Control, 0x0610, Set));
        assert!(!e.is_allowed(Role::Viewer, 0x0910, Get));
        assert!(e.is_allowed(Role::Admin, 0x0610, Set));
    }

    /// The table and the firmware registry it was generated from list the
    /// same commands and directions (spec 9.3; Windows
    /// EveryRegistryCommandIsInTheTable, checked here against the vendored
    /// `dspi_commands.json` rather than the app's own registry).
    #[test]
    fn the_table_matches_the_firmware_registry() {
        let raw = include_str!("../../../third_party/dspi-link/policy/firmware/dspi_commands.json");
        let reg: serde_json::Value = serde_json::from_str(raw).unwrap();
        let p = policy();
        let mut missing = vec![];
        let mut known = std::collections::HashSet::new();
        for page in reg["pages"].as_array().unwrap() {
            for c in page["commands"].as_array().unwrap() {
                let id = c["id"].as_u64().unwrap() as u16;
                known.insert(id);
                let name = format!("{}.{} (0x{id:04X})", page["mnemonic"].as_str().unwrap(), c["name"].as_str().unwrap());
                let Some(e) = p.entry(id) else {
                    missing.push(name);
                    continue;
                };
                assert_eq!(e.name, format!("{}.{}", page["mnemonic"].as_str().unwrap(), c["name"].as_str().unwrap()));
                if c["get"].as_bool().unwrap() != e.has(Get) {
                    missing.push(format!("{name} get"));
                }
                if c["set"].as_bool().unwrap() != e.has(Set) {
                    missing.push(format!("{name} set"));
                }
            }
        }
        assert!(missing.is_empty(), "registry and table disagree: {missing:?}");
        let stray: Vec<_> = p.entries().iter().filter(|e| !known.contains(&e.id)).map(|e| e.name.clone()).collect();
        assert!(stray.is_empty(), "rows the registry lacks: {stray:?}");
        assert_eq!(p.entries().len(), 347);
    }
}
