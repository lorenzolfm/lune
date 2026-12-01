use std::io;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread;
use std::time::Instant;

use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Size, ViewId};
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
        runs: Owned,
        tag: Vec<u8>,
        size: Size,
    },
    Close(Vec<Shut>),
    Tags,
}

pub enum Owned {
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

impl Owned {
    fn runs(&self) -> Runs<'_> {
        match self {
            Owned::Shell(shell) => Runs::Shell(shell),
            Owned::Command { program, args } => Runs::Command { program, args },
            Owned::ResumeInShell { shell, kind, argv } => Runs::ResumeInShell {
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

pub struct Closed {
    pub found: Vec<bool>,
    pub unclosed: Option<Unclosed>,
}

pub enum Unclosed {
    Unlooked(String),
    Unshut(String),
}

pub struct Calls {
    sent: SyncSender<(CallId, Call)>,
    answers: Receiver<(CallId, Answer)>,
    called: u64,
    out: usize,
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
            out: 0,
        })
    }

    pub fn room(&self) -> bool {
        self.out < CALLS_MAX
    }

    pub fn call(&mut self, call: Call) -> Option<CallId> {
        if !self.room() {
            return None;
        }
        self.called = self.called.checked_add(1).expect("calls fit in u64");
        let id = CallId(self.called);
        let sent = self.sent.try_send((id, call));
        assert!(
            !matches!(sent, Err(TrySendError::Disconnected(_))),
            "lune-mux is called as long as layouts hand calls over"
        );
        assert!(
            sent.is_ok(),
            "no more calls wait than are out, and fewer are out than fit"
        );
        self.out += 1;
        assert!(self.out <= CALLS_MAX, "at most {CALLS_MAX} calls are out");
        Some(id)
    }

    pub fn answered(&mut self) -> Option<(CallId, Answer)> {
        let answered = self.answers.try_recv();
        assert!(
            !matches!(answered, Err(TryRecvError::Disconnected)),
            "lune-mux is called as long as layouts await an answer"
        );
        let answered = answered.ok()?;
        assert!(self.out > 0, "an answer is to a call that is out");
        assert!(answered.0.0 <= self.called, "an answer is to a call made");
        self.out -= 1;
        Some(answered)
    }
}

fn run(
    calls: &Receiver<(CallId, Call)>,
    answered: &SyncSender<(CallId, Answer)>,
    wake: &SyncSender<Command>,
) {
    for (id, call) in calls {
        if answered.send((id, ran(call))).is_err() {
            return;
        }
        match wake.try_send(Command::Answered) {
            Ok(()) | Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }
}

fn ran(call: Call) -> Answer {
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
    let looks = shuts.iter().any(|shut| matches!(shut, Shut::Tagged(_)));
    let tags = if looks {
        match Terminals.tags() {
            Ok(tags) => tags,
            Err(failure) => {
                return Closed {
                    found: Vec::new(),
                    unclosed: Some(Unclosed::Unlooked(failure.to_string())),
                };
            }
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
            return Closed {
                found,
                unclosed: Some(Unclosed::Unshut(failure.to_string())),
            };
        }
        found.push(key.is_some());
    }
    assert_eq!(
        found.len(),
        shuts.len(),
        "each terminal is closed, in order"
    );
    Closed {
        found,
        unclosed: None,
    }
}
