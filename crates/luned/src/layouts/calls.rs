use std::io;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread;
use std::time::Instant;

use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Size, VIEWS_MAX, ViewId};
use lune_protocol::program_resume::{ResumeArgv, ShellKind};

use super::{Command, tagged};
use crate::Directory;
use crate::mux::Runs;
use crate::mux::own::server::Terminals;
use crate::shells::Shell;

pub const CALLS_MAX: usize = 64;

pub const UNCALLED: &str = "lune-mux has yet to answer what luned asked of it before";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CallId(u64);

pub enum Call {
    Make {
        cwd: Directory,
        runs: RunsOwned,
        tag: Vec<u8>,
        size: Size,
    },
    Close(Vec<Shut>),
    Tags,
}

pub enum RunsOwned {
    Shell(Shell),
    Command {
        program: String,
        args: Vec<String>,
    },
    ResumeInShell {
        shell: Shell,
        kind: ShellKind,
        argv: ResumeArgv,
    },
}

impl RunsOwned {
    fn runs(&self) -> Runs<'_> {
        match self {
            RunsOwned::Shell(shell) => Runs::Shell(shell),
            RunsOwned::Command { program, args } => Runs::Command { program, args },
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
        key: Result<TerminalKey, String>,
        at: Instant,
    },
    Closed(Closed),
    Tags(Result<Vec<(Vec<u8>, TerminalKey)>, String>),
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

    pub fn call(&mut self, call: Call) -> Option<CallId> {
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

    pub fn answered(&mut self) -> Option<(CallId, Answer)> {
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
        Some((id, answer))
    }
}

fn run(
    calls: &Receiver<(CallId, Call)>,
    answered: &SyncSender<(CallId, Answer)>,
    wake: &SyncSender<Command>,
) {
    for (id, call) in calls {
        if answered.send((id, answer(call))).is_err() {
            return;
        }
        match wake.try_send(Command::Answered) {
            Ok(()) | Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }
}

fn answer(call: Call) -> Answer {
    match call {
        Call::Make {
            cwd,
            runs,
            tag,
            size,
        } => {
            let key = Terminals.made(&cwd, runs.runs(), tag, size);
            Answer::Made {
                key: key.map_err(|failure| failure.to_string()),
                at: Instant::now(),
            }
        }
        Call::Close(shuts) => Answer::Closed(closed(&shuts)),
        Call::Tags => Answer::Tags(Terminals.tags().map_err(|failure| failure.to_string())),
    }
}

fn closed(shuts: &[Shut]) -> Closed {
    assert!(
        shuts.len() <= VIEWS_MAX,
        "at most {VIEWS_MAX} views are kept"
    );
    let looks = shuts.iter().any(|shut| matches!(shut, Shut::Tagged(_)));
    let tags = if looks {
        match Terminals.tags() {
            Ok(tags) => tags,
            Err(failure) => return Closed::Unlooked(failure.to_string()),
        }
    } else {
        Vec::new()
    };
    let mut found = Vec::with_capacity(shuts.len());
    for shut in shuts {
        let key = match shut {
            Shut::Key(key) => Some(*key),
            Shut::Tagged(view) => tags
                .iter()
                .find(|(tag, _)| tagged(tag) == Some(*view))
                .map(|(_, key)| *key),
        };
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
