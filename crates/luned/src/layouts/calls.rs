use std::io;
use std::slice;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread;
use std::time::Instant;

use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Dir, Size, TerminalViewId, VIEWS_MAX, ViewId};
use lune_protocol::env::MuxEnv;
use lune_protocol::program_resume::{ResumeArgv, ShellKind};
use lune_protocol::tag::Tag;

use super::{Command, tag, tagged};
use crate::mux::Runs;
use crate::mux::own::server::Terminals;
use crate::shells::Shell;

pub const CALLS_MAX: usize = 64;

pub const UNCALLED: &str = "lune-mux has yet to answer what luned asked of it before";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CallId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MakeCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CloseCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ShutCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReapCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SleepCall(CallId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TagsCall(CallId);

enum Call {
    Make {
        terminal: TerminalViewId,
        cwd: Dir,
        runs: RunsOwned,
        size: Size,
    },
    Close(Shut),
    Shut(Vec<Shut>),
    Reap(TerminalKey),
    Sleep(TerminalKey),
    Tags,
}

pub enum RunsOwned {
    Shell(Shell),
    Command {
        program: String,
        args: Vec<String>,
        env: MuxEnv,
    },
    ResumeInShell {
        shell: Shell,
        kind: ShellKind,
        argv: ResumeArgv,
    },
}

impl RunsOwned {
    pub(super) fn prepend_arg(&mut self, arg: String) -> Result<(), String> {
        match self {
            RunsOwned::Command { args, .. } => args.insert(0, arg),
            RunsOwned::ResumeInShell { argv, .. } => {
                let mut words = argv.words().to_vec();
                words.insert(1, arg);
                *argv = ResumeArgv::parse(words)?;
            }
            RunsOwned::Shell(_) => return Err("a shell has no command arguments".to_owned()),
        }
        Ok(())
    }

    fn runs(&self) -> Runs<'_> {
        match self {
            RunsOwned::Shell(shell) => Runs::Shell(shell),
            RunsOwned::Command { program, args, env } => Runs::Command { program, args, env },
            RunsOwned::ResumeInShell { shell, kind, argv } => Runs::ResumeInShell {
                shell,
                kind: *kind,
                argv,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shut {
    Key(TerminalKey),
    Tagged(ViewId),
}

pub enum Answer {
    Made {
        call: MakeCall,
        terminal: TerminalViewId,
        key: Result<TerminalKey, String>,
        at: Instant,
    },
    Closed(CloseCall, Result<bool, Unclosed>),
    Shut(ShutCall, Closed),
    Reaped(ReapCall, Result<(), String>),
    Slept(SleepCall, Result<(), String>),
    Tags(TagsCall, Result<Vec<(Tag, TerminalKey)>, String>),
}

pub enum Unclosed {
    Unlooked(String),
    Unshut(String),
}

pub enum Closed {
    All(Vec<bool>),
    Unlooked(String),
    Unshut { found: Vec<bool>, why: String },
}

pub struct Calls {
    sent: SyncSender<(CallId, Call)>,
    answers: Receiver<(CallId, Answer)>,
    called: u64,
    answered: u64,
}

impl Calls {
    pub fn start(wake: SyncSender<Command>) -> io::Result<Calls> {
        let (sent, calls) = mpsc::sync_channel(CALLS_MAX);
        let (answered, answers) = mpsc::sync_channel(CALLS_MAX);
        let thread = thread::Builder::new().name("layouts mux".to_owned());
        thread.spawn(move || run(&calls, &answered, &wake))?;
        Ok(Calls {
            sent,
            answers,
            called: 0,
            answered: 0,
        })
    }

    #[cfg(test)]
    #[must_use]
    pub fn dry() -> (Calls, Box<dyn std::any::Any>) {
        let (sent, calls) = mpsc::sync_channel(CALLS_MAX);
        let (answered, answers) = mpsc::sync_channel(CALLS_MAX);
        (
            Calls {
                sent,
                answers,
                called: 0,
                answered: 0,
            },
            Box::new((calls, answered)),
        )
    }

    pub fn out(&self) -> usize {
        assert!(
            self.answered <= self.called,
            "no call is answered before it is made"
        );
        let out = usize::try_from(self.called - self.answered).expect("calls out fit in usize");
        assert!(out <= CALLS_MAX, "at most {CALLS_MAX} calls are out");
        out
    }

    pub fn room(&self) -> bool {
        self.out() < CALLS_MAX
    }

    pub fn make(
        &mut self,
        terminal: TerminalViewId,
        cwd: Dir,
        runs: RunsOwned,
        size: Size,
    ) -> Option<MakeCall> {
        let call = Call::Make {
            terminal,
            cwd,
            runs,
            size,
        };
        self.call(call).map(MakeCall)
    }

    pub fn close(&mut self, shut: Shut) -> Option<CloseCall> {
        self.call(Call::Close(shut)).map(CloseCall)
    }

    pub fn shut(&mut self, shuts: Vec<Shut>) -> Option<ShutCall> {
        assert!(
            shuts.len() <= VIEWS_MAX,
            "at most {VIEWS_MAX} views are kept"
        );
        self.call(Call::Shut(shuts)).map(ShutCall)
    }

    pub fn reap(&mut self, key: TerminalKey) -> Option<ReapCall> {
        self.call(Call::Reap(key)).map(ReapCall)
    }

    pub fn sleep(&mut self, key: TerminalKey) -> Option<SleepCall> {
        self.call(Call::Sleep(key)).map(SleepCall)
    }

    pub fn tags(&mut self) -> Option<TagsCall> {
        self.call(Call::Tags).map(TagsCall)
    }

    fn call(&mut self, call: Call) -> Option<CallId> {
        if !self.room() {
            return None;
        }
        let id = CallId(self.called.checked_add(1).expect("calls fit in u64"));
        let sent = self.sent.try_send((id, call));
        assert!(
            !matches!(sent, Err(TrySendError::Disconnected(_))),
            "lune-mux is called as long as layouts hand calls over"
        );
        assert!(
            sent.is_ok(),
            "no more calls wait than are out, and fewer are out than fit"
        );
        self.called = id.0;
        assert!(self.out() > 0, "a call just made is out");
        Some(id)
    }

    pub fn answered(&mut self) -> Option<Answer> {
        let answered = self.answers.try_recv();
        assert!(
            !matches!(answered, Err(TryRecvError::Disconnected)),
            "lune-mux is called as long as layouts await an answer"
        );
        let (id, answer) = answered.ok()?;
        assert!(self.out() > 0, "an answer is to a call that is out");
        assert_eq!(
            id.0,
            self.answered + 1,
            "lune-mux answers each call once, in the order asked"
        );
        self.answered = id.0;
        Some(answer)
    }
}

fn run(
    calls: &Receiver<(CallId, Call)>,
    answered: &SyncSender<(CallId, Answer)>,
    wake: &SyncSender<Command>,
) {
    for (id, call) in calls {
        if answered.send((id, answer(id, call))).is_err() {
            return;
        }
        match wake.try_send(Command::Answered) {
            Ok(()) | Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }
}

fn answer(id: CallId, call: Call) -> Answer {
    match call {
        Call::Make {
            terminal,
            cwd,
            runs,
            size,
        } => {
            let key = Terminals.made(&cwd, runs.runs(), tag(terminal.view()), size);
            Answer::Made {
                call: MakeCall(id),
                terminal,
                key: key.map_err(|failure| failure.to_string()),
                at: Instant::now(),
            }
        }
        Call::Close(shut) => Answer::Closed(CloseCall(id), closed(shut)),
        Call::Shut(shuts) => Answer::Shut(ShutCall(id), shut(&shuts)),
        Call::Reap(key) => {
            let reaped = Terminals.closed(key).map_err(|failure| failure.to_string());
            Answer::Reaped(ReapCall(id), reaped)
        }
        Call::Sleep(key) => {
            let slept = Terminals.closed(key).map_err(|failure| failure.to_string());
            Answer::Slept(SleepCall(id), slept)
        }
        Call::Tags => {
            let tags = Terminals.tags().map_err(|failure| failure.to_string());
            Answer::Tags(TagsCall(id), tags)
        }
    }
}

fn looked(shuts: &[Shut]) -> Result<Vec<(Tag, TerminalKey)>, String> {
    if shuts.iter().any(|shut| matches!(shut, Shut::Tagged(_))) {
        Terminals.tags().map_err(|failure| failure.to_string())
    } else {
        Ok(Vec::new())
    }
}

fn key_of(shut: Shut, tags: &[(Tag, TerminalKey)]) -> Option<TerminalKey> {
    match shut {
        Shut::Key(key) => Some(key),
        Shut::Tagged(view) => tags
            .iter()
            .find(|(tag, _)| tagged(tag) == Some(view))
            .map(|(_, key)| *key),
    }
}

fn closed(shut: Shut) -> Result<bool, Unclosed> {
    let tags = looked(slice::from_ref(&shut)).map_err(Unclosed::Unlooked)?;
    let Some(key) = key_of(shut, &tags) else {
        return Ok(false);
    };
    let closed = Terminals.closed(key);
    closed.map_err(|failure| Unclosed::Unshut(failure.to_string()))?;
    Ok(true)
}

fn shut(shuts: &[Shut]) -> Closed {
    assert!(
        shuts.len() <= VIEWS_MAX,
        "at most {VIEWS_MAX} views are kept"
    );
    let tags = match looked(shuts) {
        Ok(tags) => tags,
        Err(why) => return Closed::Unlooked(why),
    };
    let mut found = Vec::with_capacity(shuts.len());
    for &shut in shuts {
        let key = key_of(shut, &tags);
        if let Some(key) = key
            && let Err(failure) = Terminals.closed(key)
        {
            let why = failure.to_string();
            return Closed::Unshut { found, why };
        }
        found.push(key.is_some());
    }
    assert_eq!(
        found.len(),
        shuts.len(),
        "each terminal is closed, in order"
    );
    Closed::All(found)
}
