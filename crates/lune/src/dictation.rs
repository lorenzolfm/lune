use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use luned::dictation::DictationModel;
use luned::keys::SingleKeyShortcuts;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::brief;
use crate::cadence::Cadence;
use crate::clock::Moment;
use crate::menu::{self, Hint};
use crate::models::Fetched;
use crate::named::{self, Written};
use crate::sidebar::{self, ACCENT};
use crate::skills::{Name, Skill, Skills};
use crate::speech::{self, Listening, Spoken};
use crate::voiced::Voiced;

pub const KEY: (KeyCode, KeyModifiers) = (KeyCode::Char('r'), KeyModifiers::ALT);

const TAP: Duration = Duration::from_millis(300);

const REPEATS: Duration = Duration::from_millis(150);

const TITLE: &str = "Dictate";

const WRITING: &str = "Writing what you said…";

const ONLY_FIRST: &str = "Runs only if named first:";

const LEVELS: usize = 8;

const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

#[derive(Debug, PartialEq, Eq)]
pub struct Dictated {
    pub said: String,
    pub written: Written,
    pub sends: bool,
}

impl Dictated {
    fn of(said: String, skills: &Skills, ending: &Ending) -> Self {
        let written = written(&said, skills);
        let sends = ending.sends(&written);
        Dictated {
            said,
            written,
            sends,
        }
    }

    pub fn moved(self) -> Self {
        if self.written.command.is_none() {
            return self;
        }
        let written = Written::said(&self.said);
        Dictated {
            said: self.said,
            written,
            sends: false,
        }
    }
}

#[derive(Debug)]
pub struct Repeats {
    key: (KeyCode, KeyModifiers),
    last: Option<Instant>,
}

impl Repeats {
    pub fn of(key: (KeyCode, KeyModifiers)) -> Repeats {
        Repeats { key, last: None }
    }

    pub fn read(&mut self, key: KeyEvent, now: Instant) -> KeyEvent {
        if (key.code, key.modifiers) != self.key || key.kind == KeyEventKind::Release {
            return key;
        }
        let soon = self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < REPEATS);
        self.last = Some(now);
        match key.kind {
            KeyEventKind::Press if soon => KeyEvent {
                kind: KeyEventKind::Repeat,
                ..key
            },
            _ => key,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Changed,
    Close,
    Dictate,
    Download(Voiced),
    CancelFetch,
}

#[derive(Debug)]
pub struct Dictation {
    number: NonZeroU64,
    stage: Stage,
}

#[derive(Debug)]
enum Stage {
    Confirm {
        voiced: Voiced,
        model: DictationModel,
    },
    Fetching {
        got: u64,
        model: DictationModel,
    },
    Fetched,
    Hearing(Hearing),
    Naming {
        said: String,
        ending: Ending,
    },
    Wrong(String),
}

impl Stage {
    const fn dismiss(&self) -> Option<menu::OverlayDismiss> {
        match self {
            Self::Fetching { .. } => Some(menu::OverlayDismiss::ExceptEsc),
            Self::Fetched | Self::Wrong(_) => Some(menu::OverlayDismiss::OtherKeys),
            Self::Confirm { .. } | Self::Hearing(_) | Self::Naming { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopping {
    Writes,
    Sends,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    HoldOrTap,
    Toggle,
}

#[derive(Debug)]
struct Hearing {
    capture: Capture,
    stopping: Stopping,
    words: String,
    skills: Skills,
    listening: Listening,
}

#[derive(Debug)]
enum Capture {
    Live {
        key: Key,
        model: Model,
        levels: Vec<f32>,
    },
    Done(Ending),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Down(Instant),
    Tapped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Ending {
    Writes,
    Sends { showed: Option<Name> },
}

impl Ending {
    fn sends(&self, written: &Written) -> bool {
        matches!(self, Ending::Sends { showed } if *showed == written.command)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Model {
    Opening,
    Loading,
    Listening(Instant),
}

impl Dictation {
    pub fn hearing(
        number: NonZeroU64,
        listening: Listening,
        skills: Skills,
        stopping: Stopping,
        trigger: Trigger,
        now: Instant,
    ) -> Self {
        let key = match trigger {
            Trigger::HoldOrTap => Key::Down(now),
            Trigger::Toggle => Key::Tapped,
        };
        let hearing = Hearing {
            capture: Capture::Live {
                key,
                model: Model::Opening,
                levels: Vec::new(),
            },
            stopping,
            words: String::new(),
            skills,
            listening,
        };
        Dictation {
            number,
            stage: Stage::Hearing(hearing),
        }
    }

    pub fn confirm(voiced: Voiced, number: NonZeroU64, model: DictationModel) -> Self {
        Dictation {
            number,
            stage: Stage::Confirm { voiced, model },
        }
    }

    pub fn fetching(number: NonZeroU64, got: u64, model: DictationModel) -> Self {
        Dictation {
            number,
            stage: Stage::Fetching { got, model },
        }
    }

    pub fn wrong(number: NonZeroU64, why: &str) -> Self {
        assert!(!why.trim().is_empty(), "a wrong dictation says why");
        Dictation {
            number,
            stage: Stage::Wrong(why.to_owned()),
        }
    }

    pub fn number(&self) -> NonZeroU64 {
        self.number
    }

    pub fn hearing_now(&self) -> bool {
        matches!(self.stage, Stage::Hearing(_))
    }

    pub fn key(&mut self, key: &KeyEvent, now: Instant, shortcuts: SingleKeyShortcuts) -> Keyed {
        let pressed = key.kind == KeyEventKind::Press;
        let chord = (key.code, key.modifiers);
        let closes = menu::closes(key);
        let dismiss = self.stage.dismiss();
        let hearing = match &mut self.stage {
            Stage::Hearing(hearing) => hearing,
            Stage::Naming { .. } => {
                return if pressed && closes {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                };
            }
            Stage::Confirm { voiced, .. } => {
                return if !pressed {
                    Keyed::Nothing
                } else if chord == (KeyCode::Enter, KeyModifiers::NONE) {
                    Keyed::Download(*voiced)
                } else if closes {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                };
            }
            Stage::Fetching { .. } => {
                let dismiss = dismiss.expect("fetching stage defines overlay dismiss policy");
                return if !pressed {
                    Keyed::Nothing
                } else if closes {
                    Keyed::CancelFetch
                } else if chord == KEY {
                    Keyed::Dictate
                } else if dismiss.dismisses(key, shortcuts) {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                };
            }
            Stage::Fetched | Stage::Wrong(_) => {
                let dismiss =
                    dismiss.expect("fetched and wrong stages define overlay dismiss policy");
                return if !pressed {
                    Keyed::Nothing
                } else if chord == KEY {
                    Keyed::Dictate
                } else if dismiss.dismisses(key, shortcuts) {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                };
            }
        };
        if pressed && closes {
            return Keyed::Close;
        }
        let Capture::Live { key: held, .. } = &mut hearing.capture else {
            return Keyed::Nothing;
        };
        match (*held, key.kind) {
            (Key::Down(down), KeyEventKind::Release) if key.code == KEY.0 => {
                if now.saturating_duration_since(down) < TAP {
                    *held = Key::Tapped;
                } else {
                    hearing.finish(hearing.stopped(hearing.words.trim()));
                }
                Keyed::Changed
            }
            (Key::Down(_) | Key::Tapped, KeyEventKind::Press) if chord == KEY => {
                hearing.finish(hearing.stopped(hearing.words.trim()));
                Keyed::Changed
            }
            (Key::Down(_) | Key::Tapped, KeyEventKind::Press)
                if chord == (KeyCode::Enter, KeyModifiers::NONE) =>
            {
                let showed = written(hearing.words.trim(), &hearing.skills).command;
                hearing.finish(Ending::Sends { showed });
                Keyed::Changed
            }
            _ => Keyed::Nothing,
        }
    }

    #[must_use]
    pub fn unfocused(&mut self) -> bool {
        if let Stage::Hearing(hearing) = &mut self.stage
            && matches!(
                hearing.capture,
                Capture::Live {
                    key: Key::Down(_),
                    ..
                }
            )
        {
            hearing.finish(Ending::Writes);
            return true;
        }
        false
    }

    pub fn spoken(&mut self, spoken: Spoken, now: Instant) -> Option<Dictated> {
        let Stage::Hearing(hearing) = &mut self.stage else {
            return None;
        };
        match (spoken, &mut hearing.capture) {
            (Spoken::Loading, Capture::Live { model, .. }) => *model = Model::Loading,
            (Spoken::Listening | Spoken::CutIn, Capture::Live { model, .. }) => {
                *model = Model::Listening(now);
            }
            (Spoken::Level(level), Capture::Live { levels, .. }) => {
                if levels.len() == LEVELS {
                    levels.remove(0);
                }
                levels.push(level);
            }
            (
                Spoken::Loading | Spoken::Listening | Spoken::CutIn | Spoken::Level(_),
                Capture::Done(_),
            ) => {}
            (Spoken::Words(words), _) => hearing.words = words,
            (Spoken::Ended(Ok(text)), capture) => {
                let ending = match capture {
                    Capture::Done(ending) => ending.clone(),
                    Capture::Live { .. } => hearing.stopped(text.trim()),
                };
                if hearing.skills == Skills::Finding && named::marked(&text) {
                    self.stage = Stage::Naming { said: text, ending };
                    return None;
                }
                return Some(Dictated::of(text, &hearing.skills, &ending));
            }
            (Spoken::Ended(Err(why)), _) => self.stage = Stage::Wrong(why),
        }
        None
    }

    pub fn found(&mut self, skills: Result<Vec<Skill>, String>) -> Option<Dictated> {
        let skills = match skills {
            Ok(skills) => Skills::Found(skills),
            Err(why) => Skills::Failed(why),
        };
        match &mut self.stage {
            Stage::Hearing(hearing) => {
                hearing.skills = skills;
                None
            }
            Stage::Naming { said, ending } => Some(Dictated::of(said.clone(), &skills, ending)),
            Stage::Confirm { .. } | Stage::Fetching { .. } | Stage::Fetched | Stage::Wrong(_) => {
                None
            }
        }
    }

    pub fn fetched(&mut self, fetched: &Fetched) {
        match (&mut self.stage, fetched) {
            (Stage::Fetching { got, .. }, Fetched::Got(now)) => *got = *now,
            (Stage::Fetching { .. }, Fetched::Ended(Ok(()))) => self.stage = Stage::Fetched,
            (Stage::Fetching { .. }, Fetched::Ended(Err(why))) => {
                self.stage = Stage::Wrong(format!("The speech model did not come: {why}"));
            }
            _ => {}
        }
    }

    #[cfg(test)]
    pub fn turning(&self) -> bool {
        matches!(self.stage, Stage::Hearing(_) | Stage::Naming { .. })
    }

    fn listening_since(&self) -> Option<Instant> {
        let Stage::Hearing(hearing) = &self.stage else {
            return None;
        };
        match hearing.capture {
            Capture::Live {
                model: Model::Listening(since),
                ..
            } => Some(since),
            Capture::Live {
                model: Model::Opening | Model::Loading,
                ..
            }
            | Capture::Done(_) => None,
        }
    }

    pub fn draw(
        &self,
        buffer: &mut Buffer,
        over: Rect,
        now: Moment,
        shortcuts: SingleKeyShortcuts,
    ) -> (Cadence, Option<crate::cursor::CursorPlacement>) {
        let mut cadence = Cadence::default();
        let Some((inner, room)) = brief::room(over) else {
            return (cadence, None);
        };
        let dismiss = self.stage.dismiss();
        let ((mut lines, keys, right), spinner) = match &self.stage {
            Stage::Confirm { model, .. } => (confirm(inner, *model), None),
            Stage::Fetching { got, model } => (
                fetching(
                    *got,
                    *model,
                    inner,
                    shortcuts,
                    dismiss.expect("fetching stage defines overlay dismiss policy"),
                ),
                None,
            ),
            Stage::Fetched => {
                let said = "The speech model is in. Hold Alt r and talk, or tap it to talk \
                    with your hands free.";
                let lines = menu::wrap(said, inner, Style::new());
                let dismiss = dismiss.expect("fetched stage defines overlay dismiss policy");
                let keys = vec![
                    (Hint::Alt('r'), "Dictate"),
                    (dismiss.hint(shortcuts), "Close"),
                ];
                ((lines, keys, String::new()), None)
            }
            Stage::Wrong(why) => (
                wrong(
                    why,
                    inner,
                    shortcuts,
                    dismiss.expect("wrong stage defines overlay dismiss policy"),
                ),
                None,
            ),
            Stage::Hearing(hearing) => hearing.lines(inner, now),
            Stage::Naming { said, .. } => {
                let mut lines = menu::wrap(said.trim(), inner, Style::new());
                lines.push(Line::default());
                let dim = Style::new().fg(crate::moonlight::MUTE);
                let start = lines.len();
                lines.extend(menu::waiting(
                    WRITING,
                    inner,
                    dim,
                    sidebar::frame(now.system),
                ));
                let spinner = (lines.len() > start).then_some(start);
                ((lines, vec![(Hint::Esc, "Cancel")], String::new()), spinner)
            }
        };
        let footer = [Line::default(), menu::keys_line(inner, &keys)];
        let lines_room = room.saturating_sub(footer.len());
        let drained = lines.len().saturating_sub(lines_room);
        if drained > 0 {
            lines.drain(..drained);
        }
        lines.extend(footer);
        let width = u16::try_from(inner + 2)
            .unwrap_or(over.width)
            .min(over.width);
        let height = u16::try_from(lines.len() + 2)
            .unwrap_or(over.height)
            .min(over.height);
        let x = over.x + (over.width - width) / 2;
        let y = (over.bottom().saturating_sub(height + 1)).max(over.y);
        let area = Rect::new(x, y, width, height);
        menu::boxed(buffer, area, &menu::rule(TITLE, &right, inner), &lines);
        if inner > 0 && lines_room > 0 && spinner.is_some_and(|at| at >= drained) {
            cadence.spin();
        }
        if menu::rule_fits(TITLE, &right, inner)
            && let Some(since) = self.listening_since()
        {
            cadence.every_second(since, now.steady);
        }
        let content_area = crate::cursor::box_content(area);
        let cursor = crate::cursor::navigation_on_row(buffer, content_area, content_area.y);
        (cadence, cursor)
    }
}

impl Hearing {
    fn stopped(&self, said: &str) -> Ending {
        match self.stopping {
            Stopping::Writes => Ending::Writes,
            Stopping::Sends => Ending::Sends {
                showed: written(said, &self.skills).command,
            },
        }
    }

    fn finish(&mut self, ending: Ending) {
        self.capture = Capture::Done(ending);
        self.listening.finish();
    }

    fn lines(&self, inner: usize, now: Moment) -> (Shown, Option<usize>) {
        let dim = Style::new().fg(crate::moonlight::MUTE);
        let frame = sidebar::frame(now.system);
        let written = written(self.words.trim(), &self.skills);
        let words = written.to_string();
        let mut lines = menu::wrap(&words, inner, Style::new());
        if words.is_empty() {
            lines.clear();
        }
        if !written.only_first.is_empty() {
            let only = written.only_first.iter().map(|name| format!("/{name}"));
            let said = format!("{ONLY_FIRST} {}", only.collect::<Vec<_>>().join(", "));
            lines.push(Line::default());
            lines.extend(menu::wrap(&said, inner, Style::new().fg(sidebar::ERROR)));
        }
        let doing = match &self.capture {
            Capture::Done(_) => Some(WRITING),
            Capture::Live { model, .. } => match model {
                Model::Opening => Some("Opening the microphone…"),
                Model::Loading => Some("Reading the speech model in: go on talking…"),
                Model::Listening(_) if lines.is_empty() => {
                    lines.push(Line::styled(" Listening…", dim));
                    None
                }
                Model::Listening(_) => None,
            },
        };
        let mut spinner = None;
        if let Some(doing) = doing {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            let start = lines.len();
            lines.extend(menu::waiting(doing, inner, dim, frame));
            if lines.len() > start {
                spinner = Some(start);
            }
        }
        let (keys, right) = match &self.capture {
            Capture::Done(_) => (vec![(Hint::Esc, "Cancel")], String::new()),
            Capture::Live { key, model, levels } => {
                let keys = match (key, self.stopping) {
                    (Key::Down(_), Stopping::Writes) => {
                        vec![(Hint::Alt('r'), "Let go to write"), (Hint::Esc, "Cancel")]
                    }
                    (Key::Down(_), Stopping::Sends) => {
                        vec![(Hint::Alt('r'), "Let go to send"), (Hint::Esc, "Cancel")]
                    }
                    (Key::Tapped, Stopping::Writes) => vec![
                        (Hint::Alt('r'), "Write"),
                        (Hint::Enter, "Write and send"),
                        (Hint::Esc, "Cancel"),
                    ],
                    (Key::Tapped, Stopping::Sends) => {
                        vec![(Hint::Alt('r'), "Send"), (Hint::Esc, "Cancel")]
                    }
                };
                let heard = match model {
                    Model::Listening(since) => now.steady.saturating_duration_since(*since),
                    Model::Opening | Model::Loading => Duration::ZERO,
                };
                let seconds = heard.as_secs();
                let bars: String = levels.iter().map(|level| bar(*level)).collect();
                let right = format!("● {}:{:02} {bars}", seconds / 60, seconds % 60);
                (keys, right)
            }
        };
        ((lines, keys, right), spinner)
    }
}

fn written(said: &str, skills: &Skills) -> Written {
    match skills {
        Skills::Found(skills) => named::written(said, skills),
        Skills::Finding | Skills::Failed(_) => Written::said(said),
    }
}

type Shown = (Vec<Line<'static>>, Vec<(Hint, &'static str)>, String);

fn confirm(inner: usize, model: DictationModel) -> Shown {
    let said = format!(
        "Dictation needs lune's speech model ({} MB), downloaded once from Hugging Face.",
        speech::bytes(model) / 1_000_000
    );
    let lines = menu::wrap(&said, inner, Style::new());
    (
        lines,
        vec![(Hint::Enter, "Download"), (Hint::Esc, "Cancel")],
        String::new(),
    )
}

fn fetching(
    got: u64,
    model: DictationModel,
    inner: usize,
    shortcuts: SingleKeyShortcuts,
    dismiss: menu::OverlayDismiss,
) -> Shown {
    let total = speech::bytes(model);
    let said = format!(
        "lune fetches its speech model, once: {} of {} MB, from Hugging Face. It goes on \
         with this box closed. Dictate once it is in.",
        got / 1_000_000,
        total / 1_000_000
    );
    let mut lines = menu::wrap(&said, inner, Style::new());
    lines.push(Line::default());
    lines.push(progress(got, total, inner));
    let percent = got.min(total).saturating_mul(100) / total.max(1);
    (
        lines,
        vec![(Hint::Esc, "Cancel"), (dismiss.hint(shortcuts), "Close")],
        format!("{percent}%"),
    )
}

fn wrong(
    why: &str,
    inner: usize,
    shortcuts: SingleKeyShortcuts,
    dismiss: menu::OverlayDismiss,
) -> Shown {
    let lines = brief::paragraphs(why, inner, Style::new().fg(sidebar::ERROR));
    (
        lines,
        vec![
            (Hint::Alt('r'), "Try again"),
            (dismiss.hint(shortcuts), "Close"),
        ],
        String::new(),
    )
}

fn progress(got: u64, of: u64, inner: usize) -> Line<'static> {
    let room = inner.saturating_sub(2);
    let full = usize::try_from(got.min(of) * room as u64 / of.max(1)).unwrap_or(room);
    Line::from(vec![
        Span::raw(" "),
        Span::styled("━".repeat(full), Style::new().fg(ACCENT)),
        Span::styled(
            "━".repeat(room - full),
            Style::new().fg(crate::moonlight::MUTE),
        ),
    ])
}

fn bar(level: f32) -> char {
    let at = (level.clamp(0.0, 1.0) * (BARS.len() - 1) as f32).round() as usize;
    BARS[at.min(BARS.len() - 1)]
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, TryRecvError};
    use std::time::SystemTime;

    use super::*;
    use crate::moonlight;
    use crate::skills::Runs;

    fn alt_r(kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(KeyCode::Char('r'), KeyModifiers::ALT, kind)
    }

    fn pressed(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn hearing(releases: bool, at: Instant) -> (Dictation, Receiver<()>) {
        hearing_of(Skills::Found(Vec::new()), releases, at)
    }

    fn hearing_of(skills: Skills, releases: bool, at: Instant) -> (Dictation, Receiver<()>) {
        stopping_by(Stopping::Writes, skills, releases, at)
    }

    fn stopping_by(
        stopping: Stopping,
        skills: Skills,
        releases: bool,
        at: Instant,
    ) -> (Dictation, Receiver<()>) {
        let (listening, stop) = Listening::new();
        let trigger = if releases {
            Trigger::HoldOrTap
        } else {
            Trigger::Toggle
        };
        (
            Dictation::hearing(NonZeroU64::MIN, listening, skills, stopping, trigger, at),
            stop,
        )
    }

    fn skills(names: &[&str]) -> Vec<Skill> {
        let skill = |name: &&str| Skill {
            name: Name::new((*name).to_owned()).expect("a name"),
            description: String::new(),
            runs: Runs::ForAnyone,
        };
        names.iter().map(skill).collect()
    }

    fn ended(dictation: &mut Dictation, text: &str) -> Option<Dictated> {
        dictation.spoken(Spoken::Ended(Ok(text.to_owned())), Instant::now())
    }

    fn written(text: &str, sends: bool) -> Dictated {
        Dictated {
            said: text.to_owned(),
            written: Written::said(text),
            sends,
        }
    }

    fn runs(said: &str, name: &str, text: &str, sends: bool) -> Dictated {
        let command = Name::new(name.to_owned());
        let written = Written {
            command,
            text: text.to_owned(),
            only_first: Vec::new(),
        };
        Dictated {
            said: said.to_owned(),
            written,
            sends,
        }
    }

    #[test]
    fn a_hold_writes_what_you_said_as_the_key_is_let_go() {
        let at = Instant::now();
        let (mut dictation, stop) = hearing(true, at);
        let held = at + Duration::from_millis(100);
        assert_eq!(
            dictation.key(
                &alt_r(KeyEventKind::Repeat),
                held,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(stop.try_recv(), Err(TryRecvError::Empty));
        let let_go = KeyEvent::new_with_kind(
            KeyCode::Char('r'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert_eq!(
            dictation.key(
                &let_go,
                at + Duration::from_secs(2),
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Changed
        );
        assert_eq!(stop.try_recv(), Ok(()));
        assert_eq!(
            ended(&mut dictation, "Open a tab."),
            Some(written("Open a tab.", false))
        );
    }

    #[test]
    fn a_tap_listens_until_the_key_goes_down_again() {
        let at = Instant::now();
        let (mut dictation, stop) = hearing(true, at);
        let tapped = at + Duration::from_millis(150);
        assert_eq!(
            dictation.key(
                &alt_r(KeyEventKind::Release),
                tapped,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Changed
        );
        let typed = pressed(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(
            dictation.key(
                &typed,
                at + Duration::from_secs(1),
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(stop.try_recv(), Err(TryRecvError::Empty));
        let again = at + Duration::from_secs(9);
        assert_eq!(
            dictation.key(
                &alt_r(KeyEventKind::Press),
                again,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Changed
        );
        assert_eq!(stop.try_recv(), Ok(()));
    }

    #[test]
    fn where_no_key_is_told_let_go_the_key_taps() {
        let at = Instant::now();
        let (mut dictation, stop) = hearing(false, at);
        assert!(!dictation.unfocused());
        assert_eq!(stop.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(
            dictation.key(&alt_r(KeyEventKind::Press), at, SingleKeyShortcuts::Enabled),
            Keyed::Changed
        );
        assert_eq!(stop.try_recv(), Ok(()));
    }

    #[test]
    fn the_key_pressed_as_soon_after_as_a_key_repeats_is_held() {
        let at = Instant::now();
        let mut repeats = Repeats::of(KEY);
        let mut read =
            |key: KeyEvent, after: u64| repeats.read(key, at + Duration::from_millis(after)).kind;
        let press = alt_r(KeyEventKind::Press);
        assert_eq!(read(press, 0), KeyEventKind::Press);
        assert_eq!(read(press, 500), KeyEventKind::Press);
        assert_eq!(read(press, 530), KeyEventKind::Repeat);
        assert_eq!(read(alt_r(KeyEventKind::Repeat), 560), KeyEventKind::Repeat);
        assert_eq!(read(press, 590), KeyEventKind::Repeat);
        assert_eq!(
            read(alt_r(KeyEventKind::Release), 600),
            KeyEventKind::Release
        );
        assert_eq!(read(press, 2_000), KeyEventKind::Press);
        let typed = pressed(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(read(typed, 2_010), KeyEventKind::Press);
    }

    #[test]
    fn enter_writes_what_you_said_and_sends_it() {
        let at = Instant::now();
        let (mut dictation, stop) = hearing(false, at);
        let enter = pressed(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            dictation.key(&enter, at, SingleKeyShortcuts::Enabled),
            Keyed::Changed
        );
        assert_eq!(stop.try_recv(), Ok(()));
        assert_eq!(
            ended(&mut dictation, "Run the tests."),
            Some(written("Run the tests.", true))
        );
    }

    #[test]
    fn a_dictation_that_sends_sends_what_you_said_however_it_stops() {
        let at = Instant::now();
        let found = || Skills::Found(Vec::new());
        let held = at + Duration::from_secs(2);
        let (mut let_go, _stop) = stopping_by(Stopping::Sends, found(), true, at);
        let release = alt_r(KeyEventKind::Release);
        assert_eq!(
            let_go.key(&release, held, SingleKeyShortcuts::Enabled),
            Keyed::Changed
        );
        assert_eq!(
            ended(&mut let_go, "Brief me."),
            Some(written("Brief me.", true)),
            "letting go of a held key sends"
        );
        let (mut tapped, stop) = stopping_by(Stopping::Sends, found(), false, at);
        assert_eq!(
            tapped.key(
                &alt_r(KeyEventKind::Press),
                held,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Changed
        );
        assert_eq!(stop.try_recv(), Ok(()));
        assert_eq!(
            ended(&mut tapped, "And the elo one?"),
            Some(written("And the elo one?", true)),
            "the key down again sends"
        );
        let (mut heard_out, _stop) = stopping_by(Stopping::Sends, found(), false, at);
        assert_eq!(
            ended(&mut heard_out, "What is next?"),
            Some(written("What is next?", true)),
            "what ends before the key sends too"
        );
        let (mut cancelled, _stop) = stopping_by(Stopping::Sends, found(), true, at);
        let esc = pressed(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(
            cancelled.key(&esc, at, SingleKeyShortcuts::Enabled),
            Keyed::Close
        );
    }

    #[test]
    fn a_dictation_that_sends_says_so_on_its_keys() {
        let at = Instant::now();
        let (dictation, _stop) = stopping_by(Stopping::Sends, Skills::Found(Vec::new()), true, at);
        let drawn = shown(&dictation, 60, 10, at).join("\n");
        assert!(drawn.contains("Let go to send"), "{drawn}");
        let (dictation, _stop) = stopping_by(Stopping::Sends, Skills::Found(Vec::new()), false, at);
        let drawn = shown(&dictation, 60, 10, at).join("\n");
        assert!(drawn.contains("Send"), "{drawn}");
        assert!(!drawn.contains("Write"), "{drawn}");
    }

    #[test]
    fn esc_and_ctrl_c_give_the_dictation_up() {
        let at = Instant::now();
        for key in [KeyCode::Esc, KeyCode::Char('c')] {
            let (mut dictation, stop) = hearing(true, at);
            let modifiers = if key == KeyCode::Esc {
                KeyModifiers::NONE
            } else {
                KeyModifiers::CONTROL
            };
            assert_eq!(
                dictation.key(&pressed(key, modifiers), at, SingleKeyShortcuts::Enabled),
                Keyed::Close
            );
            drop(dictation);
            assert_eq!(stop.try_recv(), Err(TryRecvError::Disconnected));
        }
    }

    #[test]
    fn a_key_held_as_the_window_loses_the_focus_writes_what_you_said() {
        let at = Instant::now();
        let (mut dictation, stop) = hearing(true, at);
        let _ = dictation.unfocused();
        assert_eq!(stop.try_recv(), Ok(()));
    }

    #[test]
    fn what_went_wrong_shows_until_a_key_goes_down() {
        let at = Instant::now();
        let (mut dictation, _stop) = hearing(true, at);
        assert_eq!(
            dictation.spoken(
                Spoken::Ended(Err("the microphone heard nothing: is it muted?".to_owned())),
                at
            ),
            None
        );
        assert!(!dictation.turning());
        assert_eq!(
            dictation.key(
                &alt_r(KeyEventKind::Release),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        let typed = pressed(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(
            dictation.key(&typed, at, SingleKeyShortcuts::Enabled),
            Keyed::Close
        );
    }

    #[test]
    fn the_key_on_a_box_that_says_something_dictates() {
        let at = Instant::now();
        let mut dictation = Dictation::fetching(NonZeroU64::MIN, 0, DictationModel::Parakeet);
        dictation.fetched(&Fetched::Ended(Ok(())));
        assert_eq!(
            dictation.key(
                &alt_r(KeyEventKind::Release),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            dictation.key(&alt_r(KeyEventKind::Press), at, SingleKeyShortcuts::Enabled),
            Keyed::Dictate
        );
    }

    const Z: &str = "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz";

    fn shown(dictation: &Dictation, width: u16, height: u16, now: Instant) -> Vec<String> {
        shown_with(dictation, width, height, now, SingleKeyShortcuts::Enabled)
    }

    fn shown_with(
        dictation: &Dictation,
        width: u16,
        height: u16,
        now: Instant,
        shortcuts: SingleKeyShortcuts,
    ) -> Vec<String> {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        for row in area.rows() {
            buffer.set_string(row.x, row.y, "z".repeat(usize::from(width)), Style::new());
        }
        dictation.draw(
            &mut buffer,
            area,
            Moment {
                system: SystemTime::UNIX_EPOCH,
                steady: now,
            },
            shortcuts,
        );
        for cell in buffer.content().iter().filter(|cell| cell.symbol() != "z") {
            assert!(
                moonlight::all().contains(&cell.fg),
                "{:?} in {:?}",
                cell.symbol(),
                cell.fg
            );
        }
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn the_box_shows_what_you_said_as_you_say_it() {
        let at = Instant::now();
        let (mut dictation, _stop) = hearing(true, at);
        dictation.spoken(Spoken::Listening, at);
        for level in [0.0, 0.5, 1.0] {
            dictation.spoken(Spoken::Level(level), at);
        }
        let words = "Open a new tab in the lune session and run the tests";
        dictation.spoken(Spoken::Words(words.to_owned()), at);
        assert_eq!(
            shown(&dictation, 60, 9, at + Duration::from_secs(64)),
            [
                Z,
                Z,
                Z,
                "╭─ Dictate ─────────────────────────────────── ● 1:04 ▁▅█ ─╮",
                "│ Open a new tab in the lune session and run the tests     │",
                "│                                                          │",
                "│ <Alt r> - Let go to write, <ESC> - Cancel                │",
                "╰──────────────────────────────────────────────────────────╯",
                Z,
            ]
        );
    }

    #[test]
    fn the_box_shows_a_skill_named_as_its_command() {
        let at = Instant::now();
        let named = Skills::Found(skills(&["thermo-nuclear-review"]));
        let (mut dictation, stop) = hearing_of(named, false, at);
        dictation.spoken(Spoken::Listening, at);
        let said = "review this with the thermonuclear review skill";
        dictation.spoken(Spoken::Words(said.to_owned()), at);
        let lines = shown(&dictation, 60, 7, at);
        assert_eq!(
            lines[2],
            "│ /thermo-nuclear-review review this                       │"
        );
        let enter = pressed(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            dictation.key(&enter, at, SingleKeyShortcuts::Enabled),
            Keyed::Changed
        );
        assert_eq!(stop.try_recv(), Ok(()));
        let said = "Review this with the thermonuclear review skill.";
        assert_eq!(
            ended(&mut dictation, said),
            Some(runs(said, "thermo-nuclear-review", "Review this", true))
        );
    }

    #[test]
    fn enter_sends_only_the_command_the_box_showed() {
        let at = Instant::now();
        let enter = pressed(KeyCode::Enter, KeyModifiers::NONE);
        for (shown, sent) in [
            ("Run the tests", written("Run all the tests.", true)),
            (
                "slash tiger style",
                runs("Slash tiger style, now.", "tigerstyle", "now.", true),
            ),
            (
                "Review the tiger style",
                runs(
                    "Review the tiger style skill.",
                    "tigerstyle",
                    "Review",
                    false,
                ),
            ),
            ("slash tiger style", written("Slash tie your style.", false)),
        ] {
            let named = Skills::Found(skills(&["tigerstyle"]));
            let (mut dictation, _stop) = hearing_of(named, false, at);
            dictation.spoken(Spoken::Words(shown.to_owned()), at);
            dictation.key(&enter, at, SingleKeyShortcuts::Enabled);
            let said = sent.said.clone();
            assert_eq!(ended(&mut dictation, &said), Some(sent), "{shown:?}");
        }
    }

    #[test]
    fn a_command_goes_back_to_words_where_the_agent_has_gone() {
        let said = "Slash tiger style, now.";
        assert_eq!(
            runs(said, "tigerstyle", "now.", true).moved(),
            written(said, false)
        );
        assert_eq!(
            written("Run the tests.", true).moved(),
            written("Run the tests.", true)
        );
    }

    #[test]
    fn the_box_says_which_skills_run_only_if_named_first() {
        let at = Instant::now();
        let mut named = skills(&["handoff", "tigerstyle"]);
        named[0].runs = Runs::OnlyForYou;
        let (mut dictation, _stop) = hearing_of(Skills::Found(named), false, at);
        dictation.spoken(Spoken::Listening, at);
        let said = "slash tiger style and then the handoff skill";
        dictation.spoken(Spoken::Words(said.to_owned()), at);
        let lines = shown(&dictation, 60, 9, at);
        assert_eq!(
            lines[2],
            "│ /tigerstyle and then the handoff skill                   │"
        );
        assert_eq!(
            lines[4],
            "│ Runs only if named first: /handoff                       │"
        );
    }

    #[test]
    fn what_may_name_a_skill_waits_for_the_finder() {
        let at = Instant::now();
        let (mut dictation, _stop) = hearing_of(Skills::Finding, false, at);
        let enter = pressed(KeyCode::Enter, KeyModifiers::NONE);
        dictation.key(&enter, at, SingleKeyShortcuts::Enabled);
        assert_eq!(ended(&mut dictation, "Slash hand off."), None);
        assert!(dictation.turning());
        let lines = shown(&dictation, 60, 9, at);
        assert_eq!(
            lines[2],
            "│ Slash hand off.                                          │"
        );
        assert!(lines[4].contains("Writing what you said…"), "{lines:?}");
        assert_eq!(
            dictation.key(&enter, at, SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        assert_eq!(
            dictation.key(&alt_r(KeyEventKind::Press), at, SingleKeyShortcuts::Enabled),
            Keyed::Nothing
        );
        let found = dictation.found(Ok(skills(&["handoff"])));
        assert_eq!(found, Some(runs("Slash hand off.", "handoff", "", false)));

        let (mut dictation, _stop) = hearing_of(Skills::Finding, true, at);
        assert_eq!(ended(&mut dictation, "Slash hand off."), None);
        let esc = pressed(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(
            dictation.key(&esc, at, SingleKeyShortcuts::Enabled),
            Keyed::Close
        );
    }

    #[test]
    fn the_finder_holds_up_only_what_it_can_change() {
        let at = Instant::now();
        let (mut dictation, _stop) = hearing_of(Skills::Finding, true, at);
        assert_eq!(ended(&mut dictation, "Slash hand off."), None);
        let failed = Err("skills: no answer".to_owned());
        assert_eq!(
            dictation.found(failed),
            Some(written("Slash hand off.", false))
        );

        let (mut dictation, _stop) = hearing_of(Skills::Finding, true, at);
        assert_eq!(
            ended(&mut dictation, "Run the tests."),
            Some(written("Run the tests.", false))
        );

        let (mut dictation, _stop) = hearing_of(Skills::Finding, true, at);
        assert_eq!(dictation.found(Ok(skills(&["handoff"]))), None);
        let said = "Slash hand off.";
        assert_eq!(
            ended(&mut dictation, said),
            Some(runs(said, "handoff", "", false))
        );
    }

    #[test]
    fn the_box_says_how_the_fetch_goes() {
        let mut dictation = Dictation::fetching(NonZeroU64::MIN, 0, DictationModel::Parakeet);
        dictation.fetched(&Fetched::Got(speech::bytes(DictationModel::Parakeet) / 4));
        assert_eq!(
            shown(&dictation, 60, 12, Instant::now()),
            [
                Z,
                Z,
                "╭─ Dictate ────────────────────────────────────────── 25% ─╮",
                "│ lune fetches its speech model, once: 182 of 731 MB, from │",
                "│ Hugging Face. It goes on with this box closed. Dictate   │",
                "│ once it is in.                                           │",
                "│                                                          │",
                "│ ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ │",
                "│                                                          │",
                "│ <ESC> - Cancel, <any other key> - Close                  │",
                "╰──────────────────────────────────────────────────────────╯",
                Z,
            ]
        );

        let mut tinyasr = Dictation::fetching(NonZeroU64::MIN, 0, DictationModel::TinyAsr);
        tinyasr.fetched(&Fetched::Got(speech::bytes(DictationModel::TinyAsr) / 2));
        let drawn = shown(&tinyasr, 60, 12, Instant::now()).join("\n");
        assert!(drawn.contains("17 of 34 MB"), "{drawn}");
        assert!(drawn.contains("50%"), "{drawn}");
    }

    #[cfg(feature = "voice")]
    #[test]
    fn confirm_shows_size_and_source_and_handles_enter_and_esc() {
        let at = Instant::now();
        let voiced = crate::voiced::VOICE.expect("the voice is built");
        let mut dictation = Dictation::confirm(voiced, NonZeroU64::MIN, DictationModel::Parakeet);
        assert!(!dictation.turning());
        assert!(!dictation.hearing_now());
        let drawn = shown(&dictation, 60, 10, at).join("\n");
        assert!(drawn.contains("731 MB"), "{drawn}");
        assert!(drawn.contains("Hugging Face"), "{drawn}");
        assert!(drawn.contains("<ENTER> - Download"), "{drawn}");
        assert!(drawn.contains("<ESC> - Cancel"), "{drawn}");

        let tinyasr = Dictation::confirm(voiced, NonZeroU64::MIN, DictationModel::TinyAsr);
        let tinyasr_drawn = shown(&tinyasr, 60, 10, at).join("\n");
        assert!(tinyasr_drawn.contains("34 MB"), "{tinyasr_drawn}");
        assert!(tinyasr_drawn.contains("Hugging Face"), "{tinyasr_drawn}");

        assert_eq!(
            dictation.key(
                &pressed(KeyCode::Char('x'), KeyModifiers::NONE),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            dictation.key(
                &KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert_eq!(
            dictation.key(
                &pressed(KeyCode::Enter, KeyModifiers::NONE),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Download(voiced)
        );
        assert_eq!(
            dictation.key(
                &pressed(KeyCode::Esc, KeyModifiers::NONE),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Close
        );
        assert_eq!(
            dictation.key(
                &pressed(KeyCode::Char('c'), KeyModifiers::CONTROL),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Close
        );
    }

    #[test]
    fn esc_and_ctrl_c_cancel_fetch_while_other_keys_close_without_cancelling() {
        let at = Instant::now();
        let mut dictation = Dictation::fetching(NonZeroU64::MIN, 0, DictationModel::Parakeet);
        assert_eq!(
            dictation.key(
                &pressed(KeyCode::Esc, KeyModifiers::NONE),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::CancelFetch
        );
        assert_eq!(
            dictation.key(
                &pressed(KeyCode::Char('c'), KeyModifiers::CONTROL),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::CancelFetch
        );
        assert_eq!(
            dictation.key(
                &pressed(KeyCode::Char('x'), KeyModifiers::NONE),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Close
        );
        assert_eq!(
            dictation.key(&alt_r(KeyEventKind::Press), at, SingleKeyShortcuts::Enabled),
            Keyed::Dictate
        );
    }

    #[test]
    fn a_wrong_dictation_says_why_and_closes_on_a_key() {
        let mut dictation = Dictation::wrong(NonZeroU64::MIN, "no voice");
        assert_eq!(dictation.number(), NonZeroU64::MIN);
        assert!(!dictation.turning());
        assert!(!dictation.hearing_now());
        let lines = shown(&dictation, 40, 10, Instant::now());
        assert!(
            lines.iter().any(|line| line.contains("no voice")),
            "{lines:?}"
        );
        let at = Instant::now();
        assert_eq!(
            dictation.key(
                &KeyEvent::new(KEY.0, KEY.1),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Dictate
        );
        assert_eq!(
            dictation.key(
                &KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
                at,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Close
        );
    }

    #[test]
    fn dictation_overlays_respect_single_key_shortcut_modes() {
        let at = Instant::now();
        let bare_x = pressed(KeyCode::Char('x'), KeyModifiers::NONE);
        let bare_q = pressed(KeyCode::Char('q'), KeyModifiers::NONE);
        let alt_q = pressed(KeyCode::Char('q'), KeyModifiers::ALT);
        let enter = pressed(KeyCode::Enter, KeyModifiers::NONE);
        let space = pressed(KeyCode::Char(' '), KeyModifiers::NONE);
        let esc = pressed(KeyCode::Esc, KeyModifiers::NONE);
        let shift_esc = pressed(KeyCode::Esc, KeyModifiers::SHIFT);
        let ctrl_c = pressed(KeyCode::Char('c'), KeyModifiers::CONTROL);

        for mode in [SingleKeyShortcuts::Alt, SingleKeyShortcuts::Disabled] {
            let mut fetching = Dictation::fetching(NonZeroU64::MIN, 0, DictationModel::Parakeet);
            assert_eq!(fetching.key(&bare_x, at, mode), Keyed::Nothing);
            assert_eq!(fetching.key(&bare_q, at, mode), Keyed::Nothing);
            assert_eq!(
                fetching.key(&alt_q, at, mode),
                if mode == SingleKeyShortcuts::Alt {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                }
            );
            assert_eq!(fetching.key(&esc, at, mode), Keyed::CancelFetch);
            assert_eq!(fetching.key(&shift_esc, at, mode), Keyed::CancelFetch);
            assert_eq!(fetching.key(&ctrl_c, at, mode), Keyed::CancelFetch);
            assert_eq!(fetching.key(&enter, at, mode), Keyed::Close);
            assert_eq!(fetching.key(&space, at, mode), Keyed::Close);
            assert_eq!(
                fetching.key(&alt_r(KeyEventKind::Press), at, mode),
                Keyed::Dictate
            );
            let fetching_drawn = shown_with(&fetching, 60, 10, at, mode).join("\n");
            assert!(
                fetching_drawn.contains("<ESC> - Cancel, <ENTER> - Close"),
                "{fetching_drawn}"
            );

            let mut fetched = Dictation::fetching(NonZeroU64::MIN, 0, DictationModel::Parakeet);
            fetched.fetched(&Fetched::Ended(Ok(())));
            assert_eq!(fetched.key(&bare_x, at, mode), Keyed::Nothing);
            assert_eq!(fetched.key(&bare_q, at, mode), Keyed::Nothing);
            assert_eq!(
                fetched.key(&alt_q, at, mode),
                if mode == SingleKeyShortcuts::Alt {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                }
            );
            assert_eq!(fetched.key(&esc, at, mode), Keyed::Close);
            assert_eq!(fetched.key(&ctrl_c, at, mode), Keyed::Close);
            assert_eq!(fetched.key(&enter, at, mode), Keyed::Close);
            assert_eq!(fetched.key(&space, at, mode), Keyed::Close);
            assert_eq!(
                fetched.key(&alt_r(KeyEventKind::Press), at, mode),
                Keyed::Dictate
            );
            let fetched_drawn = shown_with(&fetched, 60, 10, at, mode).join("\n");
            assert!(
                fetched_drawn.contains("<Alt r> - Dictate, <ESC> - Close"),
                "{fetched_drawn}"
            );

            let mut wrong = Dictation::wrong(NonZeroU64::MIN, "no voice");
            assert_eq!(wrong.key(&bare_x, at, mode), Keyed::Nothing);
            assert_eq!(wrong.key(&bare_q, at, mode), Keyed::Nothing);
            assert_eq!(
                wrong.key(&alt_q, at, mode),
                if mode == SingleKeyShortcuts::Alt {
                    Keyed::Close
                } else {
                    Keyed::Nothing
                }
            );
            assert_eq!(wrong.key(&esc, at, mode), Keyed::Close);
            assert_eq!(wrong.key(&ctrl_c, at, mode), Keyed::Close);
            assert_eq!(wrong.key(&enter, at, mode), Keyed::Close);
            assert_eq!(wrong.key(&space, at, mode), Keyed::Close);
            assert_eq!(
                wrong.key(&alt_r(KeyEventKind::Press), at, mode),
                Keyed::Dictate
            );
            let wrong_drawn = shown_with(&wrong, 60, 10, at, mode).join("\n");
            assert!(
                wrong_drawn.contains("<Alt r> - Try again, <ESC> - Close"),
                "{wrong_drawn}"
            );
        }
    }

    #[test]
    fn toggle_mode_ignores_late_release_and_shows_explicit_toggle_hints() {
        let at = Instant::now();
        let (listening, stop) = Listening::new();
        let mut dictation = Dictation::hearing(
            NonZeroU64::MIN,
            listening,
            Skills::Found(Vec::new()),
            Stopping::Writes,
            Trigger::Toggle,
            at,
        );
        dictation.spoken(Spoken::Listening, at);
        assert_eq!(
            dictation.key(
                &alt_r(KeyEventKind::Release),
                at + TAP + TAP,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Nothing
        );
        assert!(stop.try_recv().is_err());
        let lines = shown(&dictation, 70, 9, at);
        assert!(
            lines.iter().any(|line| {
                line.contains("<Alt r> - Write")
                    && line.contains("<ENTER> - Write and send")
                    && line.contains("<ESC> - Cancel")
            }),
            "{lines:?}"
        );
    }

    fn drawn_cadence(dictation: &Dictation, width: u16, height: u16, now: Moment) -> Cadence {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        dictation
            .draw(&mut buffer, area, now, SingleKeyShortcuts::Enabled)
            .0
    }

    #[test]
    fn finishing_clears_recording_indicator_and_stops_timer_ticks() {
        let at = Instant::now();
        let (mut dictation, stop) = hearing(false, at);
        dictation.spoken(Spoken::Listening, at);
        for level in [0.0, 0.5, 1.0] {
            dictation.spoken(Spoken::Level(level), at);
        }
        dictation.spoken(Spoken::Words("Open a tab".to_owned()), at);

        let before_stop = at + Duration::from_secs(64);
        let active_drawn = shown(&dictation, 60, 9, before_stop).join("\n");
        assert!(active_drawn.contains("● 1:04 ▁▅█"), "{active_drawn}");

        assert_eq!(
            dictation.key(
                &alt_r(KeyEventKind::Press),
                before_stop,
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Changed
        );
        assert_eq!(stop.try_recv(), Ok(()));
        assert!(dictation.hearing_now());
        assert!(dictation.turning());

        let after_stop = before_stop + Duration::from_secs(3);
        let finished_lines = shown(&dictation, 60, 10, after_stop);
        let finished_drawn = finished_lines.join("\n");
        assert!(finished_drawn.contains(WRITING), "{finished_drawn}");
        assert!(
            finished_drawn.contains("<ESC> - Cancel"),
            "{finished_drawn}"
        );
        assert!(!finished_drawn.contains('●'), "{finished_drawn}");
        assert!(!finished_drawn.contains("1:04"), "{finished_drawn}");
        assert!(!finished_drawn.contains("1:07"), "{finished_drawn}");
        for glyph in BARS {
            assert!(!finished_drawn.contains(glyph), "{finished_drawn}");
        }

        let moment = Moment {
            system: SystemTime::UNIX_EPOCH + Duration::from_secs(160),
            steady: after_stop,
        };
        let later = Moment {
            system: moment.system,
            steady: after_stop + Duration::from_secs(5),
        };
        let reduced =
            sidebar::with_reduced_motion(true, || drawn_cadence(&dictation, 60, 10, moment));
        assert!(!reduced.spinning());
        assert_eq!(reduced.wait(moment, moment), None);
        assert!(!reduced.due(moment, later));

        let normal =
            sidebar::with_reduced_motion(false, || drawn_cadence(&dictation, 60, 10, moment));
        assert!(normal.spinning());
    }

    #[test]
    fn late_spoken_events_after_finish_do_not_restore_recording_indicator_or_timer() {
        let at = Instant::now();
        let (mut dictation, stop) = hearing(false, at);
        dictation.spoken(Spoken::Listening, at);
        dictation.spoken(Spoken::Level(1.0), at);
        assert_eq!(
            dictation.key(
                &alt_r(KeyEventKind::Press),
                at + Duration::from_secs(5),
                SingleKeyShortcuts::Enabled
            ),
            Keyed::Changed
        );
        assert_eq!(stop.try_recv(), Ok(()));

        let late = at + Duration::from_secs(7);
        assert_eq!(dictation.spoken(Spoken::Loading, late), None);
        assert_eq!(dictation.spoken(Spoken::Listening, late), None);
        assert_eq!(dictation.spoken(Spoken::CutIn, late), None);
        assert_eq!(dictation.spoken(Spoken::Level(0.8), late), None);

        let check_at = at + Duration::from_secs(10);
        let drawn = shown(&dictation, 60, 10, check_at).join("\n");
        assert!(drawn.contains(WRITING), "{drawn}");
        assert!(!drawn.contains('●'), "{drawn}");
        assert!(!drawn.contains("0:03"), "{drawn}");
        assert!(!drawn.contains("0:10"), "{drawn}");
        for glyph in BARS {
            assert!(!drawn.contains(glyph), "{drawn}");
        }

        let moment = Moment {
            system: SystemTime::UNIX_EPOCH + Duration::from_secs(160),
            steady: check_at,
        };
        let later = Moment {
            system: moment.system,
            steady: check_at + Duration::from_secs(5),
        };
        let reduced =
            sidebar::with_reduced_motion(true, || drawn_cadence(&dictation, 60, 10, moment));
        assert!(!reduced.spinning());
        assert_eq!(reduced.wait(moment, moment), None);
        assert!(!reduced.due(moment, later));
    }
}
