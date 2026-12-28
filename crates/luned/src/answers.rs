use std::fmt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use lune_domain::agent::Harness;
use lune_domain::mux::TerminalKey;
use lune_protocol::program_status::ProgramPhase;
use lune_protocol::shell::Doing;

use crate::api::{WaitingResponse, answer_request, waiting_response};
use crate::choices::{CHOICES_MAX, Choices, Moves, PromptStyle, SCREEN_LINES_MAX, Seen};
use crate::log;
use crate::mux::Failure;
use crate::mux::own::api::{self as mux, Named, pressed};
use crate::mux::own::server::{
    Foreground, Is, Looked, PRESSES_MAX, Pressed, SEND_PRESSES_MAX, Shown, Terminals,
};
use crate::transcripts;

pub const ANSWER_BYTES_MAX: usize = 64 * 1024;

const SAID_CHARS_MAX: usize = 4000;

const MOVED_LOOKS_MAX: u32 = 20;

const MOVED_LOOK: Duration = Duration::from_millis(50);

const PASTE_SHOWN_MAX: Duration = Duration::from_secs(3);

const PASTE_SETTLE: Duration = Duration::from_millis(300);

const _: () = assert!(
    PASTE_SHOWN_MAX
        .saturating_add(PASTE_SETTLE)
        .saturating_add(MOVED_LOOK.saturating_mul(MOVED_LOOKS_MAX))
        .as_millis()
        < crate::client::ANSWER.waits().as_millis(),
    "an answer pasted and entered is done within the time lune waits for it"
);

const CHANGED: &str = "the screen changed since it was read: read it again";

#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    shown: Shown,
    asked: Asked,
}

#[derive(Debug, PartialEq, Eq)]
enum Asked {
    Text(String),
    Choice { index: usize, label: String },
    Escape,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Runs {
    Claude { transcript: Option<PathBuf> },
    Codex { transcript: Option<PathBuf> },
    Pi { transcript: Option<PathBuf> },
    Antigravity { transcript: Option<PathBuf> },
    Unread(String),
}

#[derive(Debug)]
pub enum Unanswered {
    Changed,
    Refused(String),
    LeftUnsent(String),
    Unreached(Failure),
}

impl From<Failure> for Unanswered {
    fn from(failure: Failure) -> Self {
        Unanswered::Unreached(failure)
    }
}

impl fmt::Display for Unanswered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unanswered::Changed => f.write_str(CHANGED),
            Unanswered::Refused(why) | Unanswered::LeftUnsent(why) => f.write_str(why),
            Unanswered::Unreached(failure) => write!(f, "{failure}"),
        }
    }
}

impl std::error::Error for Unanswered {}

impl Answer {
    pub fn of(
        shown: Option<u64>,
        answer: Option<answer_request::Answer>,
    ) -> Result<Answer, String> {
        let unshown = || "it names no screen it answers".to_owned();
        let shown = shown.map(Shown::of).ok_or_else(unshown)?;
        let asked = match answer {
            None => return Err("it gives no answer".to_owned()),
            Some(answer_request::Answer::Text(text)) => {
                if text.trim().is_empty() {
                    return Err("the answer's text is blank".to_owned());
                }
                if text.len() > ANSWER_BYTES_MAX {
                    return Err(format!(
                        "the answer's text is over {ANSWER_BYTES_MAX} bytes"
                    ));
                }
                Asked::Text(text)
            }
            Some(answer_request::Answer::Choice(answer_request::Choice { index, label })) => {
                let index = usize::try_from(index)
                    .ok()
                    .filter(|index| *index < CHOICES_MAX);
                let past = || format!("the choice is past the {CHOICES_MAX} of any menu");
                let index = index.ok_or_else(past)?;
                if label.trim().is_empty() {
                    return Err("the choice's label is blank".to_owned());
                }
                if label.len() > ANSWER_BYTES_MAX {
                    return Err(format!(
                        "the choice's label is over {ANSWER_BYTES_MAX} bytes"
                    ));
                }
                Asked::Choice { index, label }
            }
            Some(answer_request::Answer::Escape(())) => Asked::Escape,
        };
        Ok(Answer { shown, asked })
    }
}

pub fn waiting(key: TerminalKey, runs: &Runs) -> Result<WaitingResponse, Failure> {
    use waiting_response::Asks;
    let Looked { text, shown } = Terminals.looked(key)?;
    let screen = tail(&text, SCREEN_LINES_MAX);
    let (asks, said) = match runs {
        Runs::Unread(why) => (Asks::Unread(why.clone()), None),
        Runs::Claude { transcript } => {
            let asks = seen_asks(&screen, PromptStyle::Claude);
            (asks, transcript.as_deref().and_then(said_in))
        }
        Runs::Codex { transcript } => {
            let asks = seen_asks(&screen, PromptStyle::Codex);
            (asks, transcript.as_deref().and_then(codex_said_in))
        }
        Runs::Pi { transcript: _ } => {
            let asks = seen_asks(&screen, PromptStyle::Pi);
            (asks, None)
        }
        Runs::Antigravity { transcript: _ } => {
            let asks = seen_asks(&screen, PromptStyle::Antigravity);
            (asks, None)
        }
    };
    Ok(WaitingResponse {
        screen,
        shown: shown.said(),
        asks: Some(asks),
        said,
    })
}

pub fn answer(key: TerminalKey, runs: &Runs, answer: Answer) -> Result<(), Unanswered> {
    let style = match runs {
        Runs::Claude { .. } => PromptStyle::Claude,
        Runs::Codex { .. } => PromptStyle::Codex,
        Runs::Pi { .. } => PromptStyle::Pi,
        Runs::Antigravity { .. } => PromptStyle::Antigravity,
        Runs::Unread(why) => return Err(Unanswered::Refused(why.clone())),
    };
    let Answer { shown, asked } = answer;
    let looked = Terminals.looked(key)?;
    if looked.shown != shown {
        return Err(Unanswered::Changed);
    }
    match (
        asked,
        Seen::of_style(&tail(&looked.text, SCREEN_LINES_MAX), style),
    ) {
        (Asked::Escape, _) => press(key, shown, vec![named_key(Named::Escape)]),
        (Asked::Text(_) | Asked::Choice { .. }, Seen::TooMany(count)) => {
            Err(Unanswered::Refused(too_many(count)))
        }
        (Asked::Text(_) | Asked::Choice { .. }, Seen::Alone(chosen)) => {
            Err(Unanswered::Refused(alone(&chosen)))
        }
        (Asked::Text(_), Seen::Menu(menu)) => {
            let count = menu.labels().len();
            let why = format!("the screen shows {count} choices: answer with one of them");
            Err(Unanswered::Refused(why))
        }
        (Asked::Text(text), Seen::Words) => {
            let pasted = pressed::Event::Paste(mux::Paste { text });
            press(key, shown, vec![pasted])?;
            entered_after_paste(key, shown, style)
        }
        (Asked::Choice { .. }, Seen::Words) => Err(Unanswered::Refused(
            "the screen shows no choices".to_owned(),
        )),
        (Asked::Choice { index, label }, Seen::Menu(menu)) => {
            let moves = match menu.moves_to(index, &label).map_err(Unanswered::Refused)? {
                Moves::Up(steps) => vec![named_key(Named::Up); steps],
                Moves::Down(steps) => vec![named_key(Named::Down); steps],
                Moves::Stay => return press(key, shown, vec![named_key(Named::Enter)]),
            };
            assert!(
                !moves.is_empty() && moves.len() <= PRESSES_MAX,
                "{} moves",
                moves.len()
            );
            press(key, shown, moves)?;
            entered_at(key, &menu, index, style)
        }
    }
}

const DELIVER_TRIES_MAX: u32 = 8;

const DELIVER_PAUSE: Duration = Duration::from_millis(250);

const _: () = assert!(DELIVER_TRIES_MAX > 0);

pub const CONTINUE_AFTER_RESTART: &str =
    "lune restarted while you were working; background commands may have stopped. Please continue.";

const SHELL_NAMES: [&str; 12] = [
    "sh", "bash", "zsh", "fish", "dash", "ash", "ksh", "csh", "tcsh", "nu", "elvish", "xonsh",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContinueSkip {
    PlainShell,
    UserTyped,
    WaitingForUser(String),
    AlreadyWorking,
    TerminalGone,
    Failed(String),
}

impl fmt::Display for ContinueSkip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContinueSkip::PlainShell => f.write_str("returned to shell"),
            ContinueSkip::UserTyped => f.write_str("user started typing"),
            ContinueSkip::WaitingForUser(why) | ContinueSkip::Failed(why) => f.write_str(why),
            ContinueSkip::AlreadyWorking => f.write_str("already working"),
            ContinueSkip::TerminalGone => f.write_str("terminal ended"),
        }
    }
}

#[must_use]
pub fn is_shell_doing(doing: Option<&Doing>) -> bool {
    matches!(
        doing,
        Some(Doing::Ready | Doing::Ended { .. } | Doing::Stopped { .. })
    )
}

#[must_use]
pub fn is_shell_foreground(front: Option<&Foreground>, shell_name: &str) -> bool {
    let Some(front) = front else {
        return true;
    };
    let Some(first) = front.argv.first() else {
        return true;
    };
    let stripped = first.trim_start_matches('-');
    let base = Path::new(stripped)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(stripped);
    base == shell_name || SHELL_NAMES.contains(&base)
}

pub fn deliver_continue(
    key: TerminalKey,
    agent_id: &crate::process::AgentId,
    harness: Option<Harness>,
    shell_name: &str,
) -> Result<(), ContinueSkip> {
    let style = match harness {
        Some(Harness::ClaudeCode) => Some(PromptStyle::Claude),
        Some(Harness::Codex) => Some(PromptStyle::Codex),
        Some(Harness::Pi) => Some(PromptStyle::Pi),
        Some(Harness::Antigravity) => Some(PromptStyle::Antigravity),
        None => None,
    };
    for attempt in 0..DELIVER_TRIES_MAX {
        let terminal = Terminals
            .terminal(key)
            .map_err(|failure| ContinueSkip::Failed(failure.to_string()))?;
        let Some(terminal) = terminal else {
            return Err(ContinueSkip::TerminalGone);
        };
        let Is::Running {
            root,
            front,
            doing,
            last_input_at,
            statuses,
            ..
        } = &terminal.is
        else {
            return Err(ContinueSkip::TerminalGone);
        };
        if last_input_at.is_some() {
            return Err(ContinueSkip::UserTyped);
        }
        if is_shell_doing(doing.as_ref()) {
            return Err(ContinueSkip::PlainShell);
        }
        let agent_alive = crate::process::start(agent_id.pid().get())
            .is_some_and(|start| start == *agent_id.start());
        if !agent_alive {
            return Err(ContinueSkip::PlainShell);
        }
        let front_pid = front.as_ref().map(|f| f.pid.get());
        let shell_hosted_in_front_group = front_pid == Some(root.get())
            && crate::process::pgid(agent_id.pid().get()) == Some(root.get());
        if is_shell_foreground(front.as_ref(), shell_name) && !shell_hosted_in_front_group {
            return Err(ContinueSkip::PlainShell);
        }
        let mut parent_cache = std::collections::HashMap::new();
        if !crate::resume::synthesize::agent_owns_foreground(
            agent_id.pid().get(),
            root.get(),
            front_pid,
            &mut parent_cache,
        ) {
            return Err(ContinueSkip::Failed(
                "agent is not in the foreground".to_owned(),
            ));
        }
        if statuses
            .children()
            .iter()
            .any(|child| matches!(child.status.phase, ProgramPhase::Blocked { .. }))
            || matches!(
                statuses.root.as_ref().map(|root| &root.phase),
                Some(ProgramPhase::Blocked { .. })
            )
        {
            return Err(ContinueSkip::WaitingForUser(
                "agent waiting for input".to_owned(),
            ));
        }
        if matches!(
            statuses.root.as_ref().map(|root| &root.phase),
            Some(ProgramPhase::Working { .. })
        ) {
            return Err(ContinueSkip::AlreadyWorking);
        }
        let looked = Terminals
            .looked(key)
            .map_err(|failure| ContinueSkip::Failed(failure.to_string()))?;
        if let Some(style) = style {
            match Seen::of_style(&tail(&looked.text, SCREEN_LINES_MAX), style) {
                Seen::Words => {}
                Seen::Menu(_) => {
                    return Err(ContinueSkip::WaitingForUser(
                        "agent showing a choice menu".to_owned(),
                    ));
                }
                Seen::TooMany(_) | Seen::Alone(_) => {
                    return Err(ContinueSkip::WaitingForUser(
                        "agent showing a prompt dialog".to_owned(),
                    ));
                }
            }
        }
        let pasted = pressed::Event::Paste(mux::Paste {
            text: CONTINUE_AFTER_RESTART.to_owned(),
        });
        match press(key, looked.shown, vec![pasted]) {
            Ok(()) => {
                let sent = match style {
                    Some(style) => entered_after_paste(key, looked.shown, style),
                    None => enter_after_raw_paste(key, looked.shown),
                };
                return sent.map_err(|err| ContinueSkip::Failed(err.to_string()));
            }
            Err(Unanswered::Changed) => {
                if attempt + 1 < DELIVER_TRIES_MAX {
                    thread::sleep(DELIVER_PAUSE);
                }
            }
            Err(other) => return Err(ContinueSkip::Failed(other.to_string())),
        }
    }
    Err(ContinueSkip::Failed(
        "terminal screen kept changing".to_owned(),
    ))
}

pub fn deliver_prompt(key: TerminalKey, harness: Harness, text: &str) -> Result<(), Unanswered> {
    if text.trim().is_empty() {
        return Err(Unanswered::Refused("the prompt is blank".to_owned()));
    }
    if text.len() > ANSWER_BYTES_MAX {
        return Err(Unanswered::Refused(format!(
            "the prompt is over {ANSWER_BYTES_MAX} bytes"
        )));
    }
    assert_ne!(text.trim(), "");
    assert!(text.len() <= ANSWER_BYTES_MAX);
    for attempt in 0..DELIVER_TRIES_MAX {
        match harness {
            Harness::ClaudeCode => {
                let runs = Runs::Claude { transcript: None };
                let waited = waiting(key, &runs)?;
                match waited.asks {
                    Some(waiting_response::Asks::Words(())) => {}
                    Some(waiting_response::Asks::Menu(_)) => {
                        return Err(Unanswered::Refused(
                            "terminal shows a menu instead of its input box".to_owned(),
                        ));
                    }
                    Some(waiting_response::Asks::Unread(why)) => {
                        return Err(Unanswered::Refused(why));
                    }
                    None => {
                        return Err(Unanswered::Refused(
                            "luned read nothing from the terminal screen".to_owned(),
                        ));
                    }
                }
                let answer_req = Answer {
                    shown: Shown::of(waited.shown),
                    asked: Asked::Text(text.to_owned()),
                };
                match answer(key, &runs, answer_req) {
                    Ok(()) => return Ok(()),
                    Err(Unanswered::Changed) => {
                        if attempt + 1 < DELIVER_TRIES_MAX {
                            thread::sleep(DELIVER_PAUSE);
                        }
                    }
                    Err(other) => return Err(other),
                }
            }
            Harness::Pi | Harness::Antigravity | Harness::Codex => {
                let looked = Terminals.looked(key)?;
                let pasted = pressed::Event::Paste(mux::Paste {
                    text: text.to_owned(),
                });
                match press(key, looked.shown, vec![pasted]) {
                    Ok(()) => return enter_after_raw_paste(key, looked.shown),
                    Err(Unanswered::Changed) => {
                        if attempt + 1 < DELIVER_TRIES_MAX {
                            thread::sleep(DELIVER_PAUSE);
                        }
                    }
                    Err(other) => return Err(other),
                }
            }
        }
    }
    Err(Unanswered::Changed)
}

pub struct SendInput(Vec<pressed::Event>);

impl SendInput {
    pub fn parse(pressed: Vec<mux::Pressed>) -> Result<Self, String> {
        if pressed.is_empty() {
            return Err("it gives no input to send".to_owned());
        }
        if pressed.len() > SEND_PRESSES_MAX {
            return Err(format!(
                "it gives {} inputs, over the {SEND_PRESSES_MAX} luned sends at once",
                pressed.len()
            ));
        }
        let count = pressed.len();
        let mut events = Vec::with_capacity(count);
        let mut bytes = 0usize;
        for item in pressed {
            let Some(event) = item.event else {
                return Err("an input event is missing".to_owned());
            };
            match &event {
                pressed::Event::Paste(paste) => {
                    bytes = bytes.saturating_add(paste.text.len());
                }
                pressed::Event::Key(key) => {
                    bytes = bytes.saturating_add(key.text.len());
                }
            }
            if bytes > ANSWER_BYTES_MAX {
                return Err(format!(
                    "the input payload is over {ANSWER_BYTES_MAX} bytes"
                ));
            }
            events.push(event);
        }
        assert_eq!(events.len(), count);
        assert!((1..=SEND_PRESSES_MAX).contains(&events.len()));
        Ok(Self(events))
    }

    pub fn send(&self, key: TerminalKey) -> Result<(), Unanswered> {
        for _ in 0..MOVED_LOOKS_MAX {
            let looked = Terminals.looked(key)?;
            match Terminals.send_pressed(key, looked.shown, self.0.clone())? {
                Pressed::Done => return Ok(()),
                Pressed::Changed => thread::sleep(MOVED_LOOK),
            }
        }
        Err(Unanswered::Changed)
    }
}

pub fn dump_terminal(key: TerminalKey, dumped: mux::Dumped) -> Result<mux::DumpResponse, Failure> {
    Terminals.dumped(key, dumped)
}

fn paste_settled(key: TerminalKey, before: Shown) {
    let until = Instant::now() + PASTE_SHOWN_MAX;
    while Instant::now() < until {
        let looked = Terminals.looked(key);
        if looked.is_ok_and(|looked| looked.shown != before) {
            break;
        }
        thread::sleep(MOVED_LOOK);
    }
    thread::sleep(PASTE_SETTLE);
}

fn enter_after_raw_paste(key: TerminalKey, before: Shown) -> Result<(), Unanswered> {
    paste_settled(key, before);
    for _ in 0..MOVED_LOOKS_MAX {
        let looked = Terminals.looked(key)?;
        match Terminals.pressed(key, looked.shown, vec![named_key(Named::Enter)])? {
            Pressed::Done => return Ok(()),
            Pressed::Changed => thread::sleep(MOVED_LOOK),
        }
    }
    Err(Unanswered::LeftUnsent(
        "the words were pasted and left unsent: the screen changed each time Enter was to be \
         pressed"
            .to_owned(),
    ))
}

fn press(key: TerminalKey, shown: Shown, events: Vec<pressed::Event>) -> Result<(), Unanswered> {
    match Terminals.pressed(key, shown, events)? {
        Pressed::Done => Ok(()),
        Pressed::Changed => Err(Unanswered::Changed),
    }
}

fn entered_at(
    key: TerminalKey,
    asked: &Choices,
    index: usize,
    style: PromptStyle,
) -> Result<(), Unanswered> {
    let label = &asked.labels()[index];
    for _ in 0..MOVED_LOOKS_MAX {
        let Looked { text, shown } = Terminals.looked(key)?;
        let there = match Seen::of_style(&tail(&text, SCREEN_LINES_MAX), style) {
            Seen::Menu(menu) => menu.at() == index && menu.asks_as(asked),
            Seen::Words | Seen::TooMany(_) | Seen::Alone(_) => false,
        };
        if there {
            match Terminals.pressed(key, shown, vec![named_key(Named::Enter)])? {
                Pressed::Done => return Ok(()),
                Pressed::Changed => {}
            }
        }
        thread::sleep(MOVED_LOOK);
    }
    let number = index + 1;
    let why =
        format!("the cursor did not reach choice {number}, {label:?}, so Enter was not pressed");
    Err(Unanswered::Refused(why))
}

fn entered_after_paste(
    key: TerminalKey,
    before: Shown,
    style: PromptStyle,
) -> Result<(), Unanswered> {
    paste_settled(key, before);
    for _ in 0..MOVED_LOOKS_MAX {
        let Looked { text, shown } = Terminals.looked(key)?;
        match Seen::of_style(&tail(&text, SCREEN_LINES_MAX), style) {
            Seen::Words => {}
            Seen::Menu(_) | Seen::TooMany(_) | Seen::Alone(_) => {
                return Err(Unanswered::LeftUnsent(
                    "the words were pasted and left unsent: the screen showed choices when \
                     Enter was to be pressed"
                        .to_owned(),
                ));
            }
        }
        match Terminals.pressed(key, shown, vec![named_key(Named::Enter)])? {
            Pressed::Done => return Ok(()),
            Pressed::Changed => thread::sleep(MOVED_LOOK),
        }
    }
    Err(Unanswered::LeftUnsent(
        "the words were pasted and left unsent: the screen changed each time Enter was to be \
         pressed"
            .to_owned(),
    ))
}

fn too_many(count: usize) -> String {
    assert!(count > CHOICES_MAX, "{count} choices are read");
    format!("the screen shows {count} choices, over the {CHOICES_MAX} luned reads")
}

fn alone(chosen: &str) -> String {
    format!("the screen's cursor is on {chosen:?}, with no choices luned reads beside it")
}

fn tail(text: &str, lines_max: usize) -> String {
    let shown: Vec<&str> = text.trim_end().lines().collect();
    let kept = shown[shown.len().saturating_sub(lines_max)..].join("\n");
    assert!(
        kept.lines().count() <= lines_max,
        "{} lines kept",
        kept.lines().count()
    );
    kept
}

fn seen_asks(screen: &str, style: PromptStyle) -> waiting_response::Asks {
    use waiting_response::Asks;
    match Seen::of_style(screen, style) {
        Seen::Words => Asks::Words(()),
        Seen::Menu(menu) => Asks::Menu(waiting_response::Menu {
            choices: menu.labels().to_vec(),
            chosen: u32::try_from(menu.at()).expect("a menu's choices are few"),
        }),
        Seen::TooMany(count) => Asks::Unread(too_many(count)),
        Seen::Alone(chosen) => Asks::Unread(alone(&chosen)),
    }
}

fn said_in(transcript: &Path) -> Option<String> {
    match transcripts::last_said(transcript, SAID_CHARS_MAX) {
        Ok(said) => said,
        Err(error) => {
            log::say(&format!(
                "{} is unread, so no last words: {error}",
                transcript.display()
            ));
            None
        }
    }
}

fn codex_said_in(transcript: &Path) -> Option<String> {
    match transcripts::codex_last_said(transcript, SAID_CHARS_MAX) {
        Ok(said) => said,
        Err(error) => {
            log::say(&format!(
                "{} is unread, so no last words: {error}",
                transcript.display()
            ));
            None
        }
    }
}

fn named_key(named: Named) -> pressed::Event {
    pressed::Event::Key(mux::Key {
        press: mux::Press::Down.into(),
        modifiers: Some(mux::Modifiers::default()),
        key: Some(mux::key::Key::Named(named.into())),
        text: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_is_its_last_lines_with_no_blank_end() {
        let text = format!(
            "{}\n\n\n",
            (1..=50)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        );
        let screen = tail(&text, SCREEN_LINES_MAX);
        assert_eq!(screen.lines().count(), SCREEN_LINES_MAX);
        assert!(
            screen.starts_with("11\n") && screen.ends_with("\n50"),
            "{screen}"
        );
    }

    #[test]
    fn an_answer_is_read_from_what_was_asked() {
        use answer_request::Answer as Said;
        let asked = |asked: Asked| {
            Ok(Answer {
                shown: Shown::of(7),
                asked,
            })
        };
        let text = |text: &str| Answer::of(Some(7), Some(Said::Text(text.to_owned())));
        assert_eq!(
            text("yes, go on"),
            asked(Asked::Text("yes, go on".to_owned()))
        );
        assert_eq!(text(" \n "), Err("the answer's text is blank".to_owned()));
        let long = "x".repeat(ANSWER_BYTES_MAX + 1);
        assert_eq!(
            text(&long),
            Err(format!(
                "the answer's text is over {ANSWER_BYTES_MAX} bytes"
            ))
        );
        assert_eq!(
            Answer::of(Some(7), Some(Said::Escape(()))),
            asked(Asked::Escape)
        );
        assert_eq!(
            Answer::of(Some(7), None),
            Err("it gives no answer".to_owned())
        );
        let unshown = Answer::of(None, Some(Said::Escape(())));
        assert_eq!(unshown, Err("it names no screen it answers".to_owned()));
        let chose = |index: u32, label: &str| {
            let choice = answer_request::Choice {
                index,
                label: label.to_owned(),
            };
            Answer::of(Some(7), Some(Said::Choice(choice)))
        };
        let no = Asked::Choice {
            index: 2,
            label: "No".to_owned(),
        };
        assert_eq!(chose(2, "No"), asked(no));
        assert_eq!(
            chose(16, "No"),
            Err("the choice is past the 16 of any menu".to_owned())
        );
        assert_eq!(chose(1, " "), Err("the choice's label is blank".to_owned()));
        let over = format!("the choice's label is over {ANSWER_BYTES_MAX} bytes");
        assert_eq!(chose(1, &long), Err(over));
    }

    #[test]
    fn send_input_validation_enforces_bounds() {
        assert!(SendInput::parse(Vec::new()).is_err());
        assert!(SendInput::parse(vec![mux::Pressed { event: None }]).is_err());

        let too_many: Vec<mux::Pressed> = (0..=SEND_PRESSES_MAX)
            .map(|_| mux::Pressed {
                event: Some(named_key(Named::Enter)),
            })
            .collect();
        assert!(SendInput::parse(too_many).is_err());

        let oversized = vec![mux::Pressed {
            event: Some(pressed::Event::Paste(mux::Paste {
                text: "a".repeat(ANSWER_BYTES_MAX + 1),
            })),
        }];
        assert!(SendInput::parse(oversized).is_err());

        let valid = vec![
            mux::Pressed {
                event: Some(pressed::Event::Paste(mux::Paste {
                    text: "echo hi".to_owned(),
                })),
            },
            mux::Pressed {
                event: Some(named_key(Named::Enter)),
            },
        ];
        let parsed = SendInput::parse(valid).expect("valid send input");
        assert_eq!(parsed.0.len(), 2);
    }

    #[test]
    fn pi_and_antigravity_screens_map_to_words_and_menus() {
        use waiting_response::Asks;

        let pi_words = seen_asks("❯ waiting for input\n", PromptStyle::Pi);
        assert_eq!(pi_words, Asks::Words(()));

        let pi_menu = seen_asks(" Confirm?\n → Yes\n   No\n", PromptStyle::Pi);
        assert_eq!(
            pi_menu,
            Asks::Menu(waiting_response::Menu {
                choices: vec!["Yes".to_owned(), "No".to_owned()],
                chosen: 0,
            })
        );

        let agy_words = seen_asks("> enter prompt\n", PromptStyle::Antigravity);
        assert_eq!(agy_words, Asks::Words(()));

        let agy_menu = seen_asks(
            " Allow tool?\n   1. Yes\n ● 2. No\n",
            PromptStyle::Antigravity,
        );
        assert_eq!(
            agy_menu,
            Asks::Menu(waiting_response::Menu {
                choices: vec!["Yes".to_owned(), "No".to_owned()],
                chosen: 1,
            })
        );
    }
}
