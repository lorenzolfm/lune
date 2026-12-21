pub mod config;
pub mod pacer;
pub mod store;

use std::collections::BTreeMap;
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::Duration;

use lune_domain::agent::{Harness, LaunchOptions};
use lune_domain::projects::{Dir, ProjectId, Role, VIEWS_MAX, ViewId, WorktreeId};
use lune_domain::rows::OrchestratorState;
use lune_protocol::agent_status::AgentStatus;
use tokio::sync::oneshot;

use crate::agent_defaults;
use crate::answers;
use crate::api;
use crate::core;
use crate::journal::{self, Noted};
use crate::layouts;
use crate::log;
use crate::needs;
use crate::tasks;
use crate::watch::Troubles;

use config::{BriefTarget, CachedConfig, PASS_PROMPT};
use pacer::{Act, DuePass, End, Observed, Pacer, PassKind, PublicStatus, Standing, TickTime};
use store::OrchestratorStore;

const CHANNEL_CAP: usize = 128;

const DRAIN_MAX: usize = 64;

const TICK: Duration = Duration::from_secs(1);

const _: () = assert!(CHANNEL_CAP > 0);
const _: () = assert!(DRAIN_MAX > 0);
const _: () = assert!(!TICK.is_zero());

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Project(String),
    Main,
}

impl Target {
    pub fn of_api(target: Option<api::OrchestratorTarget>) -> Result<Target, String> {
        let Some(target) = target.and_then(|it| it.target) else {
            return Err("it names neither a project nor --main".to_owned());
        };
        match target {
            api::orchestrator_target::Target::Main(()) => Ok(Target::Main),
            api::orchestrator_target::Target::Project(name) => {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Err("the project name is blank".to_owned());
                }
                Ok(Target::Project(trimmed.to_owned()))
            }
        }
    }

    #[must_use]
    pub fn to_api(&self) -> api::OrchestratorTarget {
        let target = match self {
            Target::Main => api::orchestrator_target::Target::Main(()),
            Target::Project(name) => api::orchestrator_target::Target::Project(name.clone()),
        };
        api::OrchestratorTarget {
            target: Some(target),
        }
    }

    fn label(&self) -> String {
        match self {
            Target::Main => needs::MAIN.to_owned(),
            Target::Project(name) => name.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct OrchestratorFact {
    pub project_id: ProjectId,
    pub project_name: String,
    pub project_dir: Dir,
    pub worktree_id: WorktreeId,
    pub view_id: ViewId,
    pub role: Role,
    pub standing: Standing,
}

#[derive(Clone, Debug)]
pub struct OrchestratorFacts {
    pub kept: bool,
    pub views: Vec<OrchestratorFact>,
}

#[derive(Clone, Debug)]
pub struct OpenedOrchestrator {
    pub project: ProjectId,
    pub project_name: String,
    pub worktree: WorktreeId,
    pub view: ViewId,
    pub role: Role,
    pub created: bool,
    pub replaced: Option<ViewId>,
}

pub enum Command {
    Start {
        target: Target,
        harness: Option<Harness>,
        launch_options: LaunchOptions,
        answer: oneshot::Sender<Result<api::StartOrchestratorResponse, String>>,
    },
    Stop {
        target: Target,
        answer: oneshot::Sender<Result<api::StopOrchestratorResponse, String>>,
    },
    List {
        answer: oneshot::Sender<Result<api::ListOrchestratorsResponse, String>>,
    },
    JournalEvent(Box<Noted>),
    PassDelivered {
        view: ViewId,
        kind: PassKind,
        at: TickTime,
        result: Result<(), String>,
    },
}

pub fn ask<T>(
    orchestrators: &SyncSender<Command>,
    build: impl FnOnce(oneshot::Sender<T>) -> Command,
) -> Option<T> {
    let (tx, rx) = oneshot::channel();
    orchestrators.send(build(tx)).ok()?;
    rx.blocking_recv().ok()
}

pub fn start(
    core: SyncSender<core::Command>,
    layouts: SyncSender<layouts::Command>,
    projects_kept: bool,
) -> io::Result<SyncSender<Command>> {
    let (tx, rx) = mpsc::sync_channel(CHANNEL_CAP);
    let journal_tx = tx.clone();
    journal::subscribe(journal::SubscriberId::Orchestrators, move |noted| {
        if !pacer::is_early_wake_event(noted.kind) {
            return;
        }
        match journal_tx.try_send(Command::JournalEvent(Box::new(noted.clone()))) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => {
                log::say("orchestrators: journal channel full; dropped early-wake event");
            }
        }
    });
    let self_tx = tx.clone();
    thread::Builder::new()
        .name("orchestrators".to_owned())
        .spawn(move || {
            let (store, warning) = OrchestratorStore::open(projects_kept);
            if let Some(why) = warning {
                log::say(&format!("orchestrators: {why}"));
            }
            let pacer = Pacer::new(store.entries().clone());
            let mut actor = Actor {
                core,
                layouts,
                self_tx,
                store,
                pacer,
                config: CachedConfig::default(),
                last_pushed: BTreeMap::new(),
                troubles: Troubles::default(),
            };
            actor.run(&rx);
        })?;
    Ok(tx)
}

struct Actor {
    core: SyncSender<core::Command>,
    layouts: SyncSender<layouts::Command>,
    self_tx: SyncSender<Command>,
    store: OrchestratorStore,
    pacer: Pacer,
    config: CachedConfig,
    last_pushed: BTreeMap<ViewId, PublicStatus>,
    troubles: Troubles,
}

impl Actor {
    fn run(&mut self, rx: &Receiver<Command>) {
        self.push_statuses();
        self.tick();
        loop {
            match rx.recv_timeout(TICK) {
                Ok(command) => {
                    self.handle(command);
                    for _ in 0..DRAIN_MAX {
                        let Ok(next) = rx.try_recv() else {
                            break;
                        };
                        self.handle(next);
                    }
                    self.tick();
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.tick();
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Start {
                target,
                harness,
                launch_options,
                answer,
            } => {
                let result = self.start_orchestrator(target, harness, &launch_options);
                let _ = answer.send(result);
            }
            Command::Stop { target, answer } => {
                let result = self.stop_orchestrator(&target);
                let _ = answer.send(result);
            }
            Command::List { answer } => {
                let result = self.list_orchestrators();
                let _ = answer.send(result);
            }
            Command::JournalEvent(noted) => {
                self.pacer.on_journal_event(&noted);
            }
            Command::PassDelivered {
                view,
                kind,
                at,
                result,
            } => {
                let ok = match result {
                    Ok(()) => true,
                    Err(why) => {
                        self.troubles.say(format!(
                            "orchestrator view {view} pass delivery failed: {why}"
                        ));
                        false
                    }
                };
                self.pacer.delivered(view, kind, at, ok);
                self.persist_and_push();
            }
        }
    }

    fn start_orchestrator(
        &mut self,
        target: Target,
        harness: Option<Harness>,
        launch_options: &LaunchOptions,
    ) -> Result<api::StartOrchestratorResponse, String> {
        let facts = self.facts()?;
        let held = find_target(&facts.views, &target);
        let harness = harness
            .or_else(|| held.and_then(|fact| self.harness_of(fact)))
            .unwrap_or(Harness::ClaudeCode);
        launch_options
            .validate(harness)
            .map_err(|why| format!("launch_options: {why}"))?;
        let merged_launch = launch_options.with_defaults(&agent_defaults::load_for(harness));
        let ended = held
            .filter(|fact| fact.standing == Standing::Ended)
            .map(|fact| fact.view_id);
        let opened = layouts::ask(&self.layouts, |answer| layouts::Command::OpenOrchestrator {
            target,
            harness,
            launch_options: merged_launch,
            ended,
            answer,
        })
        .ok_or_else(|| "luned's layouts actor stopped".to_owned())??;

        if let Some(old) = opened.replaced {
            self.pacer.remove(old);
        }
        self.pacer.register(
            opened.view,
            opened.role,
            opened.project_name.clone(),
            opened.created.then_some(harness),
        );
        self.persist_and_push();
        let status = self
            .pacer
            .status(opened.view)
            .unwrap_or(PublicStatus::UNSEEN);
        Ok(api::StartOrchestratorResponse {
            project: opened.project.get(),
            worktree: opened.worktree.get(),
            view: opened.view.get(),
            created: opened.created,
            pacing: status.pacing,
            last_pass: status.last_pass.map(prost_types::Timestamp::from),
        })
    }

    fn stop_orchestrator(
        &mut self,
        target: &Target,
    ) -> Result<api::StopOrchestratorResponse, String> {
        let facts = self.facts()?;
        let matched = find_target(&facts.views, target)
            .ok_or_else(|| format!("no orchestrator view exists for {}", target.label()))?;
        let was_pacing =
            self.pacer
                .stop(matched.view_id, matched.role, matched.project_name.clone());
        self.persist_and_push();
        Ok(api::StopOrchestratorResponse {
            view: matched.view_id.get(),
            was_pacing,
        })
    }

    fn list_orchestrators(&mut self) -> Result<api::ListOrchestratorsResponse, String> {
        let config = self.config.current().clone();
        let facts = self.facts()?;
        let mut views = facts.views;
        assert!(views.len() <= VIEWS_MAX);
        views.sort_by_key(|fact| match fact.role {
            Role::MainOrchestrator => 0u8,
            Role::ProjectOrchestrator => 1u8,
        });
        let entries = views
            .into_iter()
            .map(|fact| {
                let status = self
                    .pacer
                    .status(fact.view_id)
                    .unwrap_or(PublicStatus::UNSEEN);
                let harness = self.harness_of(&fact);
                let state = state_of(&fact.standing);
                let project = match fact.role {
                    Role::MainOrchestrator => None,
                    Role::ProjectOrchestrator => Some(fact.project_name),
                };
                api::OrchestratorEntry {
                    role: fact.role.to_api().into(),
                    project,
                    project_id: fact.project_id.get(),
                    worktree_id: fact.worktree_id.get(),
                    view_id: fact.view_id.get(),
                    pacing: status.pacing,
                    last_pass: status.last_pass.map(prost_types::Timestamp::from),
                    harness: harness.map(|harness| harness.to_api().into()),
                    agent_status: fact
                        .standing
                        .status()
                        .and_then(orchestrator_api_status)
                        .map(Into::into),
                    state: state.to_api().into(),
                }
            })
            .collect();
        Ok(api::ListOrchestratorsResponse {
            orchestrators: entries,
            pass_secs: config.pass_secs.as_secs(),
            config_warnings: config.warnings,
        })
    }

    fn tick(&mut self) {
        let config = self.config.current().clone();
        for warning in &config.warnings {
            self.troubles
                .say(format!("orchestrators config: {warning}"));
        }
        let Ok(facts) = self.facts() else {
            return;
        };
        let observed: Vec<Observed> = facts
            .views
            .into_iter()
            .map(|fact| Observed {
                view: fact.view_id,
                role: fact.role,
                project: fact.project_name,
                standing: fact.standing,
            })
            .collect();
        assert!(observed.len() <= VIEWS_MAX);
        let now = TickTime::now();
        let acts = self
            .pacer
            .step(now, config.pass_interval(), &observed, facts.kept);
        assert!(acts.len() <= observed.len());
        self.persist_and_push();
        for act in acts {
            match act {
                Act::Send(pass) => self.spawn_delivery(pass),
                Act::Wake(view) => {
                    log::say(&format!("orchestrator view {view}: waking it for a pass"));
                    let _ = self.layouts.send(layouts::Command::WakeSleeping { view });
                }
                Act::NoteEnd(end) => note_end(&end),
            }
        }
        self.troubles.done();
    }

    fn spawn_delivery(&self, pass: DuePass) {
        let reply = self.self_tx.clone();
        tasks::shared().spawn_blocking(move || {
            let prompt = match pass.kind {
                PassKind::InitialBrief => {
                    let target = match pass.role {
                        Role::MainOrchestrator => BriefTarget::Main,
                        Role::ProjectOrchestrator => BriefTarget::Project(pass.project.clone()),
                    };
                    config::brief_for(&target)
                }
                PassKind::Pass => Ok(PASS_PROMPT.to_owned()),
            };
            let result = prompt.and_then(|text| {
                answers::deliver_prompt(pass.key, pass.harness, &text)
                    .map_err(|error| error.to_string())
            });
            let _ = reply.send(Command::PassDelivered {
                view: pass.view,
                kind: pass.kind,
                at: TickTime::now(),
                result,
            });
        });
    }

    fn harness_of(&self, fact: &OrchestratorFact) -> Option<Harness> {
        fact.standing
            .harness()
            .or_else(|| self.pacer.harness(fact.view_id))
    }

    fn facts(&self) -> Result<OrchestratorFacts, String> {
        core::ask(&self.core, core::Command::OrchestratorFacts)
            .ok_or_else(|| "luned's core actor stopped".to_owned())
    }

    fn persist_and_push(&mut self) {
        if (!self.store.has_persisted() || !self.pacer.matches_stored(self.store.entries()))
            && let Err(why) = self.store.save(self.pacer.stored())
        {
            self.troubles
                .say(format!("orchestrator state not saved: {why}"));
        }
        self.push_statuses();
    }

    fn push_statuses(&mut self) {
        let statuses = self.pacer.statuses();
        if statuses == self.last_pushed {
            return;
        }
        self.last_pushed = statuses.clone();
        let _ = self
            .core
            .send(core::Command::OrchestratorStatuses(statuses));
    }
}

const fn state_of(standing: &Standing) -> OrchestratorState {
    match standing {
        Standing::Looking => OrchestratorState::Looking,
        Standing::Running { .. } => OrchestratorState::Running,
        Standing::Asleep { .. } => OrchestratorState::Asleep,
        Standing::Ended => OrchestratorState::Ended { noted_at: None },
    }
}

const fn orchestrator_api_status(status: &AgentStatus) -> Option<api::Status> {
    match status {
        AgentStatus::Working => Some(api::Status::Busy),
        AgentStatus::Idle => Some(api::Status::Idle),
        AgentStatus::Stopped => Some(api::Status::Stopped),
        AgentStatus::Done { .. } => Some(api::Status::Done),
        AgentStatus::Blocked { .. } => Some(api::Status::Waiting),
        AgentStatus::Error { .. } => Some(api::Status::Error),
        AgentStatus::Shell => Some(api::Status::Shell),
        AgentStatus::Other(_) | AgentStatus::Unreported => None,
    }
}

fn note_end(end: &End) {
    let project = match end.role {
        Role::MainOrchestrator => needs::MAIN,
        Role::ProjectOrchestrator => &end.project,
    };
    let noted = Noted::of(journal::Kind::OrchestratorEnded).project(project);
    let noted = match end.harness {
        Some(harness) => noted.agent(harness.program()),
        None => noted,
    };
    journal::say(
        &format!(
            "orchestrator {project} ended (view {}), and gets no pass until it is started again",
            end.view
        ),
        noted,
    );
}

fn find_target<'a>(views: &'a [OrchestratorFact], target: &Target) -> Option<&'a OrchestratorFact> {
    match target {
        Target::Main => views
            .iter()
            .find(|fact| fact.role == Role::MainOrchestrator),
        Target::Project(name) => {
            if let Some(found) = views
                .iter()
                .find(|fact| fact.role == Role::ProjectOrchestrator && fact.project_name == *name)
            {
                return Some(found);
            }
            let dir = crate::projects::found(name).ok()?;
            views
                .iter()
                .find(|fact| fact.role == Role::ProjectOrchestrator && fact.project_dir == dir)
        }
    }
}

#[cfg(test)]
mod tests {
    use lune_protocol::agent_status::BlockedReason;
    use lune_protocol::said::Said;

    use super::*;

    #[test]
    fn orchestrator_api_status_maps_every_agent_status_variant() {
        assert_eq!(
            orchestrator_api_status(&AgentStatus::Working),
            Some(api::Status::Busy)
        );
        assert_eq!(
            orchestrator_api_status(&AgentStatus::Idle),
            Some(api::Status::Idle)
        );
        assert_eq!(
            orchestrator_api_status(&AgentStatus::Stopped),
            Some(api::Status::Stopped)
        );
        assert_eq!(
            orchestrator_api_status(&AgentStatus::Done { message: None }),
            Some(api::Status::Done)
        );
        assert_eq!(
            orchestrator_api_status(&AgentStatus::Blocked {
                reason: BlockedReason::Permission,
                message: None,
            }),
            Some(api::Status::Waiting)
        );
        assert_eq!(
            orchestrator_api_status(&AgentStatus::Error { message: None }),
            Some(api::Status::Error)
        );
        assert_eq!(
            orchestrator_api_status(&AgentStatus::Shell),
            Some(api::Status::Shell)
        );
        assert_eq!(
            orchestrator_api_status(&AgentStatus::Other(
                Said::new("compacting".to_owned()).unwrap(),
            )),
            None
        );
        assert_eq!(orchestrator_api_status(&AgentStatus::Unreported), None);
    }
}
