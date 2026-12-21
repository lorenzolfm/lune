use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use lune_domain::flows::{
    FLOWS_MAX, FlowPhase, FlowRun, LogLine, LogTone, StepFailure, TerminalExit,
};
use lune_domain::projects::{ViewId, WorktreeId};

use super::ship_log::StepOrder;
use super::{Actor, Command, WorkerDone, drain_workers, store, write_stop};
use crate::layouts;

const LOOK: Duration = Duration::from_millis(200);

const START_PATIENCE: Duration = Duration::from_mins(1);

const WITHDRAWN_PATIENCE: Duration = Duration::from_secs(3);

const LOST_PATIENCE: Duration = Duration::from_secs(2);

const EXIT_BYTES_MAX: usize = 256;

const NOT_STARTED: &str = "the ship's log did not start the step";

const ENDED: &str = "The ship was stopped here";

const _: () = assert!(WITHDRAWN_PATIENCE.as_millis() < START_PATIENCE.as_millis());
const _: () = assert!(LOOK.as_millis() < LOST_PATIENCE.as_millis());

pub(super) type Order = Arc<OnceLock<StepOrder>>;

pub(super) struct ShipStep {
    view: ViewId,
    exit: PathBuf,
    output: PathBuf,
    failure: PathBuf,
    state: State,
}

enum State {
    Ordered { at: Instant, withdrawn: bool },
    Lost { at: Instant, exit: TerminalExit },
    Over,
}

impl ShipStep {
    fn is_over(&self) -> bool {
        matches!(self.state, State::Over)
    }

    fn left(&self) -> Option<TerminalExit> {
        let said = store::read_bounded_nofollow(&self.exit, EXIT_BYTES_MAX);
        match said {
            Ok(None) => None,
            Ok(Some(said)) => Some(serde_json::from_str(&said).unwrap_or(TerminalExit::Unknown)),
            Err(_) => Some(TerminalExit::Unknown),
        }
    }

    fn ended(&self, now: Instant) -> Option<TerminalExit> {
        if self.is_over() {
            return None;
        }
        if let Some(exit) = self.left() {
            return Some(exit);
        }
        match self.state {
            State::Ordered { at, withdrawn } => {
                let patience = if withdrawn {
                    WITHDRAWN_PATIENCE
                } else {
                    START_PATIENCE
                };
                let late = now.saturating_duration_since(at) >= patience;
                (late && !self.output.exists()).then_some(TerminalExit::Unknown)
            }
            State::Lost { at, exit } => {
                (now.saturating_duration_since(at) >= LOST_PATIENCE).then_some(exit)
            }
            State::Over => None,
        }
    }
}

impl Actor {
    pub(super) fn next_command(
        &mut self,
        commands: &Receiver<Command>,
        wait: Duration,
        worker_rx: &Receiver<WorkerDone>,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> Result<Command, RecvTimeoutError> {
        let begun = Instant::now();
        loop {
            let left = wait.saturating_sub(begun.elapsed());
            let watches = !self.step_openings.is_empty()
                || self.ship_steps.values().any(|step| !step.is_over());
            let looks = watches && left > LOOK;
            let heard = commands.recv_timeout(if looks { LOOK } else { left });
            if !looks || !matches!(heard, Err(RecvTimeoutError::Timeout)) {
                return heard;
            }
            let moved = drain_workers(self, worker_rx, worker_tx) > 0;
            if self.heard_ship_steps(Instant::now(), worker_tx) || moved {
                return Err(RecvTimeoutError::Timeout);
            }
        }
    }

    pub(super) fn heard_ship_steps(
        &mut self,
        now: Instant,
        worker_tx: &SyncSender<WorkerDone>,
    ) -> bool {
        let ended: Vec<(WorktreeId, ViewId, TerminalExit)> = self
            .ship_steps
            .iter()
            .filter_map(|(&worktree, step)| Some((worktree, step.view, step.ended(now)?)))
            .collect();
        assert!(ended.len() <= self.ship_steps.len());
        for &(worktree, view, exit) in &ended {
            self.ship_step_ended(worktree, view, exit, worker_tx);
        }
        !ended.is_empty()
    }

    fn ship_step_ended(
        &mut self,
        worktree: WorktreeId,
        view: ViewId,
        exit: TerminalExit,
        worker_tx: &SyncSender<WorkerDone>,
    ) {
        let step = self
            .ship_steps
            .get_mut(&worktree)
            .expect("it was looked at");
        assert_eq!(step.view, view);
        let mut unsaid = Vec::new();
        if step.left().is_none() {
            let left = serde_json::to_string(&exit).expect("an exit is plain data");
            unsaid.push((step.exit.clone(), left));
            if !step.output.exists() && !step.failure.exists() {
                let failure = StepFailure::said(NOT_STARTED).encoded();
                unsaid.push((step.failure.clone(), failure));
            }
        }
        step.state = State::Over;
        self.bump_state_revision();
        for (path, said) in unsaid {
            if let Err(error) = std::fs::write(&path, said) {
                self.say(worktree, &format!("{}: {error}", path.display()));
            }
        }
        self.withdraw_order(worktree);
        self.exited(worktree, view, exit, worker_tx);
    }

    pub(super) fn ordered_step(
        &mut self,
        worktree: WorktreeId,
        view: ViewId,
        order: &Order,
    ) -> Result<(), String> {
        let order = order.get().cloned().ok_or("the step was never made out")?;
        let files = self
            .step_files
            .get(&worktree)
            .map(|run| run.files.clone())
            .ok_or("the step's files are gone")?;
        self.unclaimed_exits.remove(&view);
        self.note_running(worktree);
        self.ship_logs.order(worktree, order)?;
        let step = ShipStep {
            view,
            exit: files.exit,
            output: files.output,
            failure: files.failure_out,
            state: State::Ordered {
                at: Instant::now(),
                withdrawn: false,
            },
        };
        self.ship_steps.insert(worktree, step);
        self.bump_state_revision();
        Ok(())
    }

    fn note_running(&mut self, worktree: WorktreeId) {
        let run = self.registry.get(worktree).filter(|run| run.is_ship());
        if let Some(line) = run.and_then(|run| self.ship_line(worktree, run)) {
            self.note_ship(worktree, &line);
        }
    }

    fn withdraw_order(&mut self, worktree: WorktreeId) {
        if let Err(why) = self.ship_logs.void(worktree) {
            self.say(worktree, &format!("the ship's log keeps its order: {why}"));
        }
    }

    pub(super) fn stopping_ship_step(&mut self, worktree: WorktreeId) {
        let Some(step) = self.ship_steps.get_mut(&worktree) else {
            return;
        };
        if step.is_over() {
            return;
        }
        if let State::Ordered { withdrawn, at } = &mut step.state
            && !*withdrawn
        {
            *withdrawn = true;
            *at = Instant::now();
            self.bump_state_revision();
        }
        self.withdraw_order(worktree);
    }

    pub(super) fn let_go_of_ship_step(&mut self, worktree: WorktreeId) {
        self.stopping_ship_step(worktree);
        if let Some(step) = self.ship_steps.get_mut(&worktree) {
            step.state = State::Over;
            self.bump_state_revision();
        }
    }

    pub(super) fn ship_step_running(&self, view: ViewId) -> Option<bool> {
        let step = self.ship_steps.values().find(|step| step.view == view)?;
        Some(!step.is_over() && step.left().is_none())
    }

    pub(super) fn ship_exit_file(&self, worktree: WorktreeId, view: ViewId) -> Option<PathBuf> {
        let step = self.ship_steps.get(&worktree)?;
        (step.view == view).then(|| step.exit.clone())
    }

    pub(super) fn ship_log_exited(&mut self, view: ViewId, exit: TerminalExit) -> bool {
        let Some(step) = self.ship_steps.values_mut().find(|step| step.view == view) else {
            return false;
        };
        if matches!(step.state, State::Ordered { .. }) && step.output.exists() {
            step.state = State::Lost {
                at: Instant::now(),
                exit,
            };
            self.bump_state_revision();
        }
        true
    }

    pub(super) fn closes_ship_log(&mut self, view: ViewId) -> bool {
        let found = self.ship_steps.iter().find(|(_, step)| step.view == view);
        let Some((&worktree, step)) = found else {
            return false;
        };
        if !step.is_over()
            && let Some(stop) = self.stop_files.get(&worktree)
            && let Err(why) = write_stop(stop)
        {
            self.say(worktree, &format!("the step was not told to stop: {why}"));
        }
        self.let_go_of_ship_step(worktree);
        true
    }

    pub(super) fn show_ship_logs(&mut self) {
        self.push_ship_logs(false);
    }

    fn push_ship_logs(&mut self, force: bool) {
        if !force && self.ship_logs_revision == Some(self.state_revision) {
            return;
        }
        let ships: BTreeSet<WorktreeId> = self
            .registry
            .iter()
            .filter(|(worktree, run)| run.is_ship() && self.worktrees.holds(*worktree))
            .map(|(worktree, _)| worktree)
            .collect();
        assert!(ships.len() <= FLOWS_MAX);
        let changed = ships != self.shown_ship_logs;
        let should_send = changed || (force && !ships.is_empty());
        if should_send {
            let ordered: Vec<WorktreeId> = ships.iter().copied().collect();
            if self
                .layouts
                .send(layouts::Command::ShowShipLogs(ordered))
                .is_ok()
            {
                self.shown_ship_logs = ships;
                self.ship_logs_revision = Some(self.state_revision);
            }
        } else {
            self.ship_logs_revision = Some(self.state_revision);
        }
    }

    pub(super) fn keep_ship_logs(&mut self) {
        let steps_before = self.ship_steps.len();
        let worktrees = &self.worktrees;
        self.ship_steps.retain(|id, _| worktrees.holds(*id));
        self.ships_noted.retain(|id, _| worktrees.holds(*id));
        if let Err(why) = self.ship_logs.retain(|id| worktrees.holds(id)) {
            crate::log::say(&format!("ships' logs of gone worktrees stay: {why}"));
        }
        if self.ship_steps.len() != steps_before {
            self.bump_state_revision();
        }
        self.push_ship_logs(true);
    }

    fn ship_line(&self, worktree: WorktreeId, run: &FlowRun) -> Option<LogLine> {
        if let Some(wait) = self.github_waits.get(&worktree)
            && self.generation(worktree) == Some(wait.generation)
        {
            let said = format!("Waiting for GitHub · {}", wait.why);
            return Some(LogLine::of(LogTone::Waiting, &said));
        }
        assert!(run.is_ship());
        self.registry.log_line(worktree)
    }

    pub(super) fn note_ships(&mut self) {
        let ships: Vec<(WorktreeId, Option<LogLine>, bool)> = self
            .registry
            .iter()
            .filter(|(_, run)| run.is_ship())
            .map(|(worktree, run)| {
                let done = matches!(run.phase(), FlowPhase::Done(_));
                (worktree, self.ship_line(worktree, run), done)
            })
            .collect();
        let held: BTreeSet<WorktreeId> = ships.iter().map(|(worktree, ..)| *worktree).collect();
        let gone: Vec<(WorktreeId, bool)> = self
            .ships_noted
            .iter()
            .filter(|(worktree, _)| !held.contains(worktree))
            .map(|(&worktree, &done)| (worktree, done))
            .collect();
        for (worktree, done) in gone {
            self.ships_noted.remove(&worktree);
            if !done && self.worktrees.holds(worktree) {
                self.note_ship(worktree, &LogLine::of(LogTone::Done, ENDED));
            }
        }
        for (worktree, line, done) in ships {
            self.ships_noted.insert(worktree, done);
            let gone = self.worktrees.is_known() && !self.worktrees.holds(worktree);
            if let Some(line) = line.filter(|_| !gone) {
                self.note_ship(worktree, &line);
            }
        }
        assert!(self.ships_noted.len() <= FLOWS_MAX);
    }

    pub(super) fn note_unstarted(&mut self, worktree: WorktreeId, why: &str) {
        if self.registry.get(worktree).is_some_and(FlowRun::is_active)
            || !self.worktrees.holds(worktree)
        {
            return;
        }
        let said = format!("The ship could not start · {why}");
        self.note_ship(worktree, &LogLine::of(LogTone::NeedsYou, &said));
    }

    fn note_ship(&mut self, worktree: WorktreeId, line: &LogLine) {
        match self.ship_logs.note(worktree, line) {
            Ok(()) => {
                self.ship_log_unkept.remove(&worktree);
            }
            Err(why) => {
                if self.ship_log_unkept.insert(worktree) {
                    self.say(worktree, &format!("the ship's log misses a line: {why}"));
                }
            }
        }
    }
}
