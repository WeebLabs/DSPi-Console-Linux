//! Channel links (LINK page): the device makes linked channels share chosen
//! settings, so a write to one member moves the rest. These are the
//! firmware's rules (channel_links.c, channel_links_apply.c), mirrored so the
//! state shows the result of a write at once, and the table's own writes.

use std::time::{Duration, Instant};

use crate::protocol::*;
use crate::registry::vc;
use crate::state::DspState;
use crate::transport::{DeviceError, Result};
use crate::types::*;
use crate::DspiCore;

/// Every PEQ band of the device, the two the app does not show included.
pub const LINK_ALL_BANDS: u16 = 0x0FFF;
const SHOWN_BANDS: u16 = (1 << BANDS_PER_CHANNEL) - 1;

/// What the firmware keeps gains inside while a link keeps differences.
const LINK_GAIN_MIN_DB: f32 = -60.0;
const LINK_TRIM_MAX_DB: f32 = 24.0;
const LINK_GAIN_MAX_DB: f32 = 12.0;

/// A drag mark without a commit ends by itself (macOS `noteLinkDrag`).
const DRAG_MARK: Duration = Duration::from_secs(5);
/// Partner changes the device still announces after a local write wait this
/// long, so an older step never shows after a newer one.
const SETTLE: Duration = Duration::from_millis(150);

pub type LinkTable = [ChannelLink; MAX_CHANNEL_LINKS];

/// Why the device would refuse a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkCheck {
    Ok,
    BadValue,
    /// Another link already holds one of these settings on one of these channels.
    Taken,
}

impl ChannelLink {
    pub fn is_active(&self) -> bool {
        self.channels != 0
    }

    pub fn has(&self, ch: u8) -> bool {
        ch < 16 && self.channels & (1 << ch) != 0
    }

    /// Settings every member holds the same value of.
    pub fn identical(&self) -> u8 {
        self.settings & !self.keep
    }

    pub fn shares(&self, setting: u8, band: u8) -> bool {
        self.settings & setting != 0 && (setting != LINK_S_EQ || self.eq_bands & (1 << band) != 0)
    }

    pub fn members(&self) -> impl Iterator<Item = u8> {
        let mask = self.channels;
        (0..16u8).filter(move |c| mask & (1 << c) != 0)
    }

    pub fn name_str(&self) -> String {
        let end = self.name.iter().position(|&b| b == 0).unwrap_or(LINK_NAME_LEN);
        String::from_utf8_lossy(&self.name[..end]).into_owned()
    }

    /// Cut to 15 bytes on a character boundary.
    pub fn set_name(&mut self, name: &str) {
        let mut len = name.len().min(LINK_NAME_LEN - 1);
        while !name.is_char_boundary(len) {
            len -= 1;
        }
        self.name = [0; LINK_NAME_LEN];
        self.name[..len].copy_from_slice(&name.as_bytes()[..len]);
    }

    /// One shown band on or off. The two bands the app does not show are
    /// linked only while all the others are.
    pub fn set_band(&mut self, band: u8, on: bool) {
        if on {
            self.eq_bands |= 1 << band;
        } else {
            self.eq_bands &= !(1 << band);
        }
        self.eq_bands = if self.eq_bands & SHOWN_BANDS == SHOWN_BANDS { LINK_ALL_BANDS } else { self.eq_bands & SHOWN_BANDS };
        if self.eq_bands == 0 {
            self.settings &= !LINK_S_EQ;
        } else {
            self.settings |= LINK_S_EQ;
        }
    }

    /// Drops what a record may not carry, and empties one that shares nothing.
    pub fn tidy(&mut self) {
        if self.settings & LINK_S_EQ == 0 {
            self.eq_bands = 0;
        }
        if self.eq_bands == 0 {
            self.settings &= !LINK_S_EQ;
        }
        self.keep &= self.settings & LINK_S_KEEPABLE;
        self.reserved = 0;
        if self.settings == 0 || self.channels.count_ones() < 2 {
            *self = ChannelLink::default();
        }
    }
}

/// `links_check()`: `l` as entry `idx` against the rest of the table.
pub fn check(table: &LinkTable, idx: usize, l: &ChannelLink, inputs: u8, channels: u8) -> LinkCheck {
    if l.channels == 0 {
        return LinkCheck::Ok;
    }
    let in_mask = ((1u32 << inputs) - 1) as u16;
    let all_mask = ((1u32 << channels) - 1) as u16;
    let (is_in, is_out) = (l.channels & in_mask != 0, l.channels & !in_mask != 0);
    if l.channels & !all_mask != 0 || is_in == is_out || l.channels.count_ones() < 2 {
        return LinkCheck::BadValue;
    }
    if l.settings == 0 || l.settings & !(if is_in { LINK_S_INPUTS } else { LINK_S_OUTPUTS }) != 0 {
        return LinkCheck::BadValue;
    }
    if l.keep & !(l.settings & LINK_S_KEEPABLE) != 0 {
        return LinkCheck::BadValue;
    }
    if l.eq_bands & !LINK_ALL_BANDS != 0 || (l.settings & LINK_S_EQ != 0) != (l.eq_bands != 0) || l.reserved != 0 {
        return LinkCheck::BadValue;
    }
    for (i, o) in table.iter().enumerate() {
        if i != idx
            && o.channels & l.channels != 0
            && (o.settings & l.settings & !LINK_S_EQ != 0 || o.eq_bands & l.eq_bands != 0)
        {
            return LinkCheck::Taken;
        }
    }
    LinkCheck::Ok
}

/// `links_load()`: entries that fail the check are dropped; the first claim wins.
pub fn load(src: &[ChannelLink], inputs: u8, channels: u8) -> LinkTable {
    let mut table = LinkTable::default();
    for (i, l) in src.iter().enumerate().take(MAX_CHANNEL_LINKS) {
        if l.channels != 0 && check(&table, i, l, inputs, channels) == LinkCheck::Ok {
            table[i] = *l;
            table[i].name[LINK_NAME_LEN - 1] = 0;
        }
    }
    table
}

/// The link that shares `setting` on `ch`.
pub fn link_for(table: &LinkTable, ch: u8, setting: u8, band: u8) -> Option<&ChannelLink> {
    table.iter().find(|l| l.has(ch) && l.shares(setting, band))
}

/// `links_members()`: channels that share `setting` with `ch`, itself included.
pub fn members(table: &LinkTable, ch: u8, setting: u8, band: u8) -> u16 {
    link_for(table, ch, setting, band).map_or(1 << ch, |l| l.channels)
}

/// Every channel linked with `ch` in any way, without itself.
pub fn partners(table: &LinkTable, ch: u8) -> u16 {
    table.iter().filter(|l| l.has(ch)).fold(0, |m, l| m | l.channels) & !(1u16 << ch)
}

/// `links_resolve()`: where a write of `v` to `ch` puts every member. A link
/// that keeps differences stops when its first moving member reaches a limit.
pub fn resolve(table: &LinkTable, ch: u8, setting: u8, v: f32, lo: f32, hi: f32, vals: &mut [f32; MAX_CHANNELS]) -> u16 {
    let Some(link) = link_for(table, ch, setting, 0) else {
        vals[ch as usize] = v;
        return 1 << ch;
    };
    if link.keep & setting == 0 {
        for c in link.members() {
            vals[c as usize] = v;
        }
        return link.channels;
    }
    let asked = v - vals[ch as usize];
    let mut d = asked;
    for c in link.members() {
        // A member stored beyond a limit may come back but goes no further out.
        d = d.min((hi - vals[c as usize]).max(0.0));
        d = d.max((lo - vals[c as usize]).min(0.0));
    }
    let whole = d == asked;
    for c in link.members() {
        vals[c as usize] = if c == ch && whole { v } else { vals[c as usize] + d };
    }
    link.channels
}

/// What `link`, stored at `index`, would take from the others: the settings,
/// and the entries that hold them.
pub fn conflicts(table: &LinkTable, link: &ChannelLink, index: Option<usize>) -> (u8, Vec<usize>) {
    let (mut settings, mut owners) = (0, Vec::new());
    for (i, o) in table.iter().enumerate() {
        if Some(i) == index || o.channels & link.channels == 0 {
            continue;
        }
        let mut shared = o.settings & link.settings & !LINK_S_EQ;
        if o.eq_bands & link.eq_bands != 0 {
            shared |= LINK_S_EQ;
        }
        if shared != 0 {
            owners.push(i);
        }
        settings |= shared;
    }
    (settings, owners)
}

/// What the user has to decide before an edited link is stored.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinkQuestion {
    /// `LINK_ASK_*`.
    pub kind: u8,
    /// The `LINK_S_*` settings it is about.
    pub settings: u8,
    /// The entries that hold `settings` now (bit i = link i).
    pub owners: u16,
}
pub const LINK_ASK_NOTHING: u8 = 0;
/// Other links hold settings this one would take.
pub const LINK_ASK_MOVE: u8 = 1;
/// Settings to be held alike differ: which channel do they follow?
pub const LINK_ASK_MATCH: u8 = 2;
/// It would end the link: fewer than two channels, or nothing shared.
pub const LINK_ASK_REMOVE_CHANNELS: u8 = 3;
pub const LINK_ASK_REMOVE_SETTINGS: u8 = 4;

fn owner_bits(owners: &[usize]) -> u16 {
    owners.iter().fold(0, |m, &i| m | 1 << i)
}

/// The link of `ch` that a change of `band` applies to: the one sharing it,
/// or for `linking` the first that shares any EQ.
fn band_link(table: &LinkTable, ch: u8, band: u8, linking: bool) -> Option<usize> {
    table.iter().position(|l| l.has(ch) && if linking { l.settings & LINK_S_EQ != 0 } else { l.shares(LINK_S_EQ, band) })
}

/// Whether the links of `ch` share `band`: None when none of them has an EQ
/// to offer.
pub fn band_state(table: &LinkTable, ch: u8, band: u8) -> Option<bool> {
    if band_link(table, ch, band, false).is_some() {
        return Some(true);
    }
    band_link(table, ch, band, true).map(|_| false)
}

/// The table with `link` stored at `index` and what it claims taken off the others.
pub fn placing(table: &LinkTable, mut link: ChannelLink, index: usize) -> LinkTable {
    let mut out = *table;
    link.tidy();
    for i in conflicts(table, &link, Some(index)).1 {
        out[i].settings &= !(link.settings & !LINK_S_EQ);
        out[i].eq_bands &= !link.eq_bands;
        out[i].tidy();
    }
    out[index] = link;
    out
}

/// A new link's settings: the usual ones no other link holds on these channels.
pub fn starting(table: &LinkTable, channels: u16, input: bool) -> ChannelLink {
    let mut link = ChannelLink {
        channels,
        settings: if input { LINK_S_INPUTS } else { LINK_S_EQ | LINK_S_XOVER | LINK_S_GAIN | LINK_S_MUTE },
        keep: LINK_S_GAIN,
        eq_bands: LINK_ALL_BANDS,
        ..Default::default()
    };
    let taken = conflicts(table, &link, None).0;
    if taken != link.settings {
        link.settings &= !taken;
        if taken & LINK_S_EQ != 0 {
            link.eq_bands = 0;
        }
        link.keep &= link.settings;
    }
    link
}

/// The records to send, in an order the device accepts: whatever gives
/// settings up goes first. Records that trade settings are cleared before
/// either claims (macOS `linkWrites`).
pub fn writes(old: &LinkTable, new: &LinkTable) -> Vec<(usize, ChannelLink)> {
    let gives = |i: usize| {
        !new[i].is_active()
            || (new[i].channels & !old[i].channels == 0
                && new[i].settings & !old[i].settings == 0
                && new[i].eq_bands & !old[i].eq_bands == 0)
    };
    let changed: Vec<usize> = (0..MAX_CHANNEL_LINKS).filter(|&i| new[i] != old[i]).collect();
    let (giving, claiming): (Vec<usize>, Vec<usize>) = changed.into_iter().partition(|&i| gives(i));
    let mut out = Vec::new();
    if claiming.len() > 1 {
        out.extend(claiming.iter().filter(|&&i| old[i].is_active()).map(|&i| (i, ChannelLink::default())));
    }
    out.extend(giving.into_iter().chain(claiming).map(|i| (i, new[i])));
    out
}

/// The table an app-side input pair mask of an older Console turns into. A
/// pair that has drifted apart stays unlinked, so nothing the user hears
/// changes (macOS `adopting(pairs:)`).
pub fn adopting(pairs: u8, table: &LinkTable, inputs: u8, matches: impl Fn(&ChannelLink) -> bool) -> LinkTable {
    let mut out = *table;
    for pair in 0..inputs / 2 {
        let channels = 0b11u16 << (2 * pair);
        if pairs & (1 << pair) == 0 {
            if let Some(i) = out.iter().position(|l| l.channels == channels && l.name[0] == 0) {
                out[i] = ChannelLink::default();
            }
        } else if partners(&out, 2 * pair) == 0 && partners(&out, 2 * pair + 1) == 0 {
            if let Some(free) = out.iter().position(|l| !l.is_active()) {
                let link = starting(&out, channels, true);
                if matches(&link) {
                    out[free] = link;
                }
            }
        }
    }
    out
}

/// Input pair `p` counts as linked in an older app's terms when the EQ link of
/// its first channel is exactly the pair.
pub fn input_pair_mask(table: &LinkTable, inputs: u8) -> u8 {
    (0..inputs / 2).fold(0, |m, p| {
        let on = link_for(table, 2 * p, LINK_S_EQ, 0).is_some_and(|l| l.channels == 0b11 << (2 * p));
        m | (on as u8) << p
    })
}

/// Trims, output gains, mutes, delays and filter bands: what a link moves.
pub fn is_linkable(off: usize) -> bool {
    (OFF_PREAMP..OFF_PREAMP + MAX_INPUTS * 4).contains(&off)
        || (OFF_OUTPUTS..OFF_OUTPUTS + MAX_OUTPUTS * 12).contains(&off)
        || (OFF_DELAYS..OFF_DELAYS + MAX_CHANNELS * 4).contains(&off)
        || (OFF_EQ..OFF_CHANNEL_NAMES).contains(&off)
}

/// Two bands the user would call the same: one that is off matches any other
/// that is off.
pub(crate) fn bands_agree(a: &FilterParams, b: &FilterParams) -> bool {
    if a.filter_type == FILTER_FLAT && b.filter_type == FILTER_FLAT {
        return true;
    }
    a.filter_type == b.filter_type
        && a.bypass == b.bypass
        && a.freq == b.freq
        && a.q == b.q
        && a.gain == b.gain
        && (a.filter_type != FILTER_LINKWITZ_TRANSFORM || a.qp == b.qp)
}

/// Partner changes held back while a local edit runs, so a drag neither
/// repaints the app per step nor lets an older step overwrite a newer one.
#[derive(Default)]
pub struct LinkHold {
    dragging: Option<Instant>,
    last_write: Option<Instant>,
    /// The newest value of each offset.
    held: Vec<(usize, Vec<u8>)>,
}

impl LinkHold {
    pub(crate) fn active(&self) -> bool {
        self.dragging.is_some_and(|t| t.elapsed() < DRAG_MARK) || self.last_write.is_some_and(|t| t.elapsed() < SETTLE)
    }

    pub(crate) fn note_write(&mut self) {
        self.last_write = Some(Instant::now());
        if self.dragging.is_some() {
            self.dragging = self.last_write;
        }
    }

    pub(crate) fn hold(&mut self, off: usize, value: &[u8]) {
        match self.held.iter_mut().find(|(o, v)| *o == off && v.len() == value.len()) {
            Some((_, v)) => v.copy_from_slice(value),
            None => self.held.push((off, value.to_vec())),
        }
    }

    /// Our own write of these bytes came after what is held: it stands.
    pub(crate) fn supersede(&mut self, off: usize, size: usize) {
        self.held.retain(|(o, v)| !(off <= *o && o + v.len() <= off + size));
    }

    pub(crate) fn is_holding(&self) -> bool {
        !self.held.is_empty()
    }

    /// What was held, once the edit is over.
    pub(crate) fn release(&mut self) -> Vec<(usize, Vec<u8>)> {
        if self.held.is_empty() || self.active() { Vec::new() } else { std::mem::take(&mut self.held) }
    }

    /// A full read is newer than anything held.
    pub(crate) fn clear(&mut self) {
        self.held.clear();
    }
}

impl DspState {
    /// The trim or output gain of wire channel `ch`.
    pub fn link_gain(&self, ch: u8) -> f32 {
        match self.output_of_channel(ch) {
            Some(o) => self.output_gain_db[o as usize],
            None => self.input_preamp_db.get(ch as usize).copied().unwrap_or(0.0),
        }
    }

    fn put_link_gain(&mut self, ch: u8, db: f32) {
        match self.output_of_channel(ch) {
            Some(o) => self.output_gain_db[o as usize] = db,
            None => self.input_preamp_db[ch as usize] = db,
        }
    }

    fn put_link_delay(&mut self, ch: u8, ms: f32) {
        if let Some(o) = self.output_of_channel(ch) {
            self.output_delay_ms[o as usize] = ms;
            self.channel_delays[ch as usize] = ms;
        }
    }

    /// The settings a link should hold identical but does not, as a loaded
    /// preset can leave it (macOS `linkMismatch`).
    pub fn link_mismatch(&self, link: &ChannelLink) -> u8 {
        let mut it = link.members().filter(|&c| (c as usize) < MAX_CHANNELS);
        let Some(a) = it.next() else { return 0 };
        let mut out = 0;
        for c in it {
            let (x, y) = (a as usize, c as usize);
            let differs = |b: usize| link.shares(LINK_S_EQ, b as u8) && !bands_agree(&self.filters[x][b], &self.filters[y][b]);
            if (0..BANDS_PER_CHANNEL).any(differs) {
                out |= LINK_S_EQ;
            }
            if link.settings & LINK_S_XOVER != 0 && (0..MAX_XOVER_BANDS).any(|b| !bands_agree(&self.xover[x][b], &self.xover[y][b])) {
                out |= LINK_S_XOVER;
            }
            if link.identical() & LINK_S_GAIN != 0 && (self.link_gain(a) - self.link_gain(c)).abs() > 0.05 {
                out |= LINK_S_GAIN;
            }
            if let (Some(p), Some(q)) = (self.output_of_channel(a), self.output_of_channel(c)) {
                let (p, q) = (p as usize, q as usize);
                if link.settings & LINK_S_MUTE != 0 && self.output_muted[p] != self.output_muted[q] {
                    out |= LINK_S_MUTE;
                }
                if link.identical() & LINK_S_DELAY != 0 && (self.output_delay_ms[p] - self.output_delay_ms[q]).abs() > 0.005 {
                    out |= LINK_S_DELAY;
                }
            }
        }
        out
    }

    /// What storing `link` as entry `index` has to ask first (macOS
    /// ChannelLinkPanel). `moving`: taking settings from other links has been
    /// agreed to. An edit that adds nothing to hold alike never asks for a match.
    pub fn link_question(&self, link: &ChannelLink, index: usize, moving: bool) -> LinkQuestion {
        let mut next = *link;
        next.tidy();
        if !next.is_active() {
            let kind = if link.channels.count_ones() < 2 { LINK_ASK_REMOVE_CHANNELS } else { LINK_ASK_REMOVE_SETTINGS };
            return LinkQuestion { kind, ..Default::default() };
        }
        let (settings, owners) = conflicts(&self.links, &next, Some(index));
        if !moving && !owners.is_empty() {
            return LinkQuestion { kind: LINK_ASK_MOVE, settings, owners: owner_bits(&owners) };
        }
        let old = self.links[index];
        let grows = next.channels & !old.channels != 0
            || next.identical() & !old.identical() != 0
            || next.eq_bands & !old.eq_bands != 0;
        let settings = if grows { self.link_mismatch(&next) } else { 0 };
        LinkQuestion { kind: if settings != 0 { LINK_ASK_MATCH } else { LINK_ASK_NOTHING }, settings, owners: 0 }
    }

    /// The table with `band` linked or not on `ch`, the entry that changes,
    /// and what has to be asked: `LINK_ASK_MATCH` when the members' bands
    /// differ, `owners` the links the band would leave. The settings are those
    /// a match then copies: everything the link holds alike, not only this band.
    pub fn band_linked(&self, ch: u8, band: u8, linked: bool) -> Option<(LinkTable, usize, LinkQuestion)> {
        let i = band_link(&self.links, ch, band, linked)?;
        let mut link = self.links[i];
        link.set_band(band, linked);
        let table = placing(&self.links, link, i);
        if !linked {
            return Some((table, i, LinkQuestion::default()));
        }
        let differs = link.members().filter(|&c| (c as usize) < MAX_CHANNELS)
            .any(|c| !bands_agree(&self.filters[ch as usize][band as usize], &self.filters[c as usize][band as usize]));
        let owners = conflicts(&self.links, &link, Some(i)).1;
        let question = LinkQuestion {
            kind: if differs { LINK_ASK_MATCH } else if !owners.is_empty() { LINK_ASK_MOVE } else { LINK_ASK_NOTHING },
            settings: if differs { self.link_mismatch(&self.links[i]) | LINK_S_EQ } else { LINK_S_EQ },
            owners: owner_bits(&owners),
        };
        Some((table, i, question))
    }
}

impl DspiCore {
    // ── What a write to a linked channel does to the state ──────────

    /// The channels a write to `ch` moves; notes the write when others move.
    fn linked_write(&mut self, ch: u8, setting: u8, band: u8) -> Vec<usize> {
        let mask = members(&self.state.links, ch, setting, band);
        if mask != 1 << ch {
            self.link_hold.note_write();
        }
        (0..(self.state.num_channels as usize).min(MAX_CHANNELS)).filter(|c| mask & (1 << c) != 0).collect()
    }

    pub(crate) fn store_band(&mut self, ch: u8, band: u8, p: FilterParams) {
        self.state.filters[ch as usize][band as usize] = p;
        for c in self.linked_write(ch, LINK_S_EQ, band) {
            self.state.filters[c][band as usize] = p;
        }
    }

    pub(crate) fn store_xover(&mut self, ch: u8, xband: u8, p: FilterParams) {
        self.state.xover[ch as usize][xband as usize] = p;
        for c in self.linked_write(ch, LINK_S_XOVER, 0) {
            self.state.xover[c][xband as usize] = p;
        }
    }

    pub(crate) fn store_gain(&mut self, ch: u8, db: f32) {
        if ch as usize >= MAX_CHANNELS {
            return;
        }
        self.linked_write(ch, LINK_S_GAIN, 0);
        let mut vals = [0.0; MAX_CHANNELS];
        for c in 0..self.state.num_channels.min(MAX_CHANNELS as u8) {
            vals[c as usize] = self.state.link_gain(c);
        }
        let hi = if self.state.output_of_channel(ch).is_some() { LINK_GAIN_MAX_DB } else { LINK_TRIM_MAX_DB };
        let mask = resolve(&self.state.links, ch, LINK_S_GAIN, db, LINK_GAIN_MIN_DB, hi, &mut vals);
        for c in (0..MAX_CHANNELS as u8).filter(|c| mask & (1 << c) != 0) {
            self.state.put_link_gain(c, vals[c as usize]);
        }
    }

    pub(crate) fn store_output_gain(&mut self, output: u8, db: f32) {
        let ch = self.state.output_channel(output);
        if self.state.output_of_channel(ch).is_some() {
            self.store_gain(ch, db);
        } else {
            self.state.output_gain_db[output as usize] = db;
        }
    }

    pub(crate) fn store_mute(&mut self, output: u8, muted: bool) {
        self.state.output_muted[output as usize] = muted;
        let ch = self.state.output_channel(output);
        if ch as usize >= MAX_CHANNELS {
            return;
        }
        for c in self.linked_write(ch, LINK_S_MUTE, 0) {
            if let Some(o) = self.state.output_of_channel(c as u8) {
                self.state.output_muted[o as usize] = muted;
            }
        }
    }

    pub(crate) fn store_output_delay(&mut self, output: u8, ms: f32) {
        let ch = self.state.output_channel(output);
        if ch as usize >= MAX_CHANNELS {
            self.state.output_delay_ms[output as usize] = ms;
            return;
        }
        self.linked_write(ch, LINK_S_DELAY, 0);
        let hi = self.max_delay_ms();
        let mut vals = [0.0; MAX_CHANNELS];
        for o in 0..self.state.num_output_channels.min(MAX_OUTPUTS as u8) {
            let c = self.state.output_channel(o) as usize;
            if c < MAX_CHANNELS {
                vals[c] = self.state.output_delay_ms[o as usize];
            }
        }
        let mask = resolve(&self.state.links, ch, LINK_S_DELAY, ms, 0.0, hi, &mut vals);
        for c in (0..MAX_CHANNELS as u8).filter(|c| mask & (1 << c) != 0) {
            self.state.put_link_delay(c, vals[c as usize]);
        }
    }

    // ── Drags ───────────────────────────────────────────────────────

    /// A slider or graph drag began (`true`) or was committed. While it runs,
    /// partner values the device announces are held; without a write for 5 s
    /// the mark ends by itself.
    pub fn note_link_drag(&mut self, active: bool) {
        self.link_hold.dragging = active.then(Instant::now);
    }

    // ── One channel out of step (LINK.CHANNEL_GAIN, CHANNEL_DELAY) ──

    /// The trim or gain of wire channel `ch` alone: it leaves the others of
    /// its link behind, which sets a new difference. Not possible where the
    /// link holds the gain identical.
    pub fn set_channel_gain_alone(&mut self, ch: u8, db: f32) -> Result<()> {
        if ch >= self.state.num_channels || ch as usize >= MAX_CHANNELS || !db.is_finite() {
            return Err(DeviceError::InvalidArgument);
        }
        if link_for(&self.state.links, ch, LINK_S_GAIN, 0).is_some_and(|l| l.keep & LINK_S_GAIN == 0) {
            return Err(DeviceError::InvalidArgument);
        }
        let db = match self.state.output_of_channel(ch) {
            Some(_) => db,
            None => {
                let (lo, hi) = self.state.preamp_range();
                db.clamp(lo, hi)
            }
        };
        let val = crate::dsp_math::quantize_gain(db);
        self.state.put_link_gain(ch, val);
        self.send(&vc::LINK::CHANNEL_GAIN, ch as u16, &val.to_le_bytes())
    }

    /// The delay of one output alone; as `set_channel_gain_alone`.
    pub fn set_output_delay_alone(&mut self, output: u8, ms: f32) -> Result<()> {
        let ch = self.state.output_channel(output);
        if output >= self.state.num_output_channels || ch as usize >= MAX_CHANNELS || !ms.is_finite() {
            return Err(DeviceError::InvalidArgument);
        }
        if link_for(&self.state.links, ch, LINK_S_DELAY, 0).is_some_and(|l| l.keep & LINK_S_DELAY == 0) {
            return Err(DeviceError::InvalidArgument);
        }
        let val = crate::dsp_math::quantize_delay(ms).clamp(0.0, self.max_delay_ms());
        self.state.put_link_delay(ch, val);
        self.send(&vc::LINK::CHANNEL_DELAY, output as u16, &val.to_le_bytes())
    }

    // ── The table ───────────────────────────────────────────────────

    /// Store a whole table on the device, freeing settings before anything
    /// claims them. `matching` (link, channel) then copies that channel's
    /// shared settings to the rest of the link (LINK.MATCH). On a refusal the
    /// device is read again, so the state shows what it holds.
    pub fn set_channel_links(&mut self, table: &LinkTable, matching: Option<(u8, u8)>) -> Result<()> {
        let (inputs, channels) = (self.state.num_input_channels, self.state.num_channels);
        let mut table = *table;
        for l in table.iter_mut() {
            l.tidy();
        }
        let valid = (0..MAX_CHANNEL_LINKS).all(|i| check(&table, i, &table[i], inputs, channels) == LinkCheck::Ok);
        if !valid || matching.is_some_and(|(i, from)| i as usize >= MAX_CHANNEL_LINKS || !table[i as usize].has(from)) {
            return Err(DeviceError::InvalidArgument);
        }
        let dev = self.dev()?;
        let records = writes(&self.state.links, &table);
        // Bands still on their way belong to the links as they were.
        self.flush_band_writes();
        let mut sent = records.iter().try_for_each(|(i, l)| dev.send_ok(&vc::LINK::ENTRY, *i as u16, &l.record()));
        if sent.is_ok() {
            self.state.links = table;
            if let Some((i, from)) = matching {
                self.copy_linked_settings(&table[i as usize], from);
                sent = dev.send_ok(&vc::LINK::MATCH, i as u16, &[from]);
            }
        }
        if sent.is_err() {
            let _ = self.refresh_params();
        }
        sent
    }

    /// What LINK.MATCH does on the device, shown at once.
    fn copy_linked_settings(&mut self, link: &ChannelLink, from: u8) {
        self.link_hold.note_write();
        let s = &mut self.state;
        let src = from as usize;
        let gain = s.link_gain(from);
        for c in link.members().filter(|&c| c != from && (c as usize) < MAX_CHANNELS) {
            for b in (0..BANDS_PER_CHANNEL).filter(|&b| link.shares(LINK_S_EQ, b as u8)) {
                s.filters[c as usize][b] = s.filters[src][b];
            }
            if link.settings & LINK_S_XOVER != 0 {
                s.xover[c as usize] = s.xover[src];
            }
            if link.identical() & LINK_S_GAIN != 0 {
                s.put_link_gain(c, gain);
            }
            if let (Some(a), Some(b)) = (s.output_of_channel(from), s.output_of_channel(c)) {
                if link.settings & LINK_S_MUTE != 0 {
                    s.output_muted[b as usize] = s.output_muted[a as usize];
                }
                if link.identical() & LINK_S_DELAY != 0 {
                    let ms = s.output_delay_ms[a as usize];
                    s.put_link_delay(c, ms);
                }
            }
        }
    }

    /// Link or unlink input pair `pair` (channels 2p and 2p + 1): filters and
    /// trim alike, copied from `from` to the other one. Another link that
    /// holds those channels gives them up.
    pub fn set_input_pair_link(&mut self, pair: u8, linked: bool, from: u8) -> Result<()> {
        let mask = 3u16.checked_shl(pair as u32 * 2).unwrap_or(0);
        let table = self.state.links;
        if mask == 0 || pair as u16 * 2 + 1 >= self.state.num_input_channels as u16 || mask & (1u16.checked_shl(from as u32).unwrap_or(0)) == 0 {
            return Err(DeviceError::InvalidArgument);
        }
        let at = table.iter().position(|l| l.channels & mask == mask && l.settings & LINK_S_INPUTS != 0);
        if !linked {
            let Some(at) = at else { return Ok(()) };
            let mut table = table;
            table[at].channels &= !mask;
            return self.set_channel_links(&table, None);
        }
        let Some(at) = at.filter(|&i| table[i].channels == mask).or_else(|| table.iter().position(|l| !l.is_active())) else {
            return Err(DeviceError::InvalidArgument);
        };
        let link = ChannelLink { channels: mask, settings: LINK_S_INPUTS, eq_bands: LINK_ALL_BANDS, ..Default::default() };
        self.set_channel_links(&placing(&table, link, at), Some((at as u8, from)))
    }

    /// Moves an older Console's app-side input pair links into the live sound
    /// (macOS `adoptStoredPairLinks`); call once per device.
    pub fn adopt_input_pair_links(&mut self, pairs: u8) -> Result<()> {
        let s = &self.state;
        let table = adopting(pairs, &s.links, s.num_input_channels, |l| s.link_mismatch(l) == 0);
        if table == self.state.links {
            return Ok(());
        }
        self.set_channel_links(&table, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::MockTransport;
    use crate::transport::{Dir, VcStatus};

    fn link(channels: u16, settings: u8, keep: u8) -> ChannelLink {
        let eq_bands = if settings & LINK_S_EQ != 0 { LINK_ALL_BANDS } else { 0 };
        ChannelLink { channels, settings, keep, eq_bands, ..Default::default() }
    }

    fn table(links: &[ChannelLink]) -> LinkTable {
        let mut t = LinkTable::default();
        t[..links.len()].copy_from_slice(links);
        t
    }

    fn core_with(links: &[ChannelLink]) -> (DspiCore, std::sync::Arc<MockTransport>) {
        let t = MockTransport::new(|r| Ok(vec![0; r.w_length as usize]));
        let mut c = DspiCore::new();
        c.device_manager.attach_for_test(t.clone());
        decode_bulk(&crate::protocol::tests::v42_image(), &mut c.state).unwrap();
        c.state.links = table(links);
        (c, t)
    }

    /// What the panel asks before it stores an edit.
    #[test]
    fn questions_before_an_edit() {
        let (mut c, _t) = core_with(&[link(0x0300, LINK_S_OUTPUTS, LINK_S_GAIN | LINK_S_DELAY), link(0x0C00, LINK_S_GAIN, LINK_S_GAIN)]);
        let s = &mut c.state;
        for ch in 8..12 {
            s.filters[ch] = s.filters[8];
            s.xover[ch] = s.xover[8];
        }
        s.output_muted = [false; MAX_OUTPUTS];
        let held = s.links[0];
        let ask = |s: &DspState, l: ChannelLink, moving| { let q = s.link_question(&l, 0, moving); (q.kind, q.settings, q.owners) };
        assert_eq!(ask(s, held, false), (LINK_ASK_NOTHING, 0, 0));
        // It would be left with one channel, or nothing to share
        assert_eq!(ask(s, ChannelLink { channels: 0x0100, ..held }, false), (LINK_ASK_REMOVE_CHANNELS, 0, 0));
        assert_eq!(ask(s, ChannelLink { settings: 0, ..held }, false), (LINK_ASK_REMOVE_SETTINGS, 0, 0));
        assert_eq!(ask(s, ChannelLink { settings: LINK_S_EQ, eq_bands: 0, ..held }, false).0, LINK_ASK_REMOVE_SETTINGS);
        // The new channel's gain is the other link's
        let wider = ChannelLink { channels: 0x0700, ..held };
        assert_eq!(ask(s, wider, false), (LINK_ASK_MOVE, LINK_S_GAIN, 0b10));
        assert_eq!(ask(s, wider, true), (LINK_ASK_NOTHING, 0, 0));
        s.output_muted[2] = true;
        assert_eq!(ask(s, wider, true), (LINK_ASK_MATCH, LINK_S_MUTE, 0));
        // Gains may differ while kept, not once they are to be the same
        s.output_gain_db[1] = s.output_gain_db[0] - 3.0;
        assert_eq!(ask(s, held, false).0, LINK_ASK_NOTHING);
        assert_eq!(ask(s, ChannelLink { keep: LINK_S_DELAY, ..held }, false), (LINK_ASK_MATCH, LINK_S_GAIN, 0));
        // An edit that adds nothing never asks, whatever has drifted apart
        s.output_muted[1] = true;
        assert_eq!(ask(s, ChannelLink { settings: held.settings & !LINK_S_DELAY, keep: LINK_S_GAIN, ..held }, false).0, LINK_ASK_NOTHING);
    }

    /// The last of the twelve links is named as an owner too.
    #[test]
    fn every_link_can_be_an_owner() {
        let mut links = [ChannelLink::default(); MAX_CHANNEL_LINKS];
        links[11] = link(0x0300, LINK_S_MUTE, 0);
        let (c, _t) = core_with(&links);
        assert_eq!(c.state.link_question(&link(0x0300, LINK_S_MUTE, 0), 0, false).owners, 1 << 11);
    }

    #[test]
    fn one_band_at_a_time() {
        let mut pair = link(0x0003, LINK_S_INPUTS, LINK_S_GAIN);
        pair.set_band(4, false);
        let mut other = link(0x0005, LINK_S_EQ, 0);
        other.eq_bands = 1 << 4;
        let (mut c, _t) = core_with(&[pair, other, link(0x0300, LINK_S_GAIN, 0)]);
        let s = &mut c.state;
        s.filters[1] = s.filters[0];
        s.input_preamp_db = [0.0; MAX_INPUTS];
        assert_eq!(band_state(&s.links, 0, 0), Some(true));
        assert_eq!(band_state(&s.links, 1, 4), Some(false));
        assert_eq!(band_state(&s.links, 8, 0), None, "a link without EQ has no band to offer");
        assert!(s.band_linked(8, 0, true).is_none());
        // Taking a band out asks nothing
        let (t, i, q) = s.band_linked(1, 0, false).unwrap();
        assert_eq!((i, q.kind, t[0].shares(LINK_S_EQ, 0)), (0, LINK_ASK_NOTHING, false));
        // Putting band 5 back takes it from the other link, which ends
        let (t, i, q) = s.band_linked(1, 4, true).unwrap();
        assert_eq!((i, q.kind, q.owners), (0, LINK_ASK_MOVE, 0b10));
        assert_eq!((t[0].eq_bands, t[1].is_active()), (LINK_ALL_BANDS, false));
        // ... and copies when the bands differ, with all else the link holds alike
        for b in [4, 7] {
            s.filters[0][b] = FilterParams { filter_type: FILTER_PEAKING, freq: 500.0, gain: 3.0, q: 1.0, ..Default::default() };
        }
        let q = s.band_linked(1, 4, true).unwrap().2;
        assert_eq!((q.kind, q.settings, q.owners), (LINK_ASK_MATCH, LINK_S_EQ, 0b10));
    }

    #[test]
    fn wire_round_trip_and_name_cut() {
        let mut l = link(0x0300, LINK_S_OUTPUTS, LINK_S_GAIN | LINK_S_DELAY);
        let long = "Woofer größer höher";
        l.set_name(long);
        assert!(l.name[LINK_NAME_LEN - 1] == 0 && l.name_str().len() <= 15 && long.starts_with(&l.name_str()));
        let r = l.record();
        assert_eq!(&r[..8], &[0x00, 0x03, 0x1F, 0x14, 0xFF, 0x0F, 0, 0]);
        assert_eq!(ChannelLink::parse(&r), l);
    }

    #[test]
    fn check_follows_the_firmware() {
        let held = table(&[link(0x0003, LINK_S_INPUTS, LINK_S_GAIN)]);
        let ck = |l: &ChannelLink| check(&held, 1, l, 8, 16);
        assert_eq!(ck(&link(0x000C, LINK_S_INPUTS, 0)), LinkCheck::Ok);
        assert_eq!(ck(&link(0x0006, LINK_S_GAIN, 0)), LinkCheck::Taken);
        assert_eq!(ck(&link(0x0004, LINK_S_GAIN, 0)), LinkCheck::BadValue, "one channel");
        assert_eq!(ck(&link(0x0104, LINK_S_GAIN, 0)), LinkCheck::BadValue, "both sides");
        assert_eq!(ck(&link(0x000C, LINK_S_MUTE, 0)), LinkCheck::BadValue, "inputs have no mute");
        assert_eq!(ck(&link(0x0300, LINK_S_MUTE, LINK_S_GAIN)), LinkCheck::BadValue, "keeps what it does not share");
        assert_eq!(check(&held, 1, &link(0x0300, LINK_S_MUTE, 0), 2, 6), LinkCheck::BadValue, "no such channels");
        // Bands clash one by one
        let mut a = link(0x0003, LINK_S_EQ, 0);
        a.eq_bands = 0x0001;
        let mut b = link(0x0006, LINK_S_EQ, 0);
        b.eq_bands = 0x0002;
        assert_eq!(check(&table(&[a]), 1, &b, 8, 16), LinkCheck::Ok);
        b.eq_bands = 0x0003;
        assert_eq!(check(&table(&[a]), 1, &b, 8, 16), LinkCheck::Taken);
        // Loading drops what fails; the first claim wins
        let loaded = load(&[a, b, link(0x0300, LINK_S_MUTE, 0)], 8, 16);
        assert!(loaded[0].is_active() && !loaded[1].is_active() && loaded[2].is_active());
    }

    #[test]
    fn differences_are_kept_until_a_member_reaches_a_limit() {
        let t = table(&[link(0x0700, LINK_S_GAIN, LINK_S_GAIN)]);
        let mut v = [0.0f32; MAX_CHANNELS];
        (v[8], v[9], v[10]) = (0.0, 6.0, -10.0);
        assert_eq!(resolve(&t, 8, LINK_S_GAIN, 3.0, -60.0, 12.0, &mut v), 0x0700);
        assert_eq!((v[8], v[9], v[10]), (3.0, 9.0, -7.0));
        resolve(&t, 8, LINK_S_GAIN, 10.0, -60.0, 12.0, &mut v);
        assert_eq!((v[8], v[9], v[10]), (6.0, 12.0, -4.0), "stopped by channel 9");
        // A member beyond a limit may come back but goes no further out
        v[9] = 15.0;
        resolve(&t, 8, LINK_S_GAIN, 7.0, -60.0, 12.0, &mut v);
        assert_eq!(v[9], 15.0);
        resolve(&t, 8, LINK_S_GAIN, 5.0, -60.0, 12.0, &mut v);
        assert_eq!((v[8], v[9]), (5.0, 14.0));
        // Identical: everyone takes the value
        let t = table(&[link(0x0300, LINK_S_GAIN, 0)]);
        resolve(&t, 9, LINK_S_GAIN, -2.0, -60.0, 12.0, &mut v);
        assert_eq!((v[8], v[9]), (-2.0, -2.0));
    }

    #[test]
    fn a_write_moves_the_linked_channels_in_the_state() {
        let mut eq = link(0x0003, LINK_S_INPUTS, LINK_S_GAIN);
        eq.eq_bands = 0x0001;
        let (mut c, t) = core_with(&[eq, link(0x0300, LINK_S_XOVER | LINK_S_MUTE | LINK_S_DELAY | LINK_S_GAIN, LINK_S_DELAY)]);
        c.state.input_preamp_db = [0.0; MAX_INPUTS];
        c.state.input_preamp_db[1] = -3.0;
        c.state.output_gain_db = [0.0; MAX_OUTPUTS];
        c.state.output_delay_ms = [0.0; MAX_OUTPUTS];
        c.state.output_delay_ms[1] = 2.0;
        let p = FilterParams { filter_type: FILTER_PEAKING, freq: 500.0, q: 1.0, gain: 3.0, qp: DEFAULT_Q, bypass: false };
        c.set_filter(0, 0, p).unwrap();
        c.set_filter(0, 1, p).unwrap();
        assert_eq!(c.state.filters[1][0], p);
        assert_ne!(c.state.filters[1][1], p, "band 2 is not linked");
        c.set_band_bypass(1, 0, true).unwrap();
        assert!(c.state.filters[0][0].bypass);
        c.set_input_preamp(0, -6.0).unwrap();
        assert_eq!(c.state.input_preamp_db[..3], [-6.0, -9.0, 0.0]);
        c.set_output_gain(1, -4.0).unwrap();
        c.set_output_mute(0, true).unwrap();
        c.set_output_delay(0, 1.0).unwrap();
        assert_eq!(c.state.output_gain_db[..3], [-4.0, -4.0, 0.0]);
        assert_eq!(c.state.output_muted[..3], [true, true, false]);
        assert_eq!(c.state.output_delay_ms[..2], [1.0, 3.0]);
        assert_eq!(c.state.channel_delays[8..10], [1.0, 3.0]);
        // One write each: the device moves the partners
        c.flush_band_writes();
        let n = |id: u16| t.requests().iter().filter(|r| r.dir == Dir::Set && r.id() == id).count();
        assert_eq!((n(vc::ROUTE::PREAMP.id), n(vc::ROUTE::OUTPUT_GAIN.id), n(vc::ROUTE::OUTPUT_DELAY.id)), (1, 1, 1));
        // Alone: a new difference, and refused where the gain is identical
        c.set_channel_gain_alone(1, 0.0).unwrap();
        assert_eq!(c.state.input_preamp_db[..2], [-6.0, 0.0]);
        assert!(c.set_channel_gain_alone(8, 0.0).is_err());
        c.set_output_delay_alone(1, 5.0).unwrap();
        assert_eq!(c.state.output_delay_ms[..2], [1.0, 5.0]);
        assert_eq!((n(vc::LINK::CHANNEL_GAIN.id), n(vc::LINK::CHANNEL_DELAY.id)), (1, 1));
    }

    /// macOS `testMismatchNamesOnlyWhatShouldBeIdentical`.
    #[test]
    fn a_mismatch_names_only_what_should_be_identical() {
        let (mut c, _t) = core_with(&[]);
        c.state.filters[1] = c.state.filters[0];
        c.state.input_preamp_db[..2].copy_from_slice(&[-6.0, 0.0]);
        let mut l = link(0x0003, LINK_S_EQ | LINK_S_GAIN, LINK_S_GAIN);
        assert_eq!(c.state.link_mismatch(&l), 0, "a kept difference is meant");
        l.keep = 0;
        assert_eq!(c.state.link_mismatch(&l), LINK_S_GAIN);
        c.state.filters[0][4].gain += 3.0;
        c.state.filters[0][4].filter_type = FILTER_PEAKING;
        assert_eq!(c.state.link_mismatch(&l), LINK_S_EQ | LINK_S_GAIN);
        l.set_band(4, false);
        assert_eq!(c.state.link_mismatch(&l), LINK_S_GAIN);
    }

    /// macOS `testWriteOrderNeverClashes`: every record passes the device's
    /// own check when it arrives.
    #[test]
    fn write_order_never_clashes() {
        let (a, b) = (link(0x0300, LINK_S_GAIN, 0), link(0x0C00, LINK_S_GAIN, 0));
        let cases = [
            (table(&[a, b]), table(&[b, a])),
            (table(&[a]), table(&[ChannelLink::default(), a])),
            (table(&[link(0x0F00, LINK_S_OUTPUTS, 0)]), table(&[link(0x0300, LINK_S_OUTPUTS, 0), link(0x0C00, LINK_S_OUTPUTS, 0)])),
            (
                table(&[link(0x0300, LINK_S_OUTPUTS, 0), link(0x0C00, LINK_S_OUTPUTS, 0)]),
                table(&[link(0x0C00, LINK_S_MUTE, 0), link(0x0F00, LINK_S_GAIN, 0)]),
            ),
        ];
        for (old, new) in cases {
            let mut dev = old;
            for (i, l) in writes(&old, &new) {
                assert_eq!(check(&dev, i, &l, 8, 16), LinkCheck::Ok);
                dev[i] = l;
            }
            assert_eq!(dev, new);
        }
    }

    #[test]
    fn placing_takes_from_the_others_and_starting_leaves_them() {
        let t = table(&[link(0x0300, LINK_S_OUTPUTS, LINK_S_GAIN)]);
        let out = placing(&t, link(0x0600, LINK_S_GAIN, LINK_S_GAIN), 1);
        assert_eq!((out[0].settings, out[0].keep), (LINK_S_OUTPUTS & !LINK_S_GAIN, 0));
        assert!(out[1].is_active());
        // Only what is still free
        let s = starting(&table(&[link(0x0300, LINK_S_GAIN | LINK_S_EQ, 0)]), 0x0600, false);
        assert_eq!((s.settings, s.keep, s.eq_bands), (LINK_S_XOVER | LINK_S_MUTE, 0, 0));
        let s = starting(&LinkTable::default(), 0x0003, true);
        assert_eq!((s.settings, s.keep, s.eq_bands), (LINK_S_INPUTS, LINK_S_GAIN, LINK_ALL_BANDS));
    }

    #[test]
    fn hidden_bands_follow_the_shown_ones() {
        let mut l = link(0x0003, LINK_S_EQ, 0);
        l.set_band(3, false);
        assert_eq!(l.eq_bands, 0x03F7);
        l.set_band(3, true);
        assert_eq!(l.eq_bands, LINK_ALL_BANDS);
        for b in 0..10 {
            l.set_band(b, false);
        }
        assert_eq!((l.eq_bands, l.settings), (0, 0));
    }

    #[test]
    fn stored_pairs_are_adopted() {
        let default = table(&[link(0x0003, LINK_S_INPUTS, LINK_S_GAIN)]);
        // Unlinked: the device's own default link goes; a named one stays
        assert_eq!(adopting(0, &default, 8, |_| true), LinkTable::default());
        let mut named = default;
        named[0].set_name("Mains");
        assert_eq!(adopting(0, &named, 8, |_| true), named);
        // Linked: added where the pair matches and is free
        let out = adopting(0b011, &default, 8, |_| true);
        assert_eq!((out[0].channels, out[1].channels), (0x0003, 0x000C));
        assert_eq!(adopting(0b011, &default, 8, |_| false), default);
        assert_eq!(input_pair_mask(&out, 8), 0b011);
    }

    #[test]
    fn a_table_is_written_and_matched_and_a_refusal_is_read_back() {
        let (mut c, t) = core_with(&[]);
        c.state.input_preamp_db[..2].copy_from_slice(&[-3.0, 0.0]);
        c.set_channel_links(&table(&[link(0x0003, LINK_S_GAIN, 0)]), Some((0, 0))).unwrap();
        assert_eq!(c.state.input_preamp_db[1], -3.0);
        assert_eq!(c.state.link_mismatch(&c.state.links[0]), 0);
        let sets: Vec<_> = t.requests().into_iter().filter(|r| r.dir == Dir::Set).collect();
        assert_eq!((sets[0].id(), sets[0].payload.len()), (vc::LINK::ENTRY.id, 24));
        assert_eq!((sets[1].id(), sets[1].w_value, &sets[1].payload[..]), (vc::LINK::MATCH.id, 0, &[0u8][..]));
        // An impossible table is not even sent
        assert!(c.set_channel_links(&table(&[link(0x0003, LINK_S_GAIN, 0), link(0x0006, LINK_S_GAIN, 0)]), None).is_err());

        let t = MockTransport::new(|r| if r.dir == Dir::Set { Err(VcStatus::VcState) } else { Ok(vec![0; r.w_length as usize]) });
        let image = crate::protocol::tests::v42_image();
        let mut held = DspState::default();
        decode_bulk(&image, &mut held).unwrap();
        *t.bulk.lock().unwrap() = image;
        c.device_manager.attach_for_test(t);
        assert!(c.set_channel_links(&LinkTable::default(), None).is_err());
        assert_eq!(c.state.links, held.links, "read again from the device");
    }
}
