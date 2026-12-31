use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{mpsc, watch};
use tokio::task;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Status;

use super::status::{InternalError, InvalidRequest, PreconditionFailed};
use super::watching::Waits;
use super::{STEPS_WAITING, Watchers, record_ask_step};
use crate::api::AskResponse;
use crate::asks::{AskMode, ChatPrompt, SessionModes, Step};
use crate::log;
use crate::program::{self, Cancel, Wanted};
use crate::transcripts::SessionId;

const TURNS_MAX: usize = 256;
const SAID_MAX: usize = 1024;
const SAID_BYTES_MAX: usize = 1024 * 1024;

const _: () = assert!(TURNS_MAX > 0);
const _: () = assert!(SAID_MAX > 0);
const _: () = assert!(SAID_BYTES_MAX > 0);
const _: () = assert!(STEPS_WAITING > 0);

struct Progress {
    session: Option<SessionId>,
    steps: Vec<AskResponse>,
    said_count: usize,
    said_bytes: usize,
    ended: Option<Result<(), Status>>,
}

pub(super) struct ChatTurn {
    prompt: ChatPrompt,
    cancel: Cancel,
    progress: watch::Sender<Progress>,
}

impl ChatTurn {
    fn new(prompt: ChatPrompt, cancel: Cancel, resumed: Option<&SessionId>) -> ChatTurn {
        ChatTurn {
            prompt,
            cancel,
            progress: watch::Sender::new(Progress {
                session: resumed.cloned(),
                steps: Vec::new(),
                said_count: 0,
                said_bytes: 0,
                ended: None,
            }),
        }
    }

    fn running(&self) -> bool {
        self.progress.borrow().ended.is_none()
    }

    fn failed(&self) -> bool {
        matches!(self.progress.borrow().ended, Some(Err(_)))
    }

    fn runs_in(&self, session: &SessionId) -> bool {
        let progress = self.progress.borrow();
        progress.ended.is_none() && progress.session.as_ref() == Some(session)
    }

    fn hear(
        &self,
        sessions: &SessionModes,
        resumed: Option<&SessionId>,
        initial: bool,
        step: Step,
    ) -> Result<(), Status> {
        let (session, said) = match &step {
            Step::Session { id, .. } => (Some(id.clone()), None),
            Step::Said(text) => (None, Some(text.len())),
            Step::Ran { .. } | Step::Denied(_) => (None, None),
        };
        let mode = AskMode::Chat(self.prompt.harness);
        let answer = record_ask_step(sessions, mode, resumed, initial, step)?;
        let mut heard = Ok(());
        self.progress.send_modify(|progress| {
            assert!(progress.ended.is_none(), "an ended turn hears nothing");
            if let Some(bytes) = said {
                if progress.said_count == SAID_MAX || bytes > SAID_BYTES_MAX - progress.said_bytes {
                    heard = Err(PreconditionFailed::new(format!(
                        "the chat reply exceeds {SAID_MAX} messages or {SAID_BYTES_MAX} bytes"
                    ))
                    .into());
                    return;
                }
                progress.said_count += 1;
                progress.said_bytes += bytes;
            }
            if session.is_some() {
                progress.session = session;
            }
            progress.steps.push(answer);
        });
        heard
    }

    fn end(&self, ended: Result<(), Status>) {
        self.progress.send_modify(|progress| {
            assert!(progress.ended.is_none(), "a turn ends once");
            progress.ended = Some(ended);
        });
    }

    async fn over(&self) {
        let mut progress = self.progress.subscribe();
        let ended = progress.wait_for(|progress| progress.ended.is_some());
        drop(ended.await.expect("a turn outlives a wait on its progress"));
    }

    pub(super) fn subscribe(&self) -> ReceiverStream<Result<AskResponse, Status>> {
        let (heard, steps) = mpsc::channel(STEPS_WAITING);
        let mut progress = self.progress.subscribe();
        task::spawn(async move {
            let mut told_count = 0;
            loop {
                let (untold, ended) = {
                    let progress = progress.borrow_and_update();
                    (
                        progress.steps[told_count..].to_vec(),
                        progress.ended.clone(),
                    )
                };
                told_count += untold.len();
                for step in untold {
                    if heard.send(Ok(step)).await.is_err() {
                        return;
                    }
                }
                let failure = match ended {
                    Some(Ok(())) => return,
                    Some(Err(failure)) => failure,
                    None => tokio::select! {
                        () = heard.closed() => return,
                        changed = progress.changed() => match changed {
                            Ok(()) => continue,
                            Err(_) => InternalError::TurnRunnerFailed.into(),
                        },
                    },
                };
                match heard.send(Err(failure)).await {
                    Ok(()) | Err(mpsc::error::SendError(_)) => return,
                }
            }
        });
        ReceiverStream::new(steps)
    }
}

pub(super) struct Started {
    turn: Arc<ChatTurn>,
    wanted: Wanted,
    superseded: Vec<Arc<ChatTurn>>,
}

impl Started {
    pub(super) fn turn(&self) -> &ChatTurn {
        &self.turn
    }

    pub(super) async fn run<T>(
        self,
        watchers: Arc<Watchers>,
        sessions: Arc<SessionModes>,
        resumed: Option<SessionId>,
        talk: T,
    ) where
        T: FnOnce(&Wanted, &dyn Fn(Step)) -> Option<Result<(), String>> + Send + 'static,
    {
        let Started {
            turn,
            wanted,
            superseded,
        } = self;
        let _keeps_luned_up = Waits::on(&watchers.streams);
        for older in superseded {
            older.over().await;
        }
        let running = Arc::clone(&turn);
        let talking = task::spawn_blocking(move || {
            let first = Cell::new(true);
            let failure = RefCell::new(None);
            let hear = |step: Step| {
                if failure.borrow().is_some() {
                    return;
                }
                let initial = first.replace(false);
                if let Err(why) = running.hear(&sessions, resumed.as_ref(), initial, step) {
                    failure.replace(Some(why));
                    running.cancel.give_up();
                }
            };
            let talked = talk(&wanted, &hear);
            match (failure.into_inner(), talked) {
                (Some(failure), _) => Err(failure),
                (None, Some(Ok(()))) => Ok(()),
                (None, Some(Err(why))) => Err(PreconditionFailed::new(why).into()),
                (None, None) => {
                    Err(PreconditionFailed::new("a newer message in this chat stopped it").into())
                }
            }
        });
        turn.end(talking.await.unwrap_or_else(|error| {
            if !error.is_cancelled() {
                log::say(&format!("ask task failed: {error}"));
            }
            Err(InternalError::TurnRunnerFailed.into())
        }));
    }
}

pub(super) enum Begun {
    Started(Started),
    Attached(Arc<ChatTurn>),
}

pub(super) struct ChatTurns {
    turns: Mutex<VecDeque<Arc<ChatTurn>>>,
    turns_max: usize,
}

impl Default for ChatTurns {
    fn default() -> Self {
        ChatTurns::holding(TURNS_MAX)
    }
}

impl Drop for ChatTurns {
    fn drop(&mut self) {
        let turns = self.turns.get_mut().unwrap_or_else(PoisonError::into_inner);
        for turn in turns {
            turn.cancel.give_up();
        }
    }
}

impl ChatTurns {
    fn holding(turns_max: usize) -> ChatTurns {
        assert!(turns_max > 0);
        ChatTurns {
            turns: Mutex::new(VecDeque::new()),
            turns_max,
        }
    }

    pub(super) fn begin(
        &self,
        prompt: ChatPrompt,
        resumed: Option<&SessionId>,
    ) -> Result<Begun, Status> {
        let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = turns.iter().position(|turn| turn.prompt.key == prompt.key) {
            let held = &turns[index];
            if held.prompt != prompt {
                return Err(InvalidRequest::new("turn: another chat message has its key").into());
            }
            if !held.failed() {
                return Ok(Begun::Attached(Arc::clone(held)));
            }
            turns.remove(index);
        }
        if turns.len() == self.turns_max {
            let Some(oldest_ended) = turns.iter().position(|turn| !turn.running()) else {
                return Err(PreconditionFailed::new(format!(
                    "luned already runs {} chat turns, its most",
                    self.turns_max
                ))
                .into());
            };
            turns.remove(oldest_ended);
        }
        let superseded: Vec<_> = resumed.map_or_else(Vec::new, |session| {
            let same_session = turns.iter().filter(|turn| turn.runs_in(session));
            same_session.cloned().collect()
        });
        for older in &superseded {
            older.cancel.give_up();
        }
        let (cancel, wanted) = program::cancel();
        let turn = Arc::new(ChatTurn::new(prompt, cancel, resumed));
        turns.push_back(Arc::clone(&turn));
        assert!(turns.len() <= self.turns_max);
        Ok(Begun::Started(Started {
            turn,
            wanted,
            superseded,
        }))
    }
}

#[cfg(test)]
mod tests {
    use lune_domain::agent::Harness;
    use lune_protocol::said::Said;
    use tokio_stream::StreamExt as _;
    use tonic::Code;

    use super::*;
    use crate::api::ask_response;

    fn prompt(key: u64, words: &str) -> ChatPrompt {
        ChatPrompt {
            key,
            words: Said::new(words.to_owned()).unwrap(),
            harness: Harness::Codex,
        }
    }

    fn session() -> SessionId {
        SessionId::parse("1234").unwrap()
    }

    fn started(turns: &ChatTurns, key: u64, resumed: Option<&SessionId>) -> Started {
        match turns.begin(prompt(key, "hello"), resumed).unwrap() {
            Begun::Started(started) => started,
            Begun::Attached(_) => panic!("turn {key} was already held"),
        }
    }

    fn attached(turns: &ChatTurns, key: u64) -> Arc<ChatTurn> {
        match turns.begin(prompt(key, "hello"), None).unwrap() {
            Begun::Attached(turn) => turn,
            Begun::Started(_) => panic!("turn {key} was not held"),
        }
    }

    fn refused(turns: &ChatTurns, prompt: ChatPrompt) -> Status {
        match turns.begin(prompt, None) {
            Err(refused) => refused,
            Ok(_) => panic!("the turn was taken"),
        }
    }

    async fn run<T>(started: Started, talk: T)
    where
        T: FnOnce(&Wanted, &dyn Fn(Step)) -> Option<Result<(), String>> + Send + 'static,
    {
        let sessions = Arc::new(SessionModes::in_memory());
        started.run(Arc::default(), sessions, None, talk).await;
    }

    fn named(hear: &dyn Fn(Step)) {
        hear(Step::Session {
            id: session(),
            runner: Harness::Codex,
        });
    }

    async fn heard(turn: &ChatTurn) -> Vec<Result<ask_response::Step, Code>> {
        let steps = turn.subscribe();
        steps
            .map(|step| step.map(|it| it.step.unwrap()).map_err(|why| why.code()))
            .collect()
            .await
    }

    #[tokio::test]
    async fn a_retry_hears_the_whole_turn_while_it_runs_and_once_it_ended() {
        let turns = ChatTurns::default();
        let first = started(&turns, 1, None);
        let live = attached(&turns, 1);
        let live = task::spawn(async move { heard(&live).await });
        run(first, |_, hear| {
            named(hear);
            hear(Step::Said("one".to_owned()));
            hear(Step::Said("two".to_owned()));
            Some(Ok(()))
        })
        .await;
        let whole = [
            Ok(ask_response::Step::Session("1234".to_owned())),
            Ok(ask_response::Step::Said("one".to_owned())),
            Ok(ask_response::Step::Said("two".to_owned())),
        ];
        assert_eq!(live.await.unwrap(), whole);
        assert_eq!(heard(&attached(&turns, 1)).await, whole);
        let other = refused(&turns, prompt(1, "other words"));
        assert_eq!(other.code(), Code::InvalidArgument);
    }

    #[tokio::test]
    async fn a_failed_turn_tells_who_listens_and_a_retry_runs_it_again() {
        let turns = ChatTurns::default();
        let first = started(&turns, 1, None);
        let listening = attached(&turns, 1);
        run(first, |_, _| {
            Some(Err("codex is not on the PATH".to_owned()))
        })
        .await;
        assert_eq!(heard(&listening).await, [Err(Code::FailedPrecondition)]);

        let second = started(&turns, 1, None);
        let listening = attached(&turns, 1);
        run(second, |_, _| panic!("the runner fails")).await;
        assert_eq!(heard(&listening).await, [Err(Code::Internal)]);
        let _third = started(&turns, 1, None);
    }

    #[tokio::test]
    async fn a_full_ledger_lets_go_of_ended_turns_and_never_of_running_ones() {
        let turns = ChatTurns::holding(2);
        let _running = started(&turns, 1, None);
        run(started(&turns, 2, None), |_, _| Some(Ok(()))).await;
        let _also_running = started(&turns, 3, None);
        attached(&turns, 1);
        attached(&turns, 3);
        let full = refused(&turns, prompt(2, "hello"));
        assert_eq!(full.code(), Code::FailedPrecondition);
    }

    #[tokio::test]
    async fn a_newer_turn_of_a_session_starts_only_once_the_older_one_stopped() {
        let turns = ChatTurns::default();
        let older = started(&turns, 1, Some(&session()));
        let elsewhere = started(&turns, 2, None);
        let older_turn = Arc::clone(&older.turn);
        let newer = started(&turns, 3, Some(&session()));
        assert!(!older.wanted.still());
        assert!(elsewhere.wanted.still());
        assert!(newer.wanted.still());

        let watched = Arc::clone(&older_turn);
        let newer = task::spawn(run(newer, move |_, _| {
            assert!(!watched.running());
            Some(Ok(()))
        }));
        run(older, |wanted, _| {
            assert!(!wanted.still());
            None
        })
        .await;
        newer.await.unwrap();
        assert_eq!(heard(&older_turn).await, [Err(Code::FailedPrecondition)]);
        assert_eq!(heard(&attached(&turns, 3)).await, []);
    }

    #[tokio::test]
    async fn a_reply_past_its_limit_stops_the_agent_and_fails_the_turn() {
        let turns = ChatTurns::default();
        let first = started(&turns, 1, None);
        let turn = Arc::clone(&first.turn);
        run(first, |wanted, hear| {
            named(hear);
            hear(Step::Said("a".repeat(SAID_BYTES_MAX)));
            assert!(wanted.still());
            hear(Step::Said("b".to_owned()));
            assert!(!wanted.still());
            None
        })
        .await;
        let heard = heard(&turn).await;
        assert_eq!(heard.len(), 3);
        assert_eq!(heard.last(), Some(&Err(Code::FailedPrecondition)));
    }

    #[tokio::test]
    async fn a_running_turn_keeps_luned_up_and_ends_with_it() {
        let turns = ChatTurns::default();
        let first = started(&turns, 1, None);
        let watchers = Arc::new(Watchers::default());
        let waiting = Arc::clone(&watchers);
        let wanted = first.wanted.clone();
        let sessions = Arc::new(SessionModes::in_memory());
        first
            .run(Arc::clone(&watchers), sessions, None, move |_, _| {
                assert_eq!(waiting.streams.waiting(), 1);
                Some(Ok(()))
            })
            .await;
        assert_eq!(watchers.streams.waiting(), 0);
        assert!(wanted.still());
        drop(turns);
        assert!(!wanted.still());
    }
}
