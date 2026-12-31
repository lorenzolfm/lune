use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lune_protocol::made::Made;
use lune_protocol::program_resume::{
    ProcStart, ProcessName, ProcessPid, ProcessPlacement, ReportedAt, ResumeArgv, ResumeCwd,
    ResumeCwdSource, ResumeRecord, TerminalResumes,
};
use lune_protocol::shell::{Doing, Ending as ShellEnding, Front};
use lune_protocol::socket::{self, Found, Unreached};
use lune_protocol::wire_fuzz::{Rng, env_nonzero_usize, env_u64};
use tokio::sync::mpsc::error::TryRecvError as MpscTryRecvError;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tonic::{Code, Status};

use super::model::Terminal;
use super::{
    AfterExit, Asker, CLIENTS_MAX, Ending, FinalMeta, Listed, MetaUpdate, Mux, Reserved,
    TERMINALS_MAX,
};
use crate::api;
use crate::asked::{
    AbsoluteCwd, Colours, Ends, Greeting, SHOWN_MAX, ShownKeys, Size, Tag, TerminalKey,
};
use crate::id::{Arrival, ClientId, TerminalId};
use crate::looker::Foreground;
use crate::process::{self, ProcessId};
use crate::program_status::{
    AppName, ChildId, ChildProgramStatus, EndedChildProgramStatus, EndedProgramStatus,
    EndedProgramStatuses, Message, OscBlockedKind, ProgramPhase, ProgramStatus, Progress,
    Snapshot as ProgramStatuses, TerminalPhase, Title,
};
use crate::screen::RgbColor;
use crate::terminal::{
    CLIENT_MESSAGES, Exit, PlacedState, StandIn, StandInWake, ViewerGoing, viewer_channel,
};

const SEED_ENV: &str = "LUNE_MUX_MODEL_FUZZ_SEED";
const RUNS_ENV: &str = "LUNE_MUX_MODEL_FUZZ_RUNS";
const STEPS_ENV: &str = "LUNE_MUX_MODEL_FUZZ_STEPS";

const SEEDS_SHORT: [u64; 16] = [
    0x3900_0001_a1b2_c3d4,
    0x3900_0002_5e6f_7081,
    0x3900_0003_92a3_b4c5,
    0x3900_0004_d6e7_f809,
    0x3900_0005_1122_3344,
    0x3900_0006_5566_7788,
    0x3900_0007_99aa_bbcc,
    0x3900_0008_ddee_ff00,
    0x3900_0009_0fed_cba9,
    0x3900_000a_8765_4321,
    0x3900_000b_dead_beef,
    0x3900_000c_cafe_babe,
    0x3900_000d_1337_c0de,
    0x3900_000e_9e37_79b9,
    0x3900_000f_0000_0001,
    0x3900_0010_ffff_ffff,
];

const SEEDS_CAPACITY: [u64; 2] = [0x3900_ca01_1024_0256, 0x3900_ca03_4096_1024];

const STEPS_SHORT: usize = 250;
const STEPS_LONG_DEFAULT: usize = 400;
const STEPS_MAX: usize = 10_000;
const RUNS_LONG_DEFAULT: usize = 200;
const RUNS_MAX: usize = 100_000;
const SEED_LONG_DEFAULT: u64 = 0x3900_1000_0000_0001;

const KNOWN_KEYS_HISTORY_MAX: usize = 64;
const KNOWN_CLIENTS_HISTORY_MAX: usize = 32;
const CLOSED_STAND_INS_MAX: usize = 64;
const CLOSED_VIEWERS_MAX: usize = 32;
const ASKERS_MAX: usize = 64;
const SHOW_SUBSET_MAX: usize = 12;
const STEPS_POST_END_MAX: usize = 12;
const CAPACITY_DRAIN_COUNT: usize = 16;
const FUZZ_PID_MIN: u32 = 1000;
const FUZZ_PID_MAX: u32 = 1_000_000;
const SYNTHETIC_CLIENT_STEPS_MAX: usize = 8;
const FUZZ_STATUS_CHILDREN_MAX: usize = 2;
const FUZZ_ENDED_STATUS_CHILDREN_MAX: usize = 1;

const _: () = assert!(STEPS_SHORT > 0);
const _: () = assert!(STEPS_SHORT <= STEPS_MAX);
const _: () = assert!(STEPS_LONG_DEFAULT <= STEPS_MAX);
const _: () = assert!(RUNS_LONG_DEFAULT <= RUNS_MAX);
const _: () = assert!(ASKERS_MAX > 0);
const _: () = assert!(ASKERS_MAX <= TERMINALS_MAX);
const _: () = assert!(SHOW_SUBSET_MAX <= SHOWN_MAX);
const _: () = assert!(CAPACITY_DRAIN_COUNT > 0);
const _: () = assert!(CAPACITY_DRAIN_COUNT <= TERMINALS_MAX);
const _: () = assert!(CAPACITY_DRAIN_COUNT <= CLIENT_MESSAGES);
const _: () = assert!(FUZZ_PID_MIN > 0);
const _: () = assert!(FUZZ_PID_MIN < FUZZ_PID_MAX);
const _: () = assert!(SYNTHETIC_CLIENT_STEPS_MAX > 0);
const _: () = assert!(FUZZ_STATUS_CHILDREN_MAX <= crate::program_status::RECORDS_MAX);
const _: () = assert!(FUZZ_ENDED_STATUS_CHILDREN_MAX <= crate::program_status::RECORDS_MAX);

const TAGS: [&[u8]; 6] = [b"t", b"shell", b"agent", b"build", b"review", b"mux-fuzz"];
const TITLES: [&str; 6] = ["", "zsh", "cargo test", "vim", "claude", "build: ok"];
const CWDS: [&str; 5] = ["/", "/tmp", "/var/tmp", "/home/lune", "/opt/work"];

#[derive(Clone, Copy, Debug)]
enum Op {
    Reserve,
    PlaceSuccess,
    PlaceFailure,
    DropReserved,
    AbandonAsker,
    AnswerAsker,
    CloseTerminal,
    Lost,
    SizeTerminal,
    Titled,
    Looked,
    ProgramStatuses,
    ProgramResumes,
    InputSeen,
    Ended,
    View,
    Show,
    Typed,
    TerminalLookup,
    Unview,
    EndIfUnused,
    EndUnreached,
}

const OP_WEIGHTS: &[Op] = &[
    Op::Reserve,
    Op::Reserve,
    Op::Reserve,
    Op::Reserve,
    Op::PlaceSuccess,
    Op::PlaceSuccess,
    Op::PlaceSuccess,
    Op::PlaceSuccess,
    Op::PlaceFailure,
    Op::DropReserved,
    Op::AbandonAsker,
    Op::AbandonAsker,
    Op::AnswerAsker,
    Op::CloseTerminal,
    Op::CloseTerminal,
    Op::Lost,
    Op::SizeTerminal,
    Op::SizeTerminal,
    Op::Titled,
    Op::Looked,
    Op::ProgramStatuses,
    Op::ProgramResumes,
    Op::InputSeen,
    Op::Ended,
    Op::Ended,
    Op::View,
    Op::View,
    Op::View,
    Op::Show,
    Op::Show,
    Op::Show,
    Op::Show,
    Op::Typed,
    Op::Typed,
    Op::TerminalLookup,
    Op::Unview,
    Op::Unview,
    Op::EndIfUnused,
];

#[derive(Clone, Copy, Debug)]
enum SeedGuardKind {
    Walk,
    Capacity,
}

struct SeedGuard {
    kind: SeedGuardKind,
    seed: u64,
    step: usize,
    steps: usize,
    op: &'static str,
}

impl Drop for SeedGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            match self.kind {
                SeedGuardKind::Walk => {
                    eprintln!(
                        "lune-mux model fuzz failed: seed=0x{:016x} step={}/{} op={}\n\
                         reproduce with: {SEED_ENV}=0x{:016x} {RUNS_ENV}=1 {STEPS_ENV}={} \
                         dev test --run-ignored ignored-only -E 'package(lune-mux) & test(mux::fuzz::model_fuzz_long)'",
                        self.seed, self.step, self.steps, self.op, self.seed, self.steps
                    );
                }
                SeedGuardKind::Capacity => {
                    eprintln!(
                        "lune-mux capacity fuzz failed: seed=0x{:016x} step={}/{} phase={}\n\
                         reproduce with: dev test -E 'package(lune-mux) & test(mux::fuzz::model_capacity_limits_hold_at_terminals_and_clients_max)'",
                        self.seed, self.step, self.steps, self.op
                    );
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OracleEmpty {
    Waits,
    Ends,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OracleProgram {
    Runs {
        pid: ProcessId,
        ends: Ends,
        foreground: Option<Foreground>,
        ran: Option<Doing>,
        statuses: ProgramStatuses,
        resumes: Option<Box<TerminalResumes>>,
        last_input_at: Option<SystemTime>,
    },
    Ended {
        exit: Exit,
        statuses: EndedProgramStatuses,
    },
}

struct OraclePlaced {
    key: TerminalKey,
    tag: Tag,
    size: Size,
    title: String,
    cwd: AbsoluteCwd,
    program: OracleProgram,
    stand_in: StandIn,
}

enum OracleSlot {
    Starting,
    Abandoned,
    Placed(Box<OraclePlaced>),
}

struct OracleViewer {
    colours: Colours,
    scroll_frames: bool,
    runs_in: Option<TerminalKey>,
    shows: BTreeMap<TerminalKey, Arrival>,
    going: ViewerGoing,
    let_go: oneshot::Receiver<()>,
    expected_closed: Vec<TerminalKey>,
}

struct Harness {
    mux: Arc<Mux>,
    watched: watch::Receiver<Listed>,
    wake: StandInWake,
    unreached: Unreached,
    sample_foreground: Option<Foreground>,
    ended: Option<Ending>,
    empty: OracleEmpty,
    last_terminal: Option<TerminalId>,
    placed_terminal: Option<TerminalId>,
    last_client: Option<ClientId>,
    last_arrival: Option<Arrival>,
    slots: BTreeMap<TerminalId, OracleSlot>,
    viewers: BTreeMap<ClientId, OracleViewer>,
    in_flight: BTreeMap<TerminalKey, Reserved>,
    askers: BTreeMap<TerminalKey, Asker>,
    known_keys: Vec<TerminalKey>,
    known_clients: Vec<ClientId>,
    closed_stand_ins: Vec<StandIn>,
    disconnected_let_go: Vec<oneshot::Receiver<()>>,
    last_listed: Listed,
    next_pid: u32,
}

impl Harness {
    fn new(unreached: Unreached, sample_foreground: Option<Foreground>) -> Self {
        let mux = Mux::new();
        let mut watched = mux.watched();
        let last_listed = watched.borrow_and_update().clone();
        assert_eq!(last_listed, Listed::Holds(api::Listing::default()));
        Self {
            mux,
            watched,
            wake: StandInWake::new(),
            unreached,
            sample_foreground,
            ended: None,
            empty: OracleEmpty::Waits,
            last_terminal: None,
            placed_terminal: None,
            last_client: None,
            last_arrival: None,
            slots: BTreeMap::new(),
            viewers: BTreeMap::new(),
            in_flight: BTreeMap::new(),
            askers: BTreeMap::new(),
            known_keys: Vec::new(),
            known_clients: Vec::new(),
            closed_stand_ins: Vec::new(),
            disconnected_let_go: Vec::new(),
            last_listed,
            next_pid: FUZZ_PID_MIN,
        }
    }

    fn record_key(&mut self, key: TerminalKey) {
        if !self.known_keys.contains(&key) {
            if self.known_keys.len() >= KNOWN_KEYS_HISTORY_MAX {
                self.known_keys.remove(0);
            }
            self.known_keys.push(key);
        }
        assert!(self.known_keys.len() <= KNOWN_KEYS_HISTORY_MAX);
    }

    fn record_client(&mut self, client: ClientId) {
        if !self.known_clients.contains(&client) {
            if self.known_clients.len() >= KNOWN_CLIENTS_HISTORY_MAX {
                self.known_clients.remove(0);
            }
            self.known_clients.push(client);
        }
        assert!(self.known_clients.len() <= KNOWN_CLIENTS_HISTORY_MAX);
    }

    fn record_closed_stand_in(&mut self, stand_in: StandIn) {
        assert!(stand_in.is_closed());
        if self.closed_stand_ins.len() >= CLOSED_STAND_INS_MAX {
            self.closed_stand_ins.remove(0);
        }
        self.closed_stand_ins.push(stand_in);
        assert!(self.closed_stand_ins.len() <= CLOSED_STAND_INS_MAX);
    }

    fn record_disconnected_viewer(&mut self, let_go: oneshot::Receiver<()>) {
        if self.disconnected_let_go.len() >= CLOSED_VIEWERS_MAX {
            self.disconnected_let_go.remove(0);
        }
        self.disconnected_let_go.push(let_go);
        assert!(self.disconnected_let_go.len() <= CLOSED_VIEWERS_MAX);
    }

    fn record_asker(&mut self, key: TerminalKey, asker: Asker) {
        if self.askers.len() >= ASKERS_MAX {
            let (&oldest_key, _) = self
                .askers
                .first_key_value()
                .expect("full askers map has an oldest entry");
            let oldest_asker = self
                .askers
                .remove(&oldest_key)
                .expect("oldest asker exists");
            assert_eq!(oldest_asker.answered(), oldest_key);
        }
        let previous_asker = self.askers.insert(key, asker);
        assert!(previous_asker.is_none());
        assert!(self.askers.len() <= ASKERS_MAX);
    }

    fn register_reserved(&mut self, reserved: &Reserved) -> TerminalKey {
        let key = reserved.key();
        if let Some(last) = self.last_terminal {
            assert!(key.id > last, "reserved terminal ids strictly increase");
        }
        self.last_terminal = Some(key.id);
        let previous = self.slots.insert(key.id, OracleSlot::Starting);
        assert!(previous.is_none(), "reserved terminal slot is new");
        assert!(self.slots.len() <= TERMINALS_MAX);
        self.record_key(key);
        key
    }

    fn record_in_flight(&mut self, key: TerminalKey, reserved: Reserved) {
        assert_eq!(reserved.key(), key);
        let previous_in_flight = self.in_flight.insert(key, reserved);
        assert!(
            previous_in_flight.is_none(),
            "in-flight reservation key is unique"
        );
        assert!(self.in_flight.len() <= TERMINALS_MAX);
    }

    fn next_process_id(&mut self) -> ProcessId {
        assert!(self.next_pid >= FUZZ_PID_MIN);
        assert!(self.next_pid <= FUZZ_PID_MAX);
        let pid = ProcessId::new(self.next_pid).expect("fuzz pid is valid");
        self.next_pid = self.next_pid.saturating_add(1);
        if self.next_pid > FUZZ_PID_MAX {
            self.next_pid = FUZZ_PID_MIN;
        }
        pid
    }

    fn next_arrival(&mut self) -> Arrival {
        Arrival::next(&mut self.last_arrival)
    }

    fn placed_keys(&self) -> Vec<TerminalKey> {
        self.slots
            .values()
            .filter_map(|slot| match slot {
                OracleSlot::Placed(placed) => Some(placed.key),
                OracleSlot::Starting | OracleSlot::Abandoned => None,
            })
            .collect()
    }

    fn pick_terminal_key(&self, rng: &mut Rng) -> TerminalKey {
        let placed = self.placed_keys();
        match rng.next_usize(5) {
            0 | 1 if !placed.is_empty() => placed[rng.next_usize(placed.len())],
            2 if !self.known_keys.is_empty() => {
                let mut key = self.known_keys[rng.next_usize(self.known_keys.len())];
                if rng.next_usize(3) == 0 {
                    key.made = wrong_made(key.made);
                }
                key
            }
            3 if !self.in_flight.is_empty() => {
                let keys: Vec<TerminalKey> = self.in_flight.keys().copied().collect();
                keys[rng.next_usize(keys.len())]
            }
            _ => synthetic_key(rng),
        }
    }

    fn pick_terminal_id(&self, rng: &mut Rng) -> TerminalId {
        self.pick_terminal_key(rng).id
    }

    fn pick_client_id(&self, rng: &mut Rng) -> ClientId {
        let live: Vec<ClientId> = self.viewers.keys().copied().collect();
        match rng.next_usize(4) {
            0 | 1 if !live.is_empty() => live[rng.next_usize(live.len())],
            2 if !self.known_clients.is_empty() => {
                self.known_clients[rng.next_usize(self.known_clients.len())]
            }
            _ => synthetic_client(rng),
        }
    }

    fn oracle_end_if_empty(&mut self) {
        if self.ended.is_none() && self.empty == OracleEmpty::Ends && self.slots.is_empty() {
            self.ended = Some(Ending::Emptied);
            self.disconnect_all_viewers();
        }
        if self.ended.is_none() && self.empty == OracleEmpty::Ends {
            assert!(
                !self.slots.is_empty(),
                "ended first wait never remains live with no slots"
            );
        }
    }

    fn disconnect_all_viewers(&mut self) {
        let drained: Vec<(ClientId, OracleViewer)> =
            std::mem::take(&mut self.viewers).into_iter().collect();
        assert!(drained.len() <= CLIENTS_MAX);
        for (_, viewer) in drained {
            self.record_disconnected_viewer(viewer.let_go);
        }
    }

    fn oracle_close(&mut self, id: TerminalId) -> bool {
        if self.ended.is_some() {
            return false;
        }
        let is_placed = matches!(self.slots.get(&id), Some(OracleSlot::Placed(_)));
        if !is_placed {
            return false;
        }
        let Some(OracleSlot::Placed(placed)) = self.slots.remove(&id) else {
            unreachable!("checked placed above");
        };
        let key = placed.key;
        self.record_closed_stand_in(placed.stand_in);
        assert!(self.viewers.len() <= CLIENTS_MAX);
        for viewer in self.viewers.values_mut() {
            if viewer.shows.remove(&key).is_some() {
                assert!(
                    viewer.expected_closed.len() < CLIENT_MESSAGES,
                    "pending closed notices fit in CLIENT_MESSAGES"
                );
                viewer.expected_closed.push(key);
            }
        }
        self.oracle_end_if_empty();
        true
    }

    fn oracle_unreserve(&mut self, id: TerminalId) {
        if self.ended.is_some() {
            return;
        }
        if matches!(
            self.slots.get(&id),
            Some(OracleSlot::Starting | OracleSlot::Abandoned)
        ) {
            let removed = self.slots.remove(&id);
            assert!(matches!(
                removed,
                Some(OracleSlot::Starting | OracleSlot::Abandoned)
            ));
            self.oracle_end_if_empty();
        }
    }

    fn op_reserve(&mut self, rng: &mut Rng) {
        let result = self.mux.reserve_terminal();
        if self.ended.is_some() {
            assert_eq!(
                result.err().expect("ended refuses").code(),
                Code::Unavailable
            );
            return;
        }
        if self.slots.len() == TERMINALS_MAX {
            assert_eq!(
                result.err().expect("full refuses").code(),
                Code::ResourceExhausted
            );
            return;
        }
        let (reserved, asker) = result.expect("reserve succeeds within TERMINALS_MAX");
        let key = self.register_reserved(&reserved);
        if rng.next_usize(3) != 0 {
            self.record_asker(key, asker);
        } else {
            assert_eq!(asker.answered(), key);
        }
        self.record_in_flight(key, reserved);
    }

    fn place_reserved(&mut self, reserved: Reserved, ends: Ends, rng: &mut Rng) -> bool {
        let key = reserved.key();
        let tag = fuzz_tag(rng);
        let size = fuzz_size(rng);
        let cwd = fuzz_cwd(rng);
        let pid = self.next_process_id();
        let (control, placing, stand_in, placement) = self.wake.terminal(size);
        let terminal = Terminal::running(key, tag.clone(), size, cwd.clone(), pid, ends, control);
        let result = reserved.place(Ok((terminal, placing)));
        if self.ended.is_some() {
            assert_eq!(
                result.expect_err("ended mux refuses place").code(),
                Code::Unavailable
            );
            assert_eq!(placement.take(), PlacedState::Dropped);
            return false;
        }
        match self.slots.get(&key.id) {
            Some(OracleSlot::Starting) => {
                assert_eq!(result.expect("starting slot places cleanly"), key);
                assert_eq!(placement.take(), PlacedState::Signalled);
                let previous = self.slots.insert(
                    key.id,
                    OracleSlot::Placed(Box::new(OraclePlaced {
                        key,
                        tag,
                        size,
                        title: String::new(),
                        cwd,
                        program: OracleProgram::Runs {
                            pid,
                            ends,
                            foreground: None,
                            ran: None,
                            statuses: ProgramStatuses::default(),
                            resumes: None,
                            last_input_at: None,
                        },
                        stand_in,
                    })),
                );
                assert!(matches!(previous, Some(OracleSlot::Starting)));
                self.placed_terminal = Some(
                    self.placed_terminal
                        .map_or(key.id, |placed| placed.max(key.id)),
                );
                self.empty = OracleEmpty::Ends;
                true
            }
            Some(OracleSlot::Abandoned) => {
                assert_eq!(
                    result.expect_err("abandoned slot cancels place").code(),
                    Code::Cancelled
                );
                assert_eq!(placement.take(), PlacedState::Dropped);
                self.oracle_unreserve(key.id);
                false
            }
            Some(OracleSlot::Placed(_)) | None => {
                unreachable!("in-flight reservation must be Starting or Abandoned");
            }
        }
    }

    fn op_place_success(&mut self, rng: &mut Rng) {
        let keys: Vec<TerminalKey> = self.in_flight.keys().copied().collect();
        if keys.is_empty() {
            return;
        }
        let key = keys[rng.next_usize(keys.len())];
        let reserved = self
            .in_flight
            .remove(&key)
            .expect("selected in-flight key exists");
        let ends = if rng.next_usize(2) == 0 {
            Ends::Holds
        } else {
            Ends::Closes
        };
        if self.place_reserved(reserved, ends, rng)
            && rng.next_usize(2) == 0
            && let Some(asker) = self.askers.remove(&key)
        {
            assert_eq!(asker.answered(), key);
        }
    }

    fn op_place_failure(&mut self, rng: &mut Rng) {
        let keys: Vec<TerminalKey> = self.in_flight.keys().copied().collect();
        if keys.is_empty() {
            return;
        }
        let key = keys[rng.next_usize(keys.len())];
        let reserved = self
            .in_flight
            .remove(&key)
            .expect("selected in-flight key exists");
        let refusal = reserved
            .place(Err(Status::failed_precondition("stand-in start failed")))
            .expect_err("failed stand-in start refuses place");
        assert_eq!(refusal.code(), Code::FailedPrecondition);
        self.oracle_unreserve(key.id);
    }

    fn op_drop_reserved(&mut self, rng: &mut Rng) {
        let keys: Vec<TerminalKey> = self.in_flight.keys().copied().collect();
        if keys.is_empty() {
            return;
        }
        let key = keys[rng.next_usize(keys.len())];
        let reserved = self
            .in_flight
            .remove(&key)
            .expect("selected in-flight key exists");
        drop(reserved);
        self.oracle_unreserve(key.id);
    }

    fn op_abandon_asker(&mut self, rng: &mut Rng) {
        let keys: Vec<TerminalKey> = self.askers.keys().copied().collect();
        if keys.is_empty() {
            return;
        }
        let key = keys[rng.next_usize(keys.len())];
        let asker = self.askers.remove(&key).expect("selected asker exists");
        drop(asker);
        if self.ended.is_some() {
            return;
        }
        match self.slots.get_mut(&key.id) {
            Some(slot @ OracleSlot::Starting) => *slot = OracleSlot::Abandoned,
            Some(OracleSlot::Placed(placed)) => {
                assert_eq!(placed.key, key);
                assert!(self.oracle_close(key.id));
            }
            Some(OracleSlot::Abandoned) => unreachable!("asker is abandoned once"),
            None => {}
        }
    }

    fn op_answer_asker(&mut self, rng: &mut Rng) {
        let keys: Vec<TerminalKey> = self.askers.keys().copied().collect();
        if keys.is_empty() {
            return;
        }
        let key = keys[rng.next_usize(keys.len())];
        let asker = self.askers.remove(&key).expect("selected asker exists");
        assert_eq!(asker.answered(), key);
    }

    fn op_close_terminal(&mut self, rng: &mut Rng) {
        let key = self.pick_terminal_key(rng);
        let result = self.mux.close_terminal(key);
        let matches = self.ended.is_none()
            && matches!(
                self.slots.get(&key.id),
                Some(OracleSlot::Placed(placed)) if placed.key == key
            );
        if matches {
            result.expect("placed terminal closes");
            assert!(self.oracle_close(key.id));
        } else {
            assert_eq!(
                result.expect_err("unplaced terminal refuses close").code(),
                Code::NotFound
            );
        }
    }

    fn op_lost(&mut self, rng: &mut Rng) {
        let id = self.pick_terminal_id(rng);
        let was_placed =
            self.ended.is_none() && matches!(self.slots.get(&id), Some(OracleSlot::Placed(_)));
        self.mux.lost(id);
        assert_eq!(self.oracle_close(id), was_placed);
    }

    fn op_size_terminal(&mut self, rng: &mut Rng) {
        let key = self.pick_terminal_key(rng);
        let size = fuzz_size(rng);
        let result = self.mux.size_terminal(key, size);
        if self.ended.is_none()
            && let Some(OracleSlot::Placed(placed)) = self.slots.get_mut(&key.id)
            && placed.key == key
        {
            result.expect("placed terminal resizes");
            placed.size = size;
        } else {
            assert_eq!(
                result.expect_err("unplaced terminal refuses resize").code(),
                Code::NotFound
            );
        }
    }

    fn op_titled(&mut self, rng: &mut Rng) {
        let id = self.pick_terminal_id(rng);
        let update = match rng.next_usize(3) {
            0 => MetaUpdate::Title(fuzz_title(rng)),
            1 => MetaUpdate::Cwd(fuzz_cwd(rng)),
            _ => MetaUpdate::Both {
                title: fuzz_title(rng),
                cwd: fuzz_cwd(rng),
            },
        };
        self.mux.titled(id, update.clone());
        if self.ended.is_none()
            && let Some(OracleSlot::Placed(placed)) = self.slots.get_mut(&id)
            && matches!(placed.program, OracleProgram::Runs { .. })
        {
            match update {
                MetaUpdate::Title(title) => placed.title = title,
                MetaUpdate::Cwd(cwd) => placed.cwd = cwd,
                MetaUpdate::Both { title, cwd } => {
                    placed.title = title;
                    placed.cwd = cwd;
                }
            }
        }
    }

    fn op_looked(&mut self, rng: &mut Rng) {
        let id = self.pick_terminal_id(rng);
        let foreground = if rng.next_usize(2) == 0 {
            self.sample_foreground.clone()
        } else {
            None
        };
        let ran = fuzz_doing(rng);
        self.mux.looked(id, foreground.clone(), ran.clone());
        if self.ended.is_none()
            && let Some(OracleSlot::Placed(placed)) = self.slots.get_mut(&id)
            && let OracleProgram::Runs {
                foreground: foreground_slot,
                ran: ran_slot,
                ..
            } = &mut placed.program
        {
            *foreground_slot = foreground;
            *ran_slot = ran;
        }
    }

    fn op_program_statuses(&mut self, rng: &mut Rng) {
        let id = self.pick_terminal_id(rng);
        let statuses = fuzz_program_statuses(rng);
        self.mux.program_statuses(id, statuses.clone());
        if self.ended.is_none()
            && let Some(OracleSlot::Placed(placed)) = self.slots.get_mut(&id)
            && let OracleProgram::Runs { statuses: slot, .. } = &mut placed.program
        {
            *slot = statuses;
        }
    }

    fn op_program_resumes(&mut self, rng: &mut Rng) {
        let id = self.pick_terminal_id(rng);
        let resumes = fuzz_terminal_resumes(rng);
        self.mux.program_resumes(id, resumes.clone());
        if self.ended.is_none()
            && let Some(OracleSlot::Placed(placed)) = self.slots.get_mut(&id)
            && let OracleProgram::Runs { resumes: slot, .. } = &mut placed.program
        {
            *slot = resumes.map(Box::new);
        }
    }

    fn op_input_seen(&mut self, rng: &mut Rng) {
        let id = self.pick_terminal_id(rng);
        let at = UNIX_EPOCH + Duration::from_secs(u64::from(rng.next_u8()));
        self.mux.input_seen(id, at);
        if self.ended.is_none()
            && let Some(OracleSlot::Placed(placed)) = self.slots.get_mut(&id)
            && let OracleProgram::Runs { last_input_at, .. } = &mut placed.program
        {
            *last_input_at = Some(at);
        }
    }

    fn op_ended(&mut self, rng: &mut Rng) {
        let id = self.pick_terminal_id(rng);
        let exit = if rng.next_usize(2) == 0 {
            Exit::Code(i32::try_from(rng.next_usize(4)).expect("exit code fits in i32"))
        } else {
            Exit::Signal(i32::try_from(rng.next_usize(15) + 1).expect("exit signal fits in i32"))
        };
        let statuses = fuzz_ended_program_statuses(rng);
        let final_meta = FinalMeta {
            title: (rng.next_usize(2) == 0).then(|| fuzz_title(rng)),
            cwd: (rng.next_usize(2) == 0).then(|| fuzz_cwd(rng)),
        };
        let after = self
            .mux
            .ended(id, exit, statuses.clone(), final_meta.clone());
        if self.ended.is_some() {
            assert_eq!(after, AfterExit::Closed);
            return;
        }
        let Some(OracleSlot::Placed(placed)) = self.slots.get_mut(&id) else {
            assert_eq!(after, AfterExit::Closed);
            return;
        };
        match placed.program {
            OracleProgram::Runs {
                ends: Ends::Closes, ..
            } => {
                assert_eq!(after, AfterExit::Closed);
                assert!(self.oracle_close(id));
            }
            OracleProgram::Runs {
                ends: Ends::Holds, ..
            } => {
                assert_eq!(after, AfterExit::Holds);
                if let Some(title) = final_meta.title {
                    placed.title = title;
                }
                if let Some(cwd) = final_meta.cwd {
                    placed.cwd = cwd;
                }
                placed.program = OracleProgram::Ended { exit, statuses };
            }
            OracleProgram::Ended { .. } => {
                assert_eq!(after, AfterExit::Holds);
            }
        }
    }

    fn op_view(&mut self, rng: &mut Rng) {
        let colours = fuzz_colours(rng);
        let runs_in = if rng.next_usize(2) == 0 {
            None
        } else {
            Some(self.pick_terminal_key(rng))
        };
        let scroll_frames = rng.next_usize(2) == 1;
        let greeting = Greeting {
            colours,
            runs_in,
            scroll_frames,
            client_session_id: None,
        };
        let (out, going) = viewer_channel();
        let (gone, let_go) = oneshot::channel();
        let result = self.mux.view(greeting, out, gone);
        if self.ended.is_some() {
            assert_eq!(
                result.expect_err("ended mux refuses view").code(),
                Code::Unavailable
            );
            return;
        }
        if self.viewers.len() == CLIENTS_MAX {
            assert_eq!(
                result.expect_err("full viewers refuses view").code(),
                Code::ResourceExhausted
            );
            return;
        }
        let client = result.expect("view succeeds within CLIENTS_MAX");
        if let Some(last) = self.last_client {
            assert!(client > last, "viewer client ids strictly increase");
        }
        self.last_client = Some(client);
        let previous = self.viewers.insert(
            client,
            OracleViewer {
                colours,
                scroll_frames,
                runs_in,
                shows: BTreeMap::new(),
                going,
                let_go,
                expected_closed: Vec::new(),
            },
        );
        assert!(previous.is_none());
        self.record_client(client);
    }

    fn op_show(&mut self, rng: &mut Rng) {
        let client = self.pick_client_id(rng);
        let count = rng.next_usize(SHOW_SUBSET_MAX + 1);
        let mut keys = BTreeSet::new();
        for _ in 0..count {
            keys.insert(self.pick_terminal_key(rng));
        }
        if let Some(viewer) = self.viewers.get(&client)
            && let Some(runs_in) = viewer.runs_in
            && rng.next_usize(4) == 0
            && keys.len() < SHOWN_MAX
        {
            keys.insert(runs_in);
        }
        let shown_keys = ShownKeys::try_from_set(keys).expect("fuzz shown keys fit in SHOWN_MAX");
        let result = self.mux.show(client, &shown_keys);
        if self.ended.is_some() {
            assert_eq!(
                result.expect_err("ended mux refuses show").code(),
                Code::NotFound
            );
            return;
        }
        let Some(viewer) = self.viewers.get(&client) else {
            assert_eq!(
                result.expect_err("missing viewer refuses show").code(),
                Code::NotFound
            );
            return;
        };
        if let Some(runs_in) = viewer.runs_in
            && shown_keys.contains(&runs_in)
        {
            assert_eq!(
                result
                    .expect_err("showing own runs_in terminal refuses show")
                    .code(),
                Code::FailedPrecondition
            );
            return;
        }
        let existing_shows = viewer.shows.clone();
        let gone = result.expect("valid show succeeds");
        for status in &gone {
            assert_eq!(status.code(), Code::NotFound);
        }
        let mut now = BTreeMap::new();
        let mut expected_gone = 0usize;
        for &key in shown_keys.iter() {
            let placed = matches!(
                self.slots.get(&key.id),
                Some(OracleSlot::Placed(placed)) if placed.key == key
            );
            if placed {
                let came = existing_shows
                    .get(&key)
                    .copied()
                    .unwrap_or_else(|| self.next_arrival());
                now.insert(key, came);
            } else {
                expected_gone += 1;
            }
        }
        assert_eq!(gone.len(), expected_gone);
        self.viewers.get_mut(&client).expect("checked above").shows = now;
    }

    fn op_typed(&mut self, rng: &mut Rng) {
        let client = self.pick_client_id(rng);
        let key = if let Some(viewer) = self.viewers.get(&client)
            && !viewer.shows.is_empty()
            && rng.next_usize(2) == 0
        {
            let shown: Vec<TerminalKey> = viewer.shows.keys().copied().collect();
            shown[rng.next_usize(shown.len())]
        } else {
            self.pick_terminal_key(rng)
        };
        let result = self.mux.typed(client, key, None);
        if self.ended.is_some() {
            assert_eq!(result.err().expect("ended refuses").code(), Code::NotFound);
            return;
        }
        let Some(viewer) = self.viewers.get(&client) else {
            assert_eq!(
                result.err().expect("missing client refuses").code(),
                Code::NotFound
            );
            return;
        };
        if !viewer.shows.contains_key(&key) {
            assert_eq!(
                result.err().expect("unshown terminal refuses").code(),
                Code::FailedPrecondition
            );
            return;
        }
        let sender = result.expect("shown terminal accepts typed input");
        let Some(OracleSlot::Placed(placed)) = self.slots.get(&key.id) else {
            unreachable!("shown terminal is placed in oracle");
        };
        assert_eq!(placed.key, key);
        assert!(placed.stand_in.matches_sender(&sender));
    }

    fn op_terminal_lookup(&mut self, rng: &mut Rng) {
        let key = self.pick_terminal_key(rng);
        let result = self.mux.terminal(key);
        if self.ended.is_none()
            && let Some(OracleSlot::Placed(placed)) = self.slots.get(&key.id)
            && placed.key == key
        {
            let sender = result.expect("placed terminal lookup succeeds");
            assert!(placed.stand_in.matches_sender(&sender));
        } else {
            assert_eq!(
                result.err().expect("missing terminal lookup fails").code(),
                Code::NotFound
            );
        }
    }

    fn op_unview(&mut self, rng: &mut Rng) {
        let client = self.pick_client_id(rng);
        self.mux.unview(client);
        if let Some(viewer) = self.viewers.remove(&client) {
            self.record_disconnected_viewer(viewer.let_go);
        }
        assert!(!self.viewers.contains_key(&client));
    }

    fn op_end_if_unused(&mut self) {
        self.mux.end_if_unused();
        if self.ended.is_none() {
            self.empty = OracleEmpty::Ends;
            self.oracle_end_if_empty();
        }
        if self.ended.is_none() {
            assert_eq!(self.empty, OracleEmpty::Ends);
            assert!(!self.slots.is_empty());
        }
    }

    fn op_end_unreached(&mut self) {
        let closed_count = self.mux.end_unreached(self.unreached.clone());
        if self.ended.is_some() {
            assert_eq!(closed_count, None);
            return;
        }
        assert!(self.slots.len() <= TERMINALS_MAX);
        assert_eq!(closed_count, Some(self.slots.len()));
        let slots = std::mem::take(&mut self.slots);
        for slot in slots.into_values() {
            if let OracleSlot::Placed(placed) = slot {
                self.record_closed_stand_in(placed.stand_in);
            }
        }
        self.ended = Some(Ending::Unreached(self.unreached.clone()));
        self.disconnect_all_viewers();
    }

    fn expected_listing(&self) -> api::Listing {
        if self.ended.is_some() {
            return api::Listing::default();
        }
        let mut terminals = Vec::new();
        for slot in self.slots.values() {
            let OracleSlot::Placed(placed) = slot else {
                continue;
            };
            let program = match &placed.program {
                OracleProgram::Runs {
                    pid,
                    foreground,
                    ran,
                    statuses,
                    resumes,
                    last_input_at,
                    ..
                } => {
                    let viewers = u32::try_from(
                        self.viewers
                            .values()
                            .filter(|viewer| viewer.shows.contains_key(&placed.key))
                            .count(),
                    )
                    .expect("viewer count fits u32");
                    api::terminal::Program::Runs(api::Running {
                        pid: pid.get(),
                        foreground: foreground.as_ref().map(Foreground::said),
                        ran: ran.as_ref().map(Doing::to_mux),
                        resumes: resumes.as_deref().map(TerminalResumes::to_mux),
                        statuses: statuses.to_mux(),
                        viewers,
                        last_input_at: last_input_at.map(Into::into),
                    })
                }
                OracleProgram::Ended { exit, statuses } => {
                    let mut ended = exit.said();
                    ended.statuses = statuses.to_ended_mux();
                    api::terminal::Program::Ended(ended)
                }
            };
            terminals.push(api::Terminal {
                key: Some(placed.key.said()),
                tag: placed.tag.said(),
                size: Some(placed.size.said()),
                title: placed.title.clone(),
                cwd: placed.cwd.as_str().to_owned(),
                program: Some(program),
            });
        }
        assert!(terminals.len() <= TERMINALS_MAX);
        let placed_up_to = match self.placed_terminal {
            None => 0,
            Some(placed) => {
                let lowest_starting = self
                    .slots
                    .iter()
                    .find_map(|(&id, slot)| matches!(slot, OracleSlot::Starting).then_some(id));
                match lowest_starting {
                    Some(starting) => placed.said().min(starting.said() - 1),
                    None => placed.said(),
                }
            }
        };
        api::Listing {
            terminals,
            placed_up_to,
        }
    }

    fn verify(&mut self) {
        assert!(self.slots.len() <= TERMINALS_MAX);
        assert!(self.viewers.len() <= CLIENTS_MAX);
        assert!(self.in_flight.len() <= TERMINALS_MAX);
        assert!(self.askers.len() <= ASKERS_MAX);
        let expected_listing = self.expected_listing();
        let actual_listing = self.mux.listing();
        assert_eq!(actual_listing, expected_listing);

        let expected_listed = match &self.ended {
            Some(ending) => Listed::Ended(ending.clone()),
            None => Listed::Holds(expected_listing),
        };
        let should_change = expected_listed != self.last_listed;
        assert_eq!(
            self.watched.has_changed().expect("watch sender stays live"),
            should_change,
            "watch notification matches whether Listed actually changed"
        );
        let actual_listed = self.watched.borrow_and_update().clone();
        assert_eq!(actual_listed, expected_listed);
        self.last_listed = actual_listed;

        let mut expected_by_terminal: BTreeMap<
            TerminalKey,
            Vec<(ClientId, Colours, bool, Arrival)>,
        > = BTreeMap::new();
        let mut seen_came = BTreeSet::new();
        for (&client, viewer) in &mut self.viewers {
            assert!(
                matches!(
                    viewer.let_go.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ),
                "live viewer {client} keeps its let_go handle open"
            );
            assert!(viewer.shows.len() <= SHOWN_MAX);
            if let Some(runs_in) = viewer.runs_in {
                assert!(!viewer.shows.contains_key(&runs_in));
            }
            let mut got_closed = Vec::new();
            for _ in 0..CLIENT_MESSAGES {
                let Ok(outgoing) = viewer.going.try_recv() else {
                    break;
                };
                let message = outgoing.into_message().expect("closed notice is Ok");
                let Some(api::to_viewer::Event::Closed(api::Closed { terminal })) = message.event
                else {
                    panic!("unexpected viewer event in model fuzz: {message:?}");
                };
                let key = TerminalKey::parse("terminal", terminal).expect("closed key is valid");
                got_closed.push(key);
            }
            assert!(
                matches!(viewer.going.try_recv(), Err(MpscTryRecvError::Empty)),
                "live viewer {client}'s channel is drained and stays open"
            );
            assert_eq!(got_closed, viewer.expected_closed);
            viewer.expected_closed.clear();

            for (&key, &came) in &viewer.shows {
                let last_arrival = self
                    .last_arrival
                    .expect("shown terminal has a last arrival");
                assert!(came <= last_arrival);
                assert!(
                    seen_came.insert(came),
                    "viewer arrival numbers are globally unique"
                );
                expected_by_terminal.entry(key).or_default().push((
                    client,
                    viewer.colours,
                    viewer.scroll_frames,
                    came,
                ));
            }
        }

        for slot in self.slots.values() {
            let OracleSlot::Placed(placed) = slot else {
                continue;
            };
            assert!(!placed.stand_in.is_closed());
            let wanted = placed.stand_in.wanted();
            assert_eq!(wanted.size, placed.size);
            let actual_viewers: Vec<(ClientId, Colours, bool, Arrival)> = wanted
                .viewers
                .iter()
                .map(|viewer| {
                    (
                        viewer.client,
                        viewer.colours,
                        viewer.scroll_frames,
                        viewer.came,
                    )
                })
                .collect();
            let expected_viewers = expected_by_terminal.remove(&placed.key).unwrap_or_default();
            assert_eq!(actual_viewers, expected_viewers);
        }
        assert!(expected_by_terminal.is_empty());

        for stand_in in &self.closed_stand_ins {
            assert!(stand_in.is_closed());
        }
        for let_go in &mut self.disconnected_let_go {
            assert!(
                matches!(let_go.try_recv(), Err(oneshot::error::TryRecvError::Closed)),
                "disconnected viewer's let_go channel is closed"
            );
        }
    }

    fn run_op(&mut self, op: Op, rng: &mut Rng) {
        match op {
            Op::Reserve => self.op_reserve(rng),
            Op::PlaceSuccess => self.op_place_success(rng),
            Op::PlaceFailure => self.op_place_failure(rng),
            Op::DropReserved => self.op_drop_reserved(rng),
            Op::AbandonAsker => self.op_abandon_asker(rng),
            Op::AnswerAsker => self.op_answer_asker(rng),
            Op::CloseTerminal => self.op_close_terminal(rng),
            Op::Lost => self.op_lost(rng),
            Op::SizeTerminal => self.op_size_terminal(rng),
            Op::Titled => self.op_titled(rng),
            Op::Looked => self.op_looked(rng),
            Op::ProgramStatuses => self.op_program_statuses(rng),
            Op::ProgramResumes => self.op_program_resumes(rng),
            Op::InputSeen => self.op_input_seen(rng),
            Op::Ended => self.op_ended(rng),
            Op::View => self.op_view(rng),
            Op::Show => self.op_show(rng),
            Op::Typed => self.op_typed(rng),
            Op::TerminalLookup => self.op_terminal_lookup(rng),
            Op::Unview => self.op_unview(rng),
            Op::EndIfUnused => self.op_end_if_unused(),
            Op::EndUnreached => self.op_end_unreached(),
        }
    }
}

fn op_name(op: Op) -> &'static str {
    match op {
        Op::Reserve => "Reserve",
        Op::PlaceSuccess => "PlaceSuccess",
        Op::PlaceFailure => "PlaceFailure",
        Op::DropReserved => "DropReserved",
        Op::AbandonAsker => "AbandonAsker",
        Op::AnswerAsker => "AnswerAsker",
        Op::CloseTerminal => "CloseTerminal",
        Op::Lost => "Lost",
        Op::SizeTerminal => "SizeTerminal",
        Op::Titled => "Titled",
        Op::Looked => "Looked",
        Op::ProgramStatuses => "ProgramStatuses",
        Op::ProgramResumes => "ProgramResumes",
        Op::InputSeen => "InputSeen",
        Op::Ended => "Ended",
        Op::View => "View",
        Op::Show => "Show",
        Op::Typed => "Typed",
        Op::TerminalLookup => "TerminalLookup",
        Op::Unview => "Unview",
        Op::EndIfUnused => "EndIfUnused",
        Op::EndUnreached => "EndUnreached",
    }
}

fn wrong_made(made: Made) -> Made {
    let shifted = made.nanos().wrapping_add(1).max(1);
    let wrong = Made::from_nanos(shifted);
    assert_ne!(wrong, made);
    wrong
}

fn synthetic_key(rng: &mut Rng) -> TerminalKey {
    let raw_id = u32::try_from(rng.next_usize(16) + 1).expect("synthetic terminal id fits in u32");
    let id = TerminalId::parse("terminal", raw_id).expect("non-zero id");
    let made = Made::from_nanos(1_700_000_000_000_000_000 + u64::from(raw_id));
    TerminalKey { id, made }
}

fn synthetic_client(rng: &mut Rng) -> ClientId {
    let mut last = None;
    let steps = rng.next_usize(SYNTHETIC_CLIENT_STEPS_MAX) + 1;
    assert!(steps >= 1);
    assert!(steps <= SYNTHETIC_CLIENT_STEPS_MAX);
    let mut id = ClientId::next(&mut last);
    for _ in 1..steps {
        id = ClientId::next(&mut last);
    }
    id
}

fn fuzz_size(rng: &mut Rng) -> Size {
    let columns = u16::try_from(rng.next_usize(160) + 1).expect("fuzz columns fit in u16");
    let rows = u16::try_from(rng.next_usize(60) + 1).expect("fuzz rows fit in u16");
    Size::new(columns, rows).expect("fuzz size is within 1..=SIDE_MAX")
}

fn fuzz_tag(rng: &mut Rng) -> Tag {
    let raw = TAGS[rng.next_usize(TAGS.len())];
    Tag::parse(raw.to_vec()).expect("fuzz tag is valid")
}

fn fuzz_title(rng: &mut Rng) -> String {
    TITLES[rng.next_usize(TITLES.len())].to_owned()
}

fn fuzz_cwd(rng: &mut Rng) -> AbsoluteCwd {
    let raw = CWDS[rng.next_usize(CWDS.len())];
    AbsoluteCwd::of_path(raw.to_owned()).expect("fuzz cwd is absolute")
}

fn fuzz_colours(rng: &mut Rng) -> Colours {
    let pick_rgb = |rng: &mut Rng| {
        (rng.next_usize(2) == 0).then(|| RgbColor {
            r: rng.next_u8(),
            g: rng.next_u8(),
            b: rng.next_u8(),
        })
    };
    Colours {
        foreground: pick_rgb(rng),
        background: pick_rgb(rng),
    }
}

fn fuzz_time(rng: &mut Rng) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000 + u64::from(rng.next_u8()))
}

fn fuzz_doing(rng: &mut Rng) -> Option<Doing> {
    match rng.next_usize(5) {
        0 => None,
        1 => Some(Doing::Ready),
        2 => Some(Doing::Going {
            command: None,
            since: fuzz_time(rng),
            front: Front::Working,
        }),
        3 => Some(Doing::Ended {
            command: None,
            at: fuzz_time(rng),
            ending: Some(ShellEnding::Exited(0)),
            took: Duration::from_millis(50),
        }),
        _ => Some(Doing::Stopped {
            command: None,
            at: fuzz_time(rng),
        }),
    }
}

fn fuzz_program_statuses(rng: &mut Rng) -> ProgramStatuses {
    let make_status = |rng: &mut Rng| {
        let phase = match rng.next_usize(4) {
            0 => ProgramPhase::Idle,
            1 => ProgramPhase::Working {
                progress: Progress::new(
                    u8::try_from(rng.next_usize(101)).expect("progress fits in u8"),
                ),
            },
            2 => ProgramPhase::Done {
                message: Message::from_raw_bytes(b"done"),
            },
            _ => ProgramPhase::Blocked {
                kind: Some(OscBlockedKind::Question),
                message: Message::from_raw_bytes(b"wait"),
            },
        };
        ProgramStatus {
            phase,
            app: Some(AppName::parse("agent").expect("fuzz app name is valid")),
            title: Title::from_raw_bytes(b"step"),
            at: Some(fuzz_time(rng)),
        }
    };
    let root = (rng.next_usize(2) == 0).then(|| make_status(rng));
    let count = rng.next_usize(FUZZ_STATUS_CHILDREN_MAX + 1);
    let mut children = Vec::with_capacity(count);
    for index in 0..count {
        let id = ChildId::parse(&format!("sub{index}")).expect("child id is valid");
        children.push(ChildProgramStatus {
            id,
            status: make_status(rng),
        });
    }
    ProgramStatuses::new(root, children).expect("fuzz program statuses are valid")
}

fn fuzz_ended_program_statuses(rng: &mut Rng) -> EndedProgramStatuses {
    let make_ended = |rng: &mut Rng| {
        let phase = match rng.next_usize(2) {
            0 => TerminalPhase::Done {
                message: Message::from_raw_bytes(b"ok"),
            },
            _ => TerminalPhase::Error {
                message: Message::from_raw_bytes(b"err"),
            },
        };
        EndedProgramStatus {
            phase,
            app: Some(AppName::parse("agent").expect("fuzz app name is valid")),
            title: Title::from_raw_bytes(b"end"),
            at: Some(fuzz_time(rng)),
        }
    };
    let root = (rng.next_usize(2) == 0).then(|| make_ended(rng));
    let count = rng.next_usize(FUZZ_ENDED_STATUS_CHILDREN_MAX + 1);
    let mut children = Vec::with_capacity(count);
    for index in 0..count {
        let id = ChildId::parse(&format!("end{index}")).expect("child id is valid");
        children.push(EndedChildProgramStatus {
            id,
            status: make_ended(rng),
        });
    }
    EndedProgramStatuses::new(root, children).expect("fuzz ended program statuses are valid")
}

fn fuzz_terminal_resumes(rng: &mut Rng) -> Option<TerminalResumes> {
    if rng.next_usize(2) == 0 {
        return None;
    }
    let make_record = |pid: u32| {
        ResumeRecord::new(
            ProcessPid::new(pid).expect("non-zero pid"),
            ProcStart::parse("100".to_owned()).expect("valid proc start"),
            1000,
            ProcessName::parse("nvim".to_owned()).expect("valid process name"),
            None,
            None,
            ProcessPlacement::ShellHosted,
            ResumeArgv::parse(vec!["nvim".to_owned(), "lib.rs".to_owned()]).expect("valid argv"),
            Some(ResumeCwdSource::Explicit(
                ResumeCwd::parse("/tmp").expect("valid cwd"),
            )),
            ReportedAt::from_parts(1_700_000_000, 0).expect("valid reported_at"),
        )
    };
    let chosen = make_record(500 + u32::from(rng.next_u8()));
    let others = if rng.next_usize(2) == 0 {
        vec![make_record(900 + u32::from(rng.next_u8()))]
    } else {
        Vec::new()
    };
    Some(TerminalResumes::new(chosen, others).expect("terminal resumes is valid"))
}

fn make_unreached() -> Unreached {
    let folder = tempfile::tempdir().expect("tempdir created");
    let path = folder.path().join("socket");
    let (_listener, bound) = socket::bind(&path).expect("socket bound");
    fs::remove_file(&path).expect("socket removed");
    let Found::Lost(unreached) = bound.found().expect("socket checked") else {
        panic!("a removed socket is lost");
    };
    unreached
}

fn sample_foreground() -> Option<Foreground> {
    let pid = ProcessId::new(std::process::id())?;
    let argv = process::argv(pid)?;
    Some(Foreground { pid, argv })
}

fn drive_walk(seed: u64, steps: usize, unreached: &Unreached, foreground: Option<&Foreground>) {
    assert!(steps > 0);
    assert!(steps <= STEPS_MAX);
    let mut rng = Rng::new(seed);
    let mut harness = Harness::new(unreached.clone(), foreground.cloned());
    let mut post_end_steps = 0usize;
    let mut guard = SeedGuard {
        kind: SeedGuardKind::Walk,
        seed,
        step: 0,
        steps,
        op: "init",
    };

    harness.verify();
    for step in 0..steps {
        if harness.ended.is_some() {
            if post_end_steps >= STEPS_POST_END_MAX {
                harness.in_flight.clear();
                harness.askers.clear();
                harness = Harness::new(unreached.clone(), foreground.cloned());
                harness.verify();
                post_end_steps = 0;
            } else {
                post_end_steps += 1;
            }
        }
        let op = if rng.next_usize(120) == 0 {
            Op::EndUnreached
        } else {
            OP_WEIGHTS[rng.next_usize(OP_WEIGHTS.len())]
        };
        guard.step = step;
        guard.op = op_name(op);
        harness.run_op(op, &mut rng);
        harness.verify();
    }
    guard.op = "teardown";
    harness.in_flight.clear();
    harness.askers.clear();
}

fn drive_capacity(seed: u64, unreached: &Unreached) {
    let mut rng = Rng::new(seed);
    let mut harness = Harness::new(unreached.clone(), None);
    let total_steps = TERMINALS_MAX + CLIENTS_MAX + 2 * CAPACITY_DRAIN_COUNT;
    let mut guard = SeedGuard {
        kind: SeedGuardKind::Capacity,
        seed,
        step: 0,
        steps: total_steps,
        op: "capacity_init",
    };

    for step in 0..TERMINALS_MAX {
        guard.step = step;
        guard.op = "capacity_fill_terminals";
        let (reserved, asker) = harness
            .mux
            .reserve_terminal()
            .expect("reserve within TERMINALS_MAX");
        let key = harness.register_reserved(&reserved);
        assert_eq!(asker.answered(), key);
        let place_now = rng.next_usize(4) != 0;
        if place_now {
            let placed = harness.place_reserved(reserved, Ends::Holds, &mut rng);
            assert!(placed, "fresh capacity slot places cleanly");
        } else {
            harness.record_in_flight(key, reserved);
        }
    }

    guard.op = "capacity_overflow_terminal";
    assert_eq!(harness.slots.len(), TERMINALS_MAX);
    assert_eq!(
        harness
            .mux
            .reserve_terminal()
            .err()
            .expect("reserve at TERMINALS_MAX fails")
            .code(),
        Code::ResourceExhausted
    );

    for step in 0..CLIENTS_MAX {
        guard.step = TERMINALS_MAX + step;
        guard.op = "capacity_fill_viewers";
        harness.op_view(&mut rng);
    }

    guard.op = "capacity_overflow_viewer";
    assert_eq!(harness.viewers.len(), CLIENTS_MAX);
    harness.op_view(&mut rng);

    guard.op = "capacity_show_all_placed";
    let mut placed: BTreeSet<TerminalKey> = harness.placed_keys().into_iter().collect();
    assert!(placed.len() <= SHOWN_MAX);
    let &first_client = harness
        .viewers
        .keys()
        .next()
        .expect("capacity test filled CLIENTS_MAX viewers");
    let runs_in = harness
        .viewers
        .get(&first_client)
        .expect("first client exists")
        .runs_in;
    if let Some(runs_in) = runs_in
        && placed.contains(&runs_in)
    {
        let with_self =
            ShownKeys::try_from_set(placed.clone()).expect("placed terminals fit in SHOWN_MAX");
        assert_eq!(
            harness
                .mux
                .show(first_client, &with_self)
                .expect_err("showing own runs_in terminal fails")
                .code(),
            Code::FailedPrecondition
        );
        placed.remove(&runs_in);
    }
    let shown_keys =
        ShownKeys::try_from_set(placed.clone()).expect("placed terminals fit in SHOWN_MAX");
    let gone = harness
        .mux
        .show(first_client, &shown_keys)
        .expect("showing all placed terminals succeeds");
    assert!(gone.is_empty());
    let mut shows = BTreeMap::new();
    for key in &placed {
        let came = harness.next_arrival();
        shows.insert(*key, came);
    }
    harness
        .viewers
        .get_mut(&first_client)
        .expect("first client exists")
        .shows = shows;

    guard.op = "capacity_verify_full";
    harness.verify();

    guard.op = "capacity_drain";
    for offset in 0..CAPACITY_DRAIN_COUNT {
        guard.step = TERMINALS_MAX + CLIENTS_MAX + offset;
        let placed = harness.placed_keys();
        let drop_in_flight =
            !harness.in_flight.is_empty() && (placed.is_empty() || rng.next_usize(2) == 0);
        if drop_in_flight {
            harness.op_drop_reserved(&mut rng);
        } else {
            let &key = placed
                .first()
                .expect("capacity drain has a remaining in-flight or placed slot");
            harness
                .mux
                .close_terminal(key)
                .expect("placed capacity terminal closes");
            assert!(harness.oracle_close(key.id));
        }
    }
    assert_eq!(harness.slots.len(), TERMINALS_MAX - CAPACITY_DRAIN_COUNT);

    guard.op = "capacity_refill";
    for offset in 0..CAPACITY_DRAIN_COUNT {
        guard.step = TERMINALS_MAX + CLIENTS_MAX + CAPACITY_DRAIN_COUNT + offset;
        harness.op_reserve(&mut rng);
    }
    assert_eq!(harness.slots.len(), TERMINALS_MAX);
    assert_eq!(
        harness
            .mux
            .reserve_terminal()
            .err()
            .expect("reserve after refill fails at TERMINALS_MAX")
            .code(),
        Code::ResourceExhausted
    );
    harness.verify();
    harness.in_flight.clear();
    harness.askers.clear();
}

#[test]
fn model_state_machine_invariants_hold_under_seeded_walks() {
    let unreached = make_unreached();
    let foreground = sample_foreground();
    for seed in SEEDS_SHORT {
        drive_walk(seed, STEPS_SHORT, &unreached, foreground.as_ref());
    }
}

#[test]
fn model_capacity_limits_hold_at_terminals_and_clients_max() {
    let unreached = make_unreached();
    for seed in SEEDS_CAPACITY {
        drive_capacity(seed, &unreached);
    }
}

#[test]
#[ignore = "long seeded model fuzz run; set LUNE_MUX_MODEL_FUZZ_SEED, LUNE_MUX_MODEL_FUZZ_RUNS and LUNE_MUX_MODEL_FUZZ_STEPS"]
fn model_fuzz_long() {
    let base_seed = env_u64(SEED_ENV, SEED_LONG_DEFAULT).unwrap_or_else(|why| panic!("{why}"));
    let runs = env_nonzero_usize(
        RUNS_ENV,
        std::num::NonZeroUsize::new(RUNS_LONG_DEFAULT).expect("non-zero runs"),
    )
    .unwrap_or_else(|why| panic!("{why}"))
    .get();
    assert!(runs <= RUNS_MAX, "{RUNS_ENV}={runs} exceeds {RUNS_MAX}");
    let steps = env_nonzero_usize(
        STEPS_ENV,
        std::num::NonZeroUsize::new(STEPS_LONG_DEFAULT).expect("non-zero steps"),
    )
    .unwrap_or_else(|why| panic!("{why}"))
    .get();
    assert!(
        steps <= STEPS_MAX,
        "{STEPS_ENV}={steps} exceeds {STEPS_MAX}"
    );
    let unreached = make_unreached();
    let foreground = sample_foreground();
    for offset in 0..runs {
        let seed = base_seed.wrapping_add(u64::try_from(offset).expect("run offset fits in u64"));
        drive_walk(seed, steps, &unreached, foreground.as_ref());
    }
}
