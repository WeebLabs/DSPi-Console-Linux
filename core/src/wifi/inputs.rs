//! The Inputs page's radio settings at work: what was last read, and the
//! writes on their way (macOS `WirelessSwitches`). Writes go out in order on
//! one thread; each shows at once and stays until a read made after it.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use serde_json::Value;

use super::adoption::Radio;
use super::radio::Failure;
use super::sources::{name_refusal_message, refusal_message, Section, VbanName};
use crate::transport::VcStatus;
use crate::types::WIRELESS_ENABLED;

/// How often the list is read again while a write is still queued on the
/// device, and for how long.
const QUEUED_POLL: Duration = Duration::from_millis(250);
const QUEUED_POLLS: u32 = 24;

enum Job {
    Row { index: u8, settings: u8, seq: u64 },
    Name { name: String, seq: u64 },
}

#[derive(Default)]
struct State {
    section: Section,
    /// The connection the section was read from.
    generation: Option<u64>,
    jobs: VecDeque<Job>,
    /// A thread is in `run`.
    running: bool,
}

impl State {
    /// Another connection: what was shown belongs to the old one.
    fn adopt(&mut self, generation: u64) {
        if self.generation != Some(generation) {
            self.generation = Some(generation);
            self.section = Section::default();
            self.jobs.clear();
        }
    }
}

#[derive(Default)]
pub struct Inputs {
    state: Mutex<State>,
    wake: Condvar,
}

impl Inputs {
    /// What the page shows; `source` is the selected input.
    pub fn json(&self, source: Option<u8>) -> Value {
        self.state.lock().unwrap().section.to_json(source)
    }

    /// Read everything again. A read that fails keeps what was shown.
    pub fn refresh(&self, r: &Radio) {
        let generation = r.dev.generation();
        let seq = {
            let mut st = self.state.lock().unwrap();
            st.adopt(generation);
            st.section.seq()
        };
        let got = r.read_inputs();
        let mut st = self.state.lock().unwrap();
        if st.generation != Some(generation) || r.dev.generation() != generation {
            return;
        }
        let s = &mut st.section;
        s.read = true;
        s.needs_update = got.needs_update;
        if got.sources.is_some() || got.needs_update {
            s.sources = got.sources;
            s.vban_name = got.vban_name;
            s.reconcile(seq);
        }
        s.bt_live = got.live.or(s.bt_live);
    }

    /// Queue what `plan` asks for. True when the caller must start `run` on
    /// a thread of its own.
    fn queue(&self, generation: u64, plan: impl FnOnce(&mut Section) -> Vec<Job>) -> bool {
        let mut st = self.state.lock().unwrap();
        if st.generation != Some(generation) {
            return false;
        }
        let jobs = plan(&mut st.section);
        if jobs.is_empty() {
            return false;
        }
        st.jobs.extend(jobs);
        self.wake.notify_all();
        !std::mem::replace(&mut st.running, true)
    }

    fn queue_rows(&self, generation: u64, plan: impl FnOnce(&Section) -> Vec<(u8, u8)>) -> bool {
        self.queue(generation, |s| {
            let rows = plan(s);
            if !rows.is_empty() {
                s.refused = None;
            }
            rows.into_iter().map(|(index, settings)| Job::Row { index, settings, seq: s.begin(index, settings) }).collect()
        })
    }

    pub fn enable(&self, generation: u64, source: Option<u8>, row: u8, on: bool) -> bool {
        self.queue_rows(generation, |s| s.inputs(source).enable(row, on).into_iter().collect())
    }

    pub fn set_auto_switch(&self, generation: u64, on: bool) -> bool {
        self.queue_rows(generation, |s| s.inputs(None).set_auto_switch(on))
    }

    /// Store the VBAN stream name; nothing when it is the one shown.
    pub fn set_name(&self, generation: u64, name: &str) -> bool {
        let name = VbanName::sanitize(name);
        self.queue(generation, |s| {
            if s.shown_name().is_none_or(|n| n == name) {
                return Vec::new();
            }
            s.name_error = None;
            let seq = s.begin_name(&name);
            vec![Job::Name { name, seq }]
        })
    }

    /// The thread could not be started: nothing is on its way.
    pub fn abandon(&self) {
        let mut st = self.state.lock().unwrap();
        st.running = false;
        for job in std::mem::take(&mut st.jobs) {
            let (Job::Row { seq, .. } | Job::Name { seq, .. }) = job;
            st.section.failed(seq);
        }
    }

    /// Send what is queued, reading the list back until the device has it
    /// all in flash. `changed` runs after everything worth showing.
    pub fn run(&self, r: &Radio, changed: &dyn Fn()) {
        let generation = r.dev.generation();
        let mut polls = 0;
        loop {
            let job = {
                let mut st = self.state.lock().unwrap();
                if st.generation != Some(generation) {
                    // Another board was read since: its own writes start
                    // their own round once this one is over.
                    st.running = false;
                    return;
                }
                if st.jobs.is_empty() && polls > 0 {
                    if polls > QUEUED_POLLS || !st.section.queued() {
                        st.running = false;
                        return;
                    }
                    st = self.wake.wait_timeout_while(st, QUEUED_POLL, |s| s.jobs.is_empty()).unwrap().0;
                }
                st.jobs.pop_front()
            };
            if let Some(job) = job {
                self.send(r, job);
                polls = 0;
                changed();
                if !self.state.lock().unwrap().jobs.is_empty() {
                    continue;
                }
            }
            self.refresh(r);
            polls += 1;
            changed();
        }
    }

    fn send(&self, r: &Radio, job: Job) {
        let status = |e: &Failure| e.status.unwrap_or(VcStatus::Error);
        match job {
            Job::Row { index, settings, seq } => {
                if let Err(e) = r.write_source(index, settings) {
                    let text = refusal_message(status(&e), index, settings & WIRELESS_ENABLED == 0).unwrap_or_else(|| e.user_message());
                    let mut st = self.state.lock().unwrap();
                    st.section.failed(seq);
                    st.section.refused.get_or_insert((index, text));
                }
            }
            Job::Name { name, seq } => {
                if let Err(e) = r.write_vban_name(&name) {
                    let mut st = self.state.lock().unwrap();
                    st.section.failed(seq);
                    st.section.name_error = Some(name_refusal_message(status(&e)));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble::records::BleRecords;
    use crate::registry::vc;
    use crate::transport::mock::{device, MockTransport};
    use crate::transport::{Device, Dir};
    use crate::wifi::adoption::Timing;
    use crate::wifi::sources::tests::name_reply;
    use crate::wifi::store::{MemoryTokens, RecordStore};
    use std::sync::Arc;

    /// AirPlay on, VBAN on with auto switch; writes land after a few reads.
    struct Board {
        rows: [u8; 3],
        name: String,
        queued_reads: u32,
        /// Status the next WL_SOURCES or VBAN_NAME write gets.
        refuse: Option<VcStatus>,
        sets: Vec<Vec<u8>>,
    }

    struct Rig {
        board: Arc<Mutex<Board>>,
        dev: Device,
        tokens: MemoryTokens,
        records: RecordStore,
        ble: BleRecords,
        inputs: Inputs,
    }

    fn rig() -> Rig {
        let board = Arc::new(Mutex::new(Board { rows: [7, 1, 9], name: "Bench1".into(), queued_reads: 0, refuse: None, sets: vec![] }));
        let b = Arc::clone(&board);
        let (dev, _) = device(MockTransport::new(move |req| {
            let mut b = b.lock().unwrap();
            let id = req.id();
            if req.dir == Dir::Set {
                b.sets.push(req.payload.clone());
                if let Some(s) = b.refuse.take() {
                    return Err(s);
                }
                if id == vc::RADIO::WL_SOURCES.id {
                    b.rows[req.payload[0] as usize] = req.payload[1];
                } else {
                    b.name = VbanName::text(&req.payload);
                }
                b.queued_reads = 2;
                return Ok(vec![]);
            }
            Ok(match id {
                x if x == vc::RADIO::WL_SOURCES.id => {
                    let queued = b.queued_reads > 0;
                    b.queued_reads = b.queued_reads.saturating_sub(1);
                    let mut d = vec![3, 4, queued as u8, if queued { 2 } else { 0 }];
                    for (r, caps) in b.rows.iter().zip([0x0F, 0x0B, 0x0B]) {
                        d.extend([*r, *r, caps, 0]);
                    }
                    d
                }
                x if x == vc::RADIO::VBAN_NAME.id => name_reply(&b.name, &b.name, false),
                x if x == vc::RADIO::BT_AUDIO_STATUS.id => vec![0; 256],
                _ => return Err(VcStatus::VcUnknown),
            })
        }));
        let dir = std::env::temp_dir().join("dspi-inputs-test-never-written");
        Rig { board, dev, tokens: MemoryTokens::default(), records: RecordStore::in_dir(&dir), ble: BleRecords::in_dir(&dir), inputs: Inputs::default() }
    }

    impl Rig {
        fn radio(&self) -> Radio<'_> {
            let timing = Timing { busy_attempts: 1, ..Timing::default() };
            Radio { dev: &self.dev, tokens: &self.tokens, records: &self.records, ble: &self.ble, timing }
        }
        fn row(&self, index: usize) -> Value {
            self.inputs.json(None)["wifi"]["rows"][index - 1].clone()
        }
        fn saving(&self) -> bool {
            self.inputs.json(None)["wifi"]["saving"] == true
        }
    }

    #[test]
    fn a_write_shows_at_once_and_saves_until_it_is_in_flash() {
        let t = rig();
        let g = t.dev.generation();
        assert!(!t.inputs.enable(g, None, 1, false), "nothing is written before a read");
        t.inputs.refresh(&t.radio());
        assert!(!t.saving());
        assert!(t.inputs.enable(g, None, 1, false), "a thread is wanted");
        assert!(t.row(1)["on"] == false && t.saving() && t.board.lock().unwrap().sets.is_empty());
        assert!(!t.inputs.set_auto_switch(g, true), "the same thread takes this one");
        let shown = Mutex::new(0);
        t.inputs.run(&t.radio(), &|| *shown.lock().unwrap() += 1);
        assert_eq!(t.board.lock().unwrap().sets, [vec![1, 0], vec![1, 8]], "in order, over each other's bits");
        assert!(*shown.lock().unwrap() >= 3 && !t.saving());
        assert_eq!((t.row(1)["on"].as_bool(), t.inputs.json(None)["wifi"]["auto_switch"].as_str()), (Some(false), Some("on")));
        assert!(t.inputs.enable(g, None, 1, true), "the thread is over");
    }

    #[test]
    fn a_refused_write_goes_back_and_says_why() {
        let t = rig();
        let g = t.dev.generation();
        t.inputs.refresh(&t.radio());
        t.board.lock().unwrap().refuse = Some(VcStatus::VcState);
        t.inputs.enable(g, None, 2, false);
        t.inputs.run(&t.radio(), &|| {});
        let vban = t.row(2);
        assert_eq!(vban["on"], true);
        assert_eq!(vban["error"], "VBAN is the input source. Choose another source before turning VBAN off.");
        assert_eq!(t.row(1)["error"], "", "only under its own row");
        // The next write clears it.
        t.inputs.enable(g, None, 1, false);
        assert_eq!(t.row(2)["error"], "");
    }

    #[test]
    fn the_stream_name_is_stored() {
        let t = rig();
        let g = t.dev.generation();
        t.inputs.refresh(&t.radio());
        assert!(!t.inputs.set_name(g, "Bench1"), "unchanged");
        assert!(t.inputs.set_name(g, "Den\u{e9}2"));
        assert_eq!(t.row(2)["stream_name"], "Den2");
        t.inputs.run(&t.radio(), &|| {});
        assert_eq!(t.board.lock().unwrap().name, "Den2");
        t.board.lock().unwrap().refuse = Some(VcStatus::VcUnsupported);
        t.inputs.set_name(g, "");
        t.inputs.run(&t.radio(), &|| {});
        assert_eq!((t.row(2)["stream_name"].as_str(), t.row(2)["stream_name_error"].as_str()), (Some("Den2"), Some("This firmware does not include VBAN.")));
    }

    #[test]
    fn a_failed_read_keeps_the_section_and_the_write() {
        let t = rig();
        t.inputs.refresh(&t.radio());
        t.inputs.enable(t.dev.generation(), None, 1, false);
        let (gone, _) = device(MockTransport::new(|_| Err(VcStatus::Timeout)));
        if gone.generation() == t.dev.generation() {
            t.inputs.refresh(&Radio { dev: &gone, ..t.radio() });
            assert!(t.row(1)["on"] == false && t.saving());
        }
        t.inputs.abandon();
        assert!(t.row(1)["on"] == true && !t.saving());
    }
}
