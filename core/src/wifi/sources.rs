//! Settings > Inputs > Wi-Fi Inputs as data (macOS `WirelessSources.swift`,
//! `WiFiInputs.swift`, `VbanStreamName.swift`): the rows of RADIO.WL_SOURCES
//! against the protocols this Console knows, the VBAN stream name, and the
//! writes not yet seen in a read. Pure: the reads and writes are in
//! `adoption.rs`, the page's lifetime in `ffi.rs`.

use serde_json::{json, Value};

use super::radio::{bluetooth, Failure, Tint};
use crate::protocol::{INPUT_SOURCE_AIRPLAY, INPUT_SOURCE_VBAN};
use crate::transport::VcStatus;
use crate::types::{
    WIRELESS_AUTO_SWITCH, WIRELESS_CAP_AUTO_SWITCH, WIRELESS_CAP_BUILT, WIRELESS_CAP_DISCOVERABLE, WIRELESS_CAP_INPUT,
    WIRELESS_ENABLED, WIRELESS_SOURCE_AIRPLAY, WIRELESS_SOURCE_BLUETOOTH, WIRELESS_SOURCE_VBAN,
};

/// Room for eight rows: the device answers only the rows it has.
pub const REPLY_LEN: u16 = 4 + 4 * 8;

const LIVE_IS_INPUT: u8 = 0x01;
const LIVE_REACHABLE: u8 = 0x02;
const LIVE_PLAYING: u8 = 0x04;
const LIVE_RETURN_ARMED: u8 = 0x08;
const LIVE_SESSION_WAITING: u8 = 0x10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub index: u8,
    /// The queued value while a write waits, else the stored one.
    pub in_effect: u8,
    pub stored: u8,
    pub caps: u8,
    pub live: u8,
    /// A write of this row's own settings is not in flash yet.
    pub queued: bool,
}

impl Row {
    pub fn is_built(&self) -> bool {
        self.caps & WIRELESS_CAP_BUILT != 0
    }
    pub fn auto_switch(&self) -> bool {
        self.in_effect & WIRELESS_AUTO_SWITCH != 0
    }
    pub fn return_armed(&self) -> bool {
        self.live & LIVE_RETURN_ARMED != 0
    }
    pub fn reachable(&self) -> bool {
        self.live & LIVE_REACHABLE != 0
    }
    pub fn has_auto_switch(&self) -> bool {
        self.caps & WIRELESS_CAP_AUTO_SWITCH != 0
    }
    pub fn has_scan_modes(&self) -> bool {
        self.caps & WIRELESS_CAP_DISCOVERABLE != 0
    }
}

/// A whole RADIO.WL_SOURCES reply, rows this Console has no name for included.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Sources {
    /// Some radio settings write is queued (not necessarily one of these rows).
    pub radio_write_queued: bool,
    pub rows: Vec<Row>,
}

impl Sources {
    /// Count and row size come from the header, so firmware with more or
    /// longer rows parses; a reply too short for a row ends the list there.
    pub fn decode(b: &[u8]) -> Option<Sources> {
        if b.len() < 4 || b[1] < 4 {
            return None;
        }
        let rows = b[4..]
            .chunks(b[1] as usize)
            .take(b[0] as usize)
            .take_while(|r| r.len() >= 4)
            .enumerate()
            .map(|(i, r)| Row { index: i as u8, in_effect: r[0], stored: r[1], caps: r[2], live: r[3], queued: i < 8 && b[3] & (1 << i) != 0 })
            .collect();
        Some(Sources { radio_write_queued: b[2] & 1 != 0, rows })
    }

    pub fn row(&self, index: u8) -> Option<&Row> {
        self.rows.iter().find(|r| r.index == index)
    }

    /// The Bluetooth row, where the image has it.
    pub fn bluetooth(&self) -> Option<&Row> {
        self.row(WIRELESS_SOURCE_BLUETOOTH).filter(|r| r.is_built())
    }
}

pub fn name(row: u8) -> String {
    match row {
        WIRELESS_SOURCE_BLUETOOTH => "Bluetooth".into(),
        WIRELESS_SOURCE_AIRPLAY => "AirPlay".into(),
        WIRELESS_SOURCE_VBAN => "VBAN".into(),
        n => format!("Wireless source {n}"),
    }
}

// ── VBAN stream name ──

/// RADIO.VBAN_NAME: u8 flags (1 write queued), 0, char[16] in effect,
/// char[16] stored. The one stream name VBAN's auto switch takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VbanName {
    pub in_effect: String,
    pub stored: String,
    pub queued: bool,
}

impl VbanName {
    pub const LEN: usize = 34;
    pub const MAX: usize = 16;

    pub fn decode(b: &[u8]) -> Option<VbanName> {
        (b.len() >= Self::LEN).then(|| VbanName { in_effect: Self::text(&b[2..18]), stored: Self::text(&b[18..34]), queued: b[0] & 1 != 0 })
    }

    /// Up to the first NUL; a byte the field could not hold reads as "?".
    pub fn text(b: &[u8]) -> String {
        b.iter().take_while(|&&c| c != 0).map(|&c| if (32..127).contains(&c) { c as char } else { '?' }).collect()
    }

    /// What the field accepts: printable ASCII, at most 16 characters.
    pub fn sanitize(name: &str) -> String {
        name.chars().filter(|c| (' '..='~').contains(c)).take(Self::MAX).collect()
    }

    /// The SET payload: the name's bytes, or one NUL for no name.
    pub fn payload(name: &str) -> Vec<u8> {
        let clean = Self::sanitize(name);
        if clean.is_empty() { vec![0] } else { clean.into_bytes() }
    }
}

// ── The section's model ──

pub const TITLE: &str = "Wi-Fi Inputs";
pub const LIST_FOOTER: &str = "Protocols that are on appear in the Source picker.";
pub const FOOTER: &str = "These settings change only over USB.";
pub const AUTO_SWITCH_CAPTION: &str =
    "When on, a sender that starts playing takes the input until it stops. When off, a protocol is reachable only while it is the input.";
pub const STREAM_NAME_LABEL: &str = "Stream name";
pub const STREAM_NAME_NOTE: &str = "Auto Switch takes the input only for a stream with this name. Once VBAN is the input, any stream plays.";
pub const STREAM_NAME_MISSING: &str = "Auto Switch is on, but with no stream name it never switches to VBAN.";

/// The section's fixed copy, for the UI.
pub fn copy_json() -> Value {
    json!({
        "title": TITLE, "list_footer": LIST_FOOTER, "footer": FOOTER, "auto_switch_title": "Auto Switch", "auto_switch_caption": AUTO_SWITCH_CAPTION,
        "stream_name_label": STREAM_NAME_LABEL,
        "stream_name_help": format!("Up to {} letters, digits or symbols", VbanName::MAX),
        "stream_name_clear": "Remove the stream name",
    })
}

struct Protocol {
    name: String,
    detail: &'static str,
    icon: &'static str,
    reachable_word: &'static str,
    input_source: Option<u8>,
}

fn protocol(row: u8) -> Protocol {
    let (detail, icon, reachable_word, input_source) = match row {
        WIRELESS_SOURCE_AIRPLAY => ("Play from a Mac, iPhone or iPad on this network.", "airplay", "Advertised", Some(INPUT_SOURCE_AIRPLAY)),
        WIRELESS_SOURCE_VBAN => ("Play from Voicemeeter and other VBAN senders.", "vban", "Listening", Some(INPUT_SOURCE_VBAN)),
        _ => ("A network audio input this Console does not know yet.", "wifi", "Reachable", None),
    };
    Protocol { name: name(row), detail, icon, reachable_word, input_source }
}

pub fn input_holds_message(name: &str) -> String {
    format!("{name} is the input source. Choose another source before turning {name} off.")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Available,
    /// The device reports no row, or one that is not built.
    NotBuilt,
    /// Built, but this platform cannot take it as an input.
    NotAnInput,
}

impl Availability {
    pub fn note(self) -> Option<&'static str> {
        match self {
            Availability::Available => None,
            Availability::NotBuilt => Some("Not in this firmware"),
            Availability::NotAnInput => Some("Not available on this device"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub word: &'static str,
    pub tint: Tint,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub index: u8,
    pub availability: Availability,
    /// A write in flight, else the device's in effect.
    pub settings: u8,
    pub caps: u8,
    pub live: u8,
    pub queued: bool,
    /// The input, or about to be: the firmware refuses turning it off.
    pub in_use: bool,
    /// VBAN only, where the device has one.
    pub stream_name: Option<String>,
}

impl Item {
    pub fn is_available(&self) -> bool {
        self.availability == Availability::Available
    }
    pub fn enabled(&self) -> bool {
        self.settings & WIRELESS_ENABLED != 0
    }
    pub fn auto_switch(&self) -> bool {
        self.settings & WIRELESS_AUTO_SWITCH != 0
    }
    pub fn has_auto_switch(&self) -> bool {
        self.is_available() && self.caps & WIRELESS_CAP_AUTO_SWITCH != 0
    }
    pub fn locked(&self) -> bool {
        self.in_use && self.enabled()
    }
    pub fn can_toggle(&self) -> bool {
        self.is_available() && !self.locked()
    }
    fn writable(&self) -> u8 {
        WIRELESS_ENABLED | if self.caps & WIRELESS_CAP_AUTO_SWITCH != 0 { WIRELESS_AUTO_SWITCH } else { 0 }
    }
    /// The name field shows while VBAN is on.
    pub fn shows_stream_name(&self) -> bool {
        self.stream_name.is_some() && self.is_available() && self.enabled()
    }
    /// Auto Switch is on for VBAN but no name is stored, so it never switches.
    pub fn stream_name_missing(&self) -> bool {
        self.shows_stream_name() && self.has_auto_switch() && self.auto_switch() && self.stream_name.as_deref() == Some("")
    }

    /// None while off or unavailable.
    pub fn status(&self) -> Option<Status> {
        if !self.is_available() || !self.enabled() {
            return None;
        }
        let is = |bit: u8| self.live & bit != 0;
        let word = protocol(self.index).reachable_word;
        let st = |word, tint, detail: Option<&str>| Some(Status { word, tint, detail: detail.map(str::to_string) });
        if is(LIVE_SESSION_WAITING) {
            return st("Switching", Tint::Yellow, Some("A stream is waiting for the input"));
        }
        if self.in_use {
            let how = is(LIVE_RETURN_ARMED).then_some("Switched here automatically");
            return if is(LIVE_PLAYING) {
                st("Playing", Tint::Green, how)
            } else {
                st("Waiting", Tint::Yellow, how.or(Some("No audio yet")))
            };
        }
        if is(LIVE_REACHABLE) {
            return st(word, Tint::Green, None);
        }
        if self.auto_switch() {
            return st("Inactive", Tint::Orange, Some("Not reachable on the network now"));
        }
        st("Standby", Tint::Secondary, Some(&format!("{word} only while it is the input")))
    }
}

/// "In use as the input", with what the status adds.
pub fn in_use_text(status: Option<&Status>) -> String {
    match status.and_then(|s| s.detail.as_deref()) {
        None => "In use as the input".into(),
        Some(d) => {
            let mut c = d.chars();
            let first = c.next().map(|f| f.to_lowercase().to_string()).unwrap_or_default();
            format!("In use as the input, {first}{}", c.as_str())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupAutoSwitch {
    On,
    Off,
    Mixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiInputs {
    pub items: Vec<Item>,
}

impl WifiInputs {
    /// The known protocols first, then any other Wi-Fi row the device
    /// reports. `source` is the picker's selection, which leads the device's
    /// live bits after a switch; `vban_name` the stream name to show.
    pub fn new(sources: Option<&Sources>, pending: &[Pending], source: Option<u8>, vban_name: Option<&str>) -> WifiInputs {
        let known = [WIRELESS_SOURCE_AIRPLAY, WIRELESS_SOURCE_VBAN];
        let rows: Vec<&Row> = sources.iter().flat_map(|s| &s.rows).filter(|r| r.index != WIRELESS_SOURCE_BLUETOOTH).collect();
        let others = rows.iter().map(|r| r.index).filter(|i| !known.contains(i));
        let items = known
            .iter()
            .copied()
            .chain(others)
            .map(|index| {
                let row = rows.iter().find(|r| r.index == index);
                let availability = match row {
                    Some(r) if r.is_built() && r.caps & WIRELESS_CAP_INPUT != 0 => Availability::Available,
                    Some(r) if r.is_built() => Availability::NotAnInput,
                    _ => Availability::NotBuilt,
                };
                let ok = availability == Availability::Available;
                let live = row.map_or(0, |r| r.live);
                let wanted = pending.iter().find(|p| p.index == index).map(|p| p.settings);
                let selected = source.is_some() && protocol(index).input_source == source;
                Item {
                    index,
                    availability,
                    settings: if ok { wanted.or(row.map(|r| r.in_effect)).unwrap_or(0) } else { 0 },
                    caps: row.map_or(0, |r| r.caps),
                    live,
                    queued: row.is_some_and(|r| r.queued),
                    in_use: ok && (live & LIVE_IS_INPUT != 0 || selected),
                    stream_name: vban_name.filter(|_| ok && index == WIRELESS_SOURCE_VBAN).map(str::to_string),
                }
            })
            .collect();
        WifiInputs { items }
    }

    /// The section shows only while some Wi-Fi protocol can be an input.
    pub fn is_shown(&self) -> bool {
        self.items.iter().any(Item::is_available)
    }

    pub fn item(&self, index: u8) -> Option<&Item> {
        self.items.iter().find(|i| i.index == index)
    }

    /// Every built protocol with an auto switch, off ones included, so one
    /// turned on later already agrees.
    fn auto_rows(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|i| i.has_auto_switch())
    }

    pub fn group_auto_switch(&self) -> Option<GroupAutoSwitch> {
        let on = self.auto_rows().filter(|i| i.auto_switch()).count();
        match self.auto_rows().count() {
            0 => None,
            n if n == on => Some(GroupAutoSwitch::On),
            _ if on == 0 => Some(GroupAutoSwitch::Off),
            _ => Some(GroupAutoSwitch::Mixed),
        }
    }

    /// The SET that turns one protocol on or off; none while it is locked,
    /// unavailable or already there.
    pub fn enable(&self, index: u8, on: bool) -> Option<(u8, u8)> {
        let i = self.item(index).filter(|i| i.is_available() && i.enabled() != on && (on || !i.locked()))?;
        let bits = i.settings & i.writable();
        Some((index, if on { bits | WIRELESS_ENABLED } else { bits & !WIRELESS_ENABLED }))
    }

    /// The SETs that bring every auto switch row to `on`, skipping rows
    /// already there.
    pub fn set_auto_switch(&self, on: bool) -> Vec<(u8, u8)> {
        self.auto_rows()
            .filter(|i| i.auto_switch() != on)
            .map(|i| {
                let bits = i.settings & i.writable();
                (i.index, if on { bits | WIRELESS_AUTO_SWITCH } else { bits & !WIRELESS_AUTO_SWITCH })
            })
            .collect()
    }

    /// "Applies to AirPlay and VBAN."
    pub fn auto_switch_scope(&self) -> Option<String> {
        let mut names: Vec<String> = self.auto_rows().map(|i| name(i.index)).collect();
        let last = names.pop()?;
        Some(if names.is_empty() { format!("Applies to {last}.") } else { format!("Applies to {} and {last}.", names.join(", ")) })
    }

    /// Which rows disagree: "On for AirPlay, off for VBAN. ..."
    pub fn auto_switch_mixed(&self) -> Option<String> {
        if self.group_auto_switch() != Some(GroupAutoSwitch::Mixed) {
            return None;
        }
        let names = |on: bool| self.auto_rows().filter(|i| i.auto_switch() == on).map(|i| name(i.index)).collect::<Vec<_>>().join(", ");
        Some(format!("On for {}, off for {}. Changing it sets them all.", names(true), names(false)))
    }

    /// `refused`: the first refused write, shown under its own row.
    pub fn to_json(&self, refused: Option<&(u8, String)>, name_error: Option<&str>) -> Value {
        let rows: Vec<Value> = self
            .items
            .iter()
            .filter(|i| i.is_available())
            .chain(self.items.iter().filter(|i| !i.is_available()))
            .map(|i| {
                let p = protocol(i.index);
                let st = i.status();
                json!({
                    "index": i.index, "name": p.name, "detail": p.detail, "icon": p.icon,
                    "available": i.is_available(), "note": i.availability.note(),
                    "on": i.enabled(), "locked": i.locked(), "can_toggle": i.can_toggle(),
                    "lock_help": if i.locked() { input_holds_message(&p.name) } else { String::new() },
                    "pill": st.as_ref().map_or("", |s| s.word),
                    "tint": st.as_ref().map_or("secondary", |s| s.tint.as_str()),
                    "status": if i.locked() { in_use_text(st.as_ref()) }
                              else { st.as_ref().and_then(|s| s.detail.clone()).unwrap_or_default() },
                    "error": refused.filter(|r| r.0 == i.index).map_or("", |r| r.1.as_str()),
                    "shows_stream_name": i.shows_stream_name(),
                    "stream_name": i.stream_name.as_deref().unwrap_or(""),
                    "stream_name_missing": i.stream_name_missing(),
                    "stream_name_note": if i.stream_name_missing() { STREAM_NAME_MISSING } else { STREAM_NAME_NOTE },
                    "stream_name_error": if i.shows_stream_name() { name_error.unwrap_or("") } else { "" },
                })
            })
            .collect();
        let group = self.group_auto_switch();
        json!({
            "shown": self.is_shown(),
            "rows": rows,
            "auto_switch": group.map(|g| match g {
                GroupAutoSwitch::On => "on",
                GroupAutoSwitch::Off => "off",
                GroupAutoSwitch::Mixed => "mixed",
            }),
            "auto_switch_note": self.auto_switch_mixed().or_else(|| self.auto_switch_scope()).unwrap_or_default(),
        })
    }
}

// ── Writes not yet seen in a read ──

/// A row write this Console sent, so a read already in flight cannot flip a
/// switch back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pending {
    pub index: u8,
    pub settings: u8,
    seq: u64,
}

/// What the section shows: the last read, with this Console's unread writes
/// over it. A read started after write `n` (its `seq`) reports n's result.
#[derive(Debug, Default)]
pub struct Section {
    pub sources: Option<Sources>,
    pub vban_name: Option<VbanName>,
    /// The device lacks RADIO.WL_SOURCES (1.1.7 beta 3 and earlier).
    pub needs_update: bool,
    pub bt_live: Option<bluetooth::Live>,
    /// Read since the board was opened.
    pub read: bool,
    pub refused: Option<(u8, String)>,
    pub name_error: Option<String>,
    pending: Vec<Pending>,
    pending_name: Option<(String, u64)>,
    seq: u64,
}

impl Section {
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn begin(&mut self, index: u8, settings: u8) -> u64 {
        self.seq += 1;
        self.pending.retain(|p| p.index != index);
        self.pending.push(Pending { index, settings, seq: self.seq });
        self.seq
    }

    pub fn begin_name(&mut self, name: &str) -> u64 {
        self.seq += 1;
        self.pending_name = Some((name.into(), self.seq));
        self.seq
    }

    /// A refused write shows the device's value again, unless a later write
    /// replaced it.
    pub fn failed(&mut self, seq: u64) {
        self.pending.retain(|p| p.seq != seq);
        self.pending_name.take_if(|n| n.1 == seq);
    }

    /// A read started when `seq` was current has seen every write up to it.
    pub fn reconcile(&mut self, seq: u64) {
        self.pending.retain(|p| p.seq > seq);
        self.pending_name.take_if(|n| n.1 <= seq);
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || self.pending_name.is_some()
    }

    /// A write is still on its way to the device's flash.
    pub fn queued(&self) -> bool {
        self.sources.as_ref().is_some_and(|s| s.rows.iter().any(|r| r.queued)) || self.vban_name.as_ref().is_some_and(|n| n.queued)
    }

    /// The stream name the field shows; None where the device has none.
    pub fn shown_name(&self) -> Option<&str> {
        let n = self.vban_name.as_ref()?;
        Some(self.pending_name.as_ref().map_or(&n.in_effect, |p| &p.0))
    }

    pub fn inputs(&self, source: Option<u8>) -> WifiInputs {
        WifiInputs::new(self.sources.as_ref(), &self.pending, source, self.shown_name())
    }

    /// Everything the Inputs page shows of the radio.
    pub fn to_json(&self, source: Option<u8>) -> Value {
        if !self.read {
            return json!({});
        }
        let row = self.sources.as_ref().and_then(|s| s.bluetooth());
        let mut wifi = self.inputs(source).to_json(self.refused.as_ref(), self.name_error.as_deref());
        let other_queued = self.sources.as_ref().is_some_and(|s| s.rows.iter().any(|r| r.queued && r.index != WIRELESS_SOURCE_BLUETOOTH));
        wifi["saving"] = json!(self.has_pending() || other_queued || self.vban_name.as_ref().is_some_and(|n| n.queued));
        json!({
            "ok": row.is_some(),
            "needs_update": self.needs_update,
            "config": row.map(|r| bluetooth::Config::from_raw(r.in_effect).to_json()),
            "auto_switch_supported": row.is_some_and(|r| r.has_auto_switch()),
            "scan_modes_supported": row.is_some_and(|r| r.has_scan_modes()),
            "queued": row.is_some_and(|r| r.queued),
            "live": self.bt_live.map(|l| l.to_json(row)),
            "wifi": wifi,
        })
    }
}

/// The refusals RADIO.WL_SOURCES documents, in words; None falls back to the
/// generic text.
pub fn refusal_message(status: VcStatus, row: u8, turning_off: bool) -> Option<String> {
    match status {
        VcStatus::VcState if turning_off && row == WIRELESS_SOURCE_BLUETOOTH => Some(bluetooth::INPUT_SOURCE_HOLDS_MESSAGE.into()),
        VcStatus::VcState if turning_off => Some(input_holds_message(&name(row))),
        VcStatus::VcUnsupported => Some(format!("This firmware does not include {}.", name(row))),
        VcStatus::VcValue => Some(format!("This firmware does not accept that {} setting.", name(row))),
        _ => None,
    }
}

pub fn name_refusal_message(status: VcStatus) -> String {
    match status {
        VcStatus::VcUnsupported => "This firmware does not include VBAN.".into(),
        s => Failure::from_status(s).user_message(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::protocol::INPUT_SOURCE_USB;

    const AIRPLAY: u8 = WIRELESS_SOURCE_AIRPLAY;
    const VBAN: u8 = WIRELESS_SOURCE_VBAN;

    /// (in effect, caps, live)
    type R = (u8, u8, u8);
    const NOT_BUILT: R = (0, 0, 0);
    const AIRPLAY_ON: R = (1, 0x0B, 0);

    fn reply(rows: &[R]) -> Vec<u8> {
        let mut b = vec![rows.len() as u8, 4, 0, 0];
        for &(s, caps, live) in rows {
            b.extend([s, s, caps, live]);
        }
        b
    }

    /// Bluetooth on, then the given Wi-Fi rows from index 1.
    fn list(wifi: &[R]) -> Sources {
        Sources::decode(&reply(&[&[(7, 0x0F, 0)], wifi].concat())).unwrap()
    }

    fn inputs(wifi: &[R]) -> WifiInputs {
        WifiInputs::new(Some(&list(wifi)), &[], None, None)
    }

    // ── WirelessSourcesTests ──

    #[test]
    fn shipping_image() {
        let l = Sources::decode(&reply(&[(0x0F, 0x0F, 0x03), NOT_BUILT, NOT_BUILT])).unwrap();
        assert_eq!(l.rows.len(), 3);
        let bt = l.bluetooth().unwrap();
        assert!(bt.auto_switch() && bt.has_auto_switch() && bt.has_scan_modes() && bt.reachable());
        assert!(!l.row(AIRPLAY).unwrap().is_built() && !l.row(VBAN).unwrap().is_built());
        assert!(!l.radio_write_queued);
    }

    #[test]
    fn a_queued_row_shows_in_effect_and_keeps_stored() {
        let l = Sources::decode(&[3, 4, 1, 1, 0x0F, 0x07, 0x0F, 0, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!((l.rows[0].in_effect, l.rows[0].stored, l.rows[0].queued), (0x0F, 0x07, true));
        assert!(l.radio_write_queued && !l.rows[1].queued, "the mask is per row");
        // Another radio setting queued is not a row's write.
        let l = Sources::decode(&[1, 4, 1, 0, 7, 7, 0x0F, 0]).unwrap();
        assert!(l.radio_write_queued && !l.rows[0].queued);
    }

    #[test]
    fn short_replies_keep_whole_rows_only() {
        let full = reply(&[(7, 0x0F, 0), NOT_BUILT, NOT_BUILT]);
        assert!(Sources::decode(&[]).is_none() && Sources::decode(&full[..3]).is_none());
        for (n, rows) in [(4, 0), (7, 0), (8, 1), (15, 2), (16, 3)] {
            assert_eq!(Sources::decode(&full[..n]).unwrap().rows.len(), rows, "{n} bytes");
        }
        assert!(Sources::decode(&[3, 2, 0, 0, 1, 1]).is_none(), "a row size below 4");
    }

    #[test]
    fn extra_and_longer_rows() {
        let mut b = vec![5, 6, 1, 1];
        for r in [[0x0B, 0x0B, 0x0F, 0x24], [0; 4], [0; 4], [0; 4], [1, 1, 1, 0]] {
            b.extend(r);
            b.extend([0xEE, 0xEE]);
        }
        let l = Sources::decode(&b).unwrap();
        assert_eq!((l.rows.len(), l.rows[0].in_effect, l.rows[0].queued), (5, 0x0B, true));
        assert!(l.rows[4].is_built(), "a source this build has no name for still parses");
        assert_eq!(name(4), "Wireless source 4");
    }

    #[test]
    fn refusal_wording() {
        let m = refusal_message;
        assert_eq!(m(VcStatus::VcState, 0, true).as_deref(), Some(bluetooth::INPUT_SOURCE_HOLDS_MESSAGE));
        assert_eq!(m(VcStatus::VcState, AIRPLAY, true).unwrap(), "AirPlay is the input source. Choose another source before turning AirPlay off.");
        assert_eq!(m(VcStatus::VcState, 0, false), None, "generic text");
        assert_eq!(m(VcStatus::VcUnsupported, VBAN, false).unwrap(), "This firmware does not include VBAN.");
        assert_eq!(m(VcStatus::VcValue, AIRPLAY, false).unwrap(), "This firmware does not accept that AirPlay setting.");
        assert_eq!(m(VcStatus::VcBusy, 0, false), None);
    }

    // ── WiFiInputsTests ──

    #[test]
    fn rows_and_availability() {
        let m = inputs(&[AIRPLAY_ON, NOT_BUILT]);
        assert_eq!(m.items.iter().map(|i| i.availability).collect::<Vec<_>>(), [Availability::Available, Availability::NotBuilt]);
        assert!(m.is_shown());
        assert!(!inputs(&[NOT_BUILT, NOT_BUILT]).is_shown());
        let none = WifiInputs::new(None, &[], None, None);
        assert!(!none.is_shown() && none.items.len() == 2);
        // Built without the input capability: listed, never switchable.
        let m = inputs(&[(1, 0x03, 0), NOT_BUILT]);
        let ap = m.item(AIRPLAY).unwrap();
        assert_eq!(ap.availability.note(), Some("Not available on this device"));
        assert!(!ap.can_toggle() && !ap.enabled() && m.enable(AIRPLAY, false).is_none());
        assert!(m.group_auto_switch().is_none() && !m.is_shown());
        // A row the device does not report at all.
        let m = inputs(&[AIRPLAY_ON]);
        assert_eq!(m.item(VBAN).unwrap().availability, Availability::NotBuilt);
        assert!(m.enable(VBAN, true).is_none());
    }

    #[test]
    fn a_row_with_no_name_still_works() {
        let m = inputs(&[AIRPLAY_ON, NOT_BUILT, (8, 0x0B, 0)]);
        assert_eq!(name(m.item(3).unwrap().index), "Wireless source 3");
        assert_eq!(m.enable(3, true), Some((3, 9)));
    }

    #[test]
    fn enabling_keeps_the_auto_switch_bit_where_the_row_has_one() {
        let m = inputs(&[(9, 0x0B, 0), NOT_BUILT]);
        assert_eq!(m.enable(AIRPLAY, false), Some((AIRPLAY, 8)));
        assert_eq!(m.enable(AIRPLAY, true), None, "already on");
        let m = inputs(&[(8, 0x09, 0), NOT_BUILT]);
        assert_eq!(m.enable(AIRPLAY, true), Some((AIRPLAY, 1)), "a bit the row lacks is never sent");
        assert!(m.group_auto_switch().is_none());
    }

    #[test]
    fn the_input_locks_its_switch() {
        let m = inputs(&[(1, 0x0B, 0x05), NOT_BUILT]);
        let ap = m.item(AIRPLAY).unwrap();
        assert!(ap.locked() && !ap.can_toggle() && m.enable(AIRPLAY, false).is_none());
        assert_eq!(ap.status().unwrap().word, "Playing");
        assert_eq!(m.set_auto_switch(true), [(AIRPLAY, 9)], "the enable bit stays on");
        // The picker's choice leads the live bit while the device switches.
        let l = list(&[AIRPLAY_ON, NOT_BUILT]);
        let with = |s| WifiInputs::new(Some(&l), &[], Some(s), None);
        assert!(with(INPUT_SOURCE_AIRPLAY).item(AIRPLAY).unwrap().locked());
        assert_eq!(with(INPUT_SOURCE_AIRPLAY).item(AIRPLAY).unwrap().status().unwrap().word, "Waiting");
        assert!(!with(INPUT_SOURCE_USB).item(AIRPLAY).unwrap().locked());
    }

    #[test]
    fn the_group_auto_switch() {
        assert_eq!(inputs(&[(9, 0x0B, 0), NOT_BUILT]).group_auto_switch(), Some(GroupAutoSwitch::On));
        assert_eq!(inputs(&[AIRPLAY_ON, NOT_BUILT]).set_auto_switch(true), [(AIRPLAY, 9)], "unbuilt rows are skipped");
        let m = inputs(&[(9, 0x0B, 0), (1, 0x0B, 0)]);
        assert_eq!(m.group_auto_switch(), Some(GroupAutoSwitch::Mixed));
        assert_eq!((m.set_auto_switch(true), m.set_auto_switch(false)), (vec![(VBAN, 9)], vec![(AIRPLAY, 1)]));
        assert_eq!(m.auto_switch_mixed().unwrap(), "On for AirPlay, off for VBAN. Changing it sets them all.");
        // A protocol that is off still takes the group setting.
        let m = inputs(&[AIRPLAY_ON, (0, 0x0B, 0)]);
        assert_eq!(m.group_auto_switch(), Some(GroupAutoSwitch::Off));
        assert_eq!(m.set_auto_switch(true), [(AIRPLAY, 9), (VBAN, 8)], "VBAN stays off");
        assert_eq!(m.auto_switch_scope().unwrap(), "Applies to AirPlay and VBAN.");
    }

    #[test]
    fn a_pending_value_shows_until_a_later_read() {
        let mut s = Section { sources: Some(list(&[AIRPLAY_ON, NOT_BUILT])), read: true, ..Default::default() };
        let read0 = s.seq();
        let a = s.begin(AIRPLAY, 9);
        s.reconcile(read0);
        assert!(s.inputs(None).item(AIRPLAY).unwrap().auto_switch(), "the older read cannot flip it back");
        let b = s.begin(VBAN, 1);
        assert!(s.inputs(None).item(VBAN).unwrap().status().is_none(), "an unbuilt row never looks on");
        s.reconcile(a);
        assert_eq!(s.pending.iter().map(|p| p.index).collect::<Vec<_>>(), [VBAN]);
        s.reconcile(b);
        assert!(!s.has_pending());
        // A refusal drops only its own write.
        let first = s.begin(AIRPLAY, 0);
        let second = s.begin(AIRPLAY, 1);
        s.failed(first);
        assert!(s.has_pending(), "a later write survives an earlier refusal");
        s.failed(second);
        assert!(!s.has_pending());
    }

    #[test]
    fn a_pending_stream_name_reconciles() {
        let mut s = Section {
            vban_name: VbanName::decode(&name_reply("Old", "Old", false)),
            ..Default::default()
        };
        let first = s.begin_name("A");
        let second = s.begin_name("B");
        s.failed(first);
        assert_eq!(s.shown_name(), Some("B"), "a stale failure leaves the later write");
        s.reconcile(first);
        assert_eq!(s.shown_name(), Some("B"));
        s.reconcile(second);
        assert_eq!(s.shown_name(), Some("Old"));
    }

    #[test]
    fn status_words() {
        let status = |settings, live| inputs(&[(settings, 0x0B, live), NOT_BUILT]).item(AIRPLAY).unwrap().status();
        assert_eq!(status(8, 0), None, "off shows no status");
        assert_eq!(status(9, 2).unwrap().word, "Advertised");
        assert_eq!(status(9, 0).unwrap().tint, Tint::Orange, "auto switch on yet not advertised");
        let standby = status(1, 0).unwrap();
        assert_eq!((standby.word, standby.tint, standby.detail.as_deref()), ("Standby", Tint::Secondary, Some("Advertised only while it is the input")));
        assert_eq!(status(9, 0x0D).unwrap().detail.as_deref(), Some("Switched here automatically"));
        assert_eq!(status(9, 0x12).unwrap().word, "Switching");
        assert_eq!(in_use_text(status(9, 0x0D).as_ref()), "In use as the input, switched here automatically");
        assert_eq!(in_use_text(status(1, 5).as_ref()), "In use as the input");
        let vban = inputs(&[NOT_BUILT, (9, 0x0B, 2)]);
        assert_eq!(vban.item(VBAN).unwrap().status().unwrap().word, "Listening");
    }

    // ── VbanInputTests ──

    pub(crate) fn name_reply(in_effect: &str, stored: &str, queued: bool) -> Vec<u8> {
        let mut b = vec![0u8; 34];
        b[0] = queued as u8;
        b[2..2 + in_effect.len()].copy_from_slice(in_effect.as_bytes());
        b[18..18 + stored.len()].copy_from_slice(stored.as_bytes());
        b
    }

    #[test]
    fn the_stream_name() {
        let n = VbanName::decode(&name_reply("Stream1", "Old", true)).unwrap();
        assert_eq!((n.in_effect.as_str(), n.stored.as_str(), n.queued), ("Stream1", "Old", true));
        assert_eq!(VbanName::decode(&name_reply("ABCDEFGHIJKLMNOP", "", false)).unwrap().in_effect.len(), 16, "no NUL");
        assert!(VbanName::decode(&[0; 33]).is_none());
        assert_eq!(VbanName::text(&[0x41, 0xFF, 0x42, 0, 0x43]), "A?B");
        assert_eq!(VbanName::sanitize("St\u{fc}dio\u{7}\u{e9} 1"), "Stdio 1");
        assert_eq!(VbanName::payload(""), [0], "a leading NUL stores the empty name");
        assert_eq!(VbanName::payload("ABCDEFGHIJKLMNOPQRS").len(), 16);
    }

    #[test]
    fn the_stream_name_shows_only_while_vban_is_on() {
        let with = |vban: R, n| {
            let m = WifiInputs::new(Some(&list(&[(9, 0x0B, 0), vban])), &[], None, Some(n));
            assert!(m.item(AIRPLAY).unwrap().stream_name.is_none(), "never on another row");
            let v = m.item(VBAN).unwrap().clone();
            (v.shows_stream_name(), v.stream_name_missing())
        };
        assert_eq!(with((9, 0x0B, 0), ""), (true, true));
        assert_eq!(with((9, 0x0B, 0), "Bench1"), (true, false));
        assert_eq!(with((1, 0x0B, 0), ""), (true, false), "no auto switch, nothing missing");
        assert_eq!(with((8, 0x0B, 0), ""), (false, false), "VBAN off: the field is hidden");
        assert_eq!(with(NOT_BUILT, "x"), (false, false));
    }

    #[test]
    fn lengths_match_the_registry() {
        use crate::registry::{vc, GetLen};
        assert_eq!(vc::RADIO::VBAN_NAME.get_len, GetLen::Fixed(VbanName::LEN as u16));
        assert!(matches!(vc::RADIO::WL_SOURCES.get_len, GetLen::Fixed(n) if n <= REPLY_LEN));
    }

    #[test]
    fn the_page_says_so_when_the_firmware_is_too_old() {
        assert_eq!(Section::default().to_json(None), json!({}), "nothing before a read");
        let v = Section { read: true, needs_update: true, ..Default::default() }.to_json(None);
        assert_eq!((v["ok"].as_bool(), v["needs_update"].as_bool(), v["wifi"]["shown"].as_bool()), (Some(false), Some(true), Some(false)));
    }
}
