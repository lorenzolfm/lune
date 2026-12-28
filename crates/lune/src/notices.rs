use std::collections::VecDeque;
use std::time::{Duration, Instant};

use lune_protocol::said::Said;
use luned::accessibility::{ToastScale, ToastTiming};
use luned::log;
use ratatui::style::Color;

use crate::clock::Moment;
use crate::moonlight;

pub const TOASTS_MAX: usize = 16;

pub const LOG_MAX: usize = 256;

const INFO_SHOWS: Duration = Duration::from_secs(3);

const WARN_SHOWS: Duration = Duration::from_secs(10);

const ERROR_SHOWS: Duration = Duration::from_secs(15);

pub const TEXT_MAX: usize = log::SAID_MAX;

pub const NOTHING_TO_DISMISS: &str = "log: nothing to dismiss";

pub const NOTHING_TO_YANK: &str = "log: nothing to yank";

const CUT: char = '…';

const _: () = assert!(
    TOASTS_MAX < LOG_MAX,
    "a full log holds a notice no toast holds"
);

const _: () = assert!(TEXT_MAX > CUT.len_utf8(), "a cut notice keeps some words");

const _: () = assert!(
    !INFO_SHOWS.is_zero(),
    "an info toast is seen before it fades"
);

const _: () = assert!(
    INFO_SHOWS.as_millis() < WARN_SHOWS.as_millis(),
    "a warning carries more to read than an info, so it shows longer"
);

const _: () = assert!(
    WARN_SHOWS.as_millis() < ERROR_SHOWS.as_millis(),
    "an error carries more to read than a warning, so it shows longer"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Error,
    Warn,
    Info,
}

impl Level {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
            Level::Info => "info",
        }
    }

    #[must_use]
    pub const fn colour(self) -> Color {
        match self {
            Level::Error => moonlight::RED,
            Level::Warn => moonlight::YELLOW,
            Level::Info => moonlight::BLUE,
        }
    }

    #[must_use]
    pub const fn shows(self) -> Duration {
        match self {
            Level::Error => ERROR_SHOWS,
            Level::Warn => WARN_SHOWS,
            Level::Info => INFO_SHOWS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    NoReader,
    Reviving,
}

impl Standing {
    const ALL: [Standing; 2] = [Standing::NoReader, Standing::Reviving];

    #[must_use]
    pub const fn level(self) -> Level {
        match self {
            Standing::NoReader | Standing::Reviving => Level::Info,
        }
    }

    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Standing::NoReader => "this lune reads nothing aloud, and reaches no other that does",
            Standing::Reviving => "lune revives a view already: try again once it has answered",
        }
    }
}

const _: () = {
    let mut i = 0;
    while i < Standing::ALL.len() {
        let text = Standing::ALL[i].text().as_bytes();
        assert!(!text.is_empty(), "a standing notice says something");
        assert!(
            text.len() <= TEXT_MAX,
            "a standing notice stays within its bound"
        );
        let mut j = i + 1;
        while j < Standing::ALL.len() {
            let other = Standing::ALL[j].text().as_bytes();
            let same = if text.len() == other.len() {
                let mut k = 0;
                let mut equal = true;
                while k < text.len() {
                    if text[k] != other[k] {
                        equal = false;
                        break;
                    }
                    k += 1;
                }
                equal
            } else {
                false
            };
            assert!(!same, "each standing notice has its own words");
            j += 1;
        }
        i += 1;
    }
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct BoundedText(String);

impl BoundedText {
    fn new(text: Said) -> Self {
        let text = bounded(String::from(text));
        assert!(!text.is_empty(), "a cut notice stays non-empty");
        assert!(text.len() <= TEXT_MAX, "a notice stays within its bound");
        Self(text)
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Free { level: Level, text: BoundedText },
    Standing(Standing),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mark(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    said: Mark,
    kind: Kind,
    at: Moment,
}

impl Notice {
    #[must_use]
    pub fn mark(&self) -> Mark {
        self.said
    }

    #[must_use]
    pub fn level(&self) -> Level {
        match &self.kind {
            Kind::Free { level, .. } => *level,
            Kind::Standing(standing) => standing.level(),
        }
    }

    #[must_use]
    pub fn standing(&self) -> Option<Standing> {
        match self.kind {
            Kind::Free { .. } => None,
            Kind::Standing(standing) => Some(standing),
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        match &self.kind {
            Kind::Free { text, .. } => text.as_str(),
            Kind::Standing(standing) => standing.text(),
        }
    }

    #[must_use]
    pub fn at(&self) -> Moment {
        self.at
    }

    #[must_use]
    pub fn line(&self) -> String {
        let (at, level) = (log::utc(self.at.system), self.level().name());
        format!("{at} {level} {}", self.text())
    }

    fn fades_at(&self, scale: ToastScale) -> Instant {
        let shows = scale.duration(self.level().shows());
        let fades = self.at.steady.checked_add(shows);
        fades.expect("a toast fades within the clock's range")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fading {
    Never,
    After(ToastScale),
    Paused(ToastScale),
}

impl Default for Fading {
    fn default() -> Self {
        Self::from(ToastTiming::DEFAULT)
    }
}

impl From<ToastTiming> for Fading {
    fn from(timing: ToastTiming) -> Self {
        match timing {
            ToastTiming::Auto(scale) => Self::After(scale),
            ToastTiming::Off => Self::Never,
        }
    }
}

#[derive(Debug)]
pub struct Notices {
    toasts: VecDeque<Notice>,
    log: VecDeque<Notice>,
    said: u64,
    now: Moment,
    fading: Fading,
}

impl Notices {
    #[must_use]
    pub fn new(now: Moment) -> Notices {
        Notices {
            toasts: VecDeque::new(),
            log: VecDeque::new(),
            said: 0,
            now,
            fading: Fading::from(ToastTiming::DEFAULT),
        }
    }

    pub fn set_timing(&mut self, timing: ToastTiming) {
        self.fading = Fading::from(timing);
    }

    #[must_use]
    pub fn fading(&self) -> Fading {
        self.fading
    }

    #[must_use]
    pub fn toggle_pause(&mut self) -> Fading {
        self.fading = match self.fading {
            Fading::Never => Fading::Never,
            Fading::After(scale) => Fading::Paused(scale),
            Fading::Paused(scale) => Fading::After(scale),
        };
        self.fading
    }

    pub fn clock(&mut self, now: Moment) {
        self.now = now;
    }

    pub fn push(&mut self, level: Level, text: Said) -> &Notice {
        self.record(Kind::Free {
            level,
            text: BoundedText::new(text),
        })
    }

    pub fn say(&mut self, standing: Standing) -> &Notice {
        self.record(Kind::Standing(standing))
    }

    fn record(&mut self, kind: Kind) -> &Notice {
        assert!(
            self.log
                .back()
                .is_none_or(|newest| newest.at.steady <= self.now.steady),
            "notices are logged in the order of their moments"
        );
        self.said += 1;
        let notice = Notice {
            said: Mark(self.said),
            kind,
            at: self.now,
        };
        self.toasts.retain(|toast| !same_toast(toast, &notice));
        if self.toasts.len() == TOASTS_MAX {
            let oldest = self.toasts.pop_front();
            assert!(oldest.is_some(), "full toasts have an oldest one");
        }
        if self.log.len() == LOG_MAX {
            let toasted =
                |logged: &Notice| self.toasts.iter().any(|toast| toast.said == logged.said);
            let unheld = self.log.iter().position(|logged| !toasted(logged));
            let unheld = unheld.expect("a full log holds more notices than the toasts");
            let dropped = self.log.remove(unheld);
            assert!(dropped.is_some(), "the log drops a notice it held");
        }
        self.log.push_back(notice.clone());
        self.toasts.push_back(notice);
        assert!(self.log.len() <= LOG_MAX, "the log stays within its bound");
        assert!(
            self.toasts.len() <= TOASTS_MAX,
            "toasts stay within their bound"
        );
        let newest = self.toasts.back().expect("a toast was just pushed");
        assert_eq!(
            self.toasts
                .iter()
                .filter(|toast| same_toast(toast, newest))
                .count(),
            1,
            "a notice is toasted once"
        );
        assert!(
            self.toasts
                .iter()
                .zip(self.toasts.iter().skip(1))
                .all(|(older, newer)| older.said < newer.said),
            "toasts are held in the order they were said"
        );
        debug_assert!(
            self.toasts
                .iter()
                .all(|toast| self.log.iter().any(|logged| logged.said == toast.said)),
            "every toast is in the log"
        );
        self.toasts.back().expect("a toast was just pushed")
    }

    #[must_use]
    pub fn fade(&mut self) -> bool {
        let now = self.now.steady;
        let before = self.toasts.len();
        let due = self.due();
        if let Fading::After(scale) = self.fading {
            self.toasts.retain(|toast| now < toast.fades_at(scale));
        }
        let faded = self.toasts.len() != before;
        assert_eq!(
            faded,
            due.is_some_and(|due| due <= now),
            "fade takes a toast exactly when one is due"
        );
        assert!(
            self.due().is_none_or(|due| now < due),
            "no faded toast is left"
        );
        faded
    }

    #[must_use]
    pub fn due(&self) -> Option<Instant> {
        let Fading::After(scale) = self.fading else {
            return None;
        };
        self.toasts.iter().map(|toast| toast.fades_at(scale)).min()
    }

    #[must_use]
    pub fn dismiss(&mut self) -> bool {
        let before = self.toasts.len();
        let dismissed = self.toasts.pop_back().is_some();
        assert_eq!(
            before - self.toasts.len(),
            usize::from(dismissed),
            "a dismiss takes the newest toast alone"
        );
        dismissed
    }

    #[must_use]
    pub fn forget(&mut self, standing: Standing) -> bool {
        let before = self.toasts.len();
        self.toasts
            .retain(|toast| toast.standing() != Some(standing));
        let forgotten = before - self.toasts.len();
        assert!(forgotten <= 1, "a standing notice is toasted once");
        forgotten == 1
    }

    pub fn toasts(&self) -> impl ExactSizeIterator<Item = &Notice> {
        self.toasts.iter().rev()
    }

    pub fn log(&self) -> impl ExactSizeIterator<Item = &Notice> {
        self.log.iter().rev()
    }

    #[must_use]
    pub fn logged(&self) -> Option<String> {
        if self.log.is_empty() {
            return None;
        }
        let lines: Vec<String> = self.log().map(Notice::line).collect();
        Some(lines.join("\n"))
    }

    #[cfg(test)]
    #[must_use]
    pub fn newest(&self) -> Option<&str> {
        self.toasts.back().map(Notice::text)
    }

    #[cfg(test)]
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.toasts.len().saturating_sub(1)
    }
}

fn bounded(mut text: String) -> String {
    if text.len() <= TEXT_MAX {
        return text;
    }
    let room = TEXT_MAX - CUT.len_utf8();
    let end = (0..=room)
        .rev()
        .find(|&end| text.is_char_boundary(end))
        .expect("the string's start is a char boundary");
    assert!(room - end < 4, "a char is at most four bytes");
    text.truncate(end);
    text.push(CUT);
    text
}

fn same_toast(toast: &Notice, notice: &Notice) -> bool {
    match (&toast.kind, &notice.kind) {
        (Kind::Standing(a), Kind::Standing(b)) => a == b,
        (
            Kind::Free {
                level: level_a,
                text: a,
            },
            Kind::Free {
                level: level_b,
                text: b,
            },
        ) => level_a == level_b && a == b,
        (Kind::Standing(_), Kind::Free { .. }) | (Kind::Free { .. }, Kind::Standing(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;
    use std::time::SystemTime;

    use super::*;

    static START: LazyLock<Instant> = LazyLock::new(Instant::now);

    fn moment(millis: u64) -> Moment {
        let by = Duration::from_millis(millis);
        Moment {
            system: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000) + by,
            steady: *START + by,
        }
    }

    fn said(text: &str) -> Said {
        Said::new(text.to_owned()).unwrap()
    }

    fn held(level: Level, notices: &[&str]) -> Notices {
        let mut held = Notices::new(moment(0));
        for notice in notices {
            held.push(level, said(notice));
        }
        held
    }

    fn texts<'n>(notices: impl Iterator<Item = &'n Notice>) -> Vec<&'n str> {
        notices.map(Notice::text).collect()
    }

    #[test]
    fn a_notice_past_its_bound_is_cut_on_a_char_boundary() {
        let mut notices = Notices::new(moment(0));
        let long = format!("{}é{}", "a".repeat(TEXT_MAX - 4), "b".repeat(TEXT_MAX));
        let kept = notices.push(Level::Error, said(&long)).text().to_owned();
        assert!(kept.len() <= TEXT_MAX, "{}", kept.len());
        assert!(
            kept.ends_with("a…"),
            "the cut falls before the é it would split"
        );
        let exact = "c".repeat(TEXT_MAX);
        assert_eq!(notices.push(Level::Error, said(&exact)).text(), exact);
    }

    #[test]
    fn toasts_stack_newest_first_and_x_takes_the_newest() {
        let mut notices = held(Level::Error, &["folds: unread", "news: unread"]);
        assert_eq!(texts(notices.toasts()), ["news: unread", "folds: unread"]);
        assert!(notices.dismiss());
        assert_eq!(texts(notices.toasts()), ["folds: unread"]);
        assert!(notices.dismiss());
        assert!(!notices.dismiss());
        assert_eq!(notices.toasts().len(), 0);
    }

    #[test]
    fn a_notice_said_again_moves_to_the_top_rather_than_twice() {
        let notices = held(Level::Warn, &["a", "b", "a"]);
        assert_eq!(texts(notices.toasts()), ["a", "b"]);
        assert_eq!(texts(notices.log()), ["a", "b", "a"], "the log keeps each");
    }

    #[test]
    fn the_oldest_toast_goes_when_they_are_full_and_the_log_keeps_it() {
        let said: Vec<String> = (0..=TOASTS_MAX).map(|n| n.to_string()).collect();
        let notices = held(
            Level::Error,
            &said.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        assert_eq!(notices.toasts().len(), TOASTS_MAX);
        assert_eq!(notices.toasts().last().map(Notice::text), Some("1"));
        assert_eq!(notices.log().len(), TOASTS_MAX + 1);
        assert_eq!(notices.log().last().map(Notice::text), Some("0"));
    }

    #[test]
    fn the_log_drops_its_oldest_past_its_bound() {
        let said: Vec<String> = (0..LOG_MAX + 2).map(|n| n.to_string()).collect();
        let notices = held(
            Level::Info,
            &said.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        assert_eq!(notices.log().len(), LOG_MAX);
        assert_eq!(notices.log().last().map(Notice::text), Some("2"));
        let newest = (LOG_MAX + 1).to_string();
        assert_eq!(
            notices.log().next().map(Notice::text),
            Some(newest.as_str())
        );
    }

    #[test]
    fn a_toast_kept_past_the_log_s_bound_stays_in_the_log() {
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Warn, said("no notifications: no session bus"));
        for _ in 0..=LOG_MAX {
            notices.push(Level::Info, said("nothing needs you"));
        }
        assert_eq!(
            texts(notices.toasts()),
            ["nothing needs you", "no notifications: no session bus"]
        );
        assert_eq!(notices.log().len(), LOG_MAX);
        assert_eq!(
            notices.log().last().map(Notice::text),
            Some("no notifications: no session bus"),
            "the log drops the oldest notice no toast holds"
        );
        let marks: Vec<Mark> = notices.log().map(Notice::mark).collect();
        assert!(
            marks.windows(2).all(|pair| pair[0] > pair[1]),
            "newest first"
        );
    }

    fn millis(shows: Duration) -> u64 {
        u64::try_from(shows.as_millis()).unwrap()
    }

    #[test]
    fn each_level_fades_after_its_own_time_and_stays_in_the_log() {
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Error, said("width: denied"));
        notices.push(Level::Warn, said("folds: unread"));
        notices.push(Level::Info, said("nothing needs you"));
        let mut left = vec!["nothing needs you", "folds: unread", "width: denied"];
        for level in [Level::Info, Level::Warn, Level::Error] {
            let shows = millis(level.shows());
            assert_eq!(notices.due(), Some(moment(shows).steady));
            notices.clock(moment(shows - 1));
            assert!(!notices.fade());
            assert_eq!(texts(notices.toasts()), left);
            notices.clock(moment(shows));
            assert!(notices.fade(), "{} fades", level.name());
            left.remove(0);
            assert_eq!(texts(notices.toasts()), left);
        }
        assert_eq!(notices.due(), None, "nothing else fades");
        assert_eq!(notices.log().len(), 3, "a faded notice stays in the log");
    }

    #[test]
    fn an_error_said_again_shows_its_whole_time_from_then() {
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Error, said("width: denied"));
        notices.clock(moment(10_000));
        notices.push(Level::Error, said("width: denied"));
        notices.clock(moment(millis(Level::Error.shows())));
        assert!(!notices.fade());
        assert_eq!(
            notices.due(),
            Some(moment(10_000).steady + Level::Error.shows()),
            "the toast said again fades from its newest saying"
        );
    }

    #[test]
    fn an_info_said_later_fades_later() {
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Info, said("first"));
        notices.clock(moment(2_000));
        notices.push(Level::Info, said("second"));
        assert_eq!(notices.due(), Some(moment(0).steady + INFO_SHOWS));
        notices.clock(moment(3_000));
        assert!(notices.fade());
        assert_eq!(texts(notices.toasts()), ["second"]);
        assert_eq!(notices.due(), Some(moment(2_000).steady + INFO_SHOWS));
    }

    #[test]
    fn forgetting_a_notice_leaves_the_others_and_the_log() {
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Info, said("a"));
        notices.say(Standing::NoReader);
        notices.push(Level::Info, said("c"));
        assert!(!notices.forget(Standing::Reviving));
        assert!(notices.forget(Standing::NoReader));
        assert!(!notices.forget(Standing::NoReader));
        assert_eq!(texts(notices.toasts()), ["c", "a"]);
        assert_eq!(texts(notices.log()), ["c", Standing::NoReader.text(), "a"]);
    }

    #[test]
    fn the_same_words_at_another_level_toast_apart_each_on_its_own_time() {
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Error, said("width: denied"));
        notices.push(Level::Info, said("width: denied"));
        assert_eq!(texts(notices.toasts()), ["width: denied", "width: denied"]);
        notices.clock(moment(millis(Level::Info.shows())));
        assert!(notices.fade());
        let left: Vec<Level> = notices.toasts().map(Notice::level).collect();
        assert_eq!(
            left,
            [Level::Error],
            "the info does not cut the error short"
        );
        assert_eq!(notices.due(), Some(moment(0).steady + Level::Error.shows()));
    }

    #[test]
    fn a_free_notice_with_standing_words_does_not_steal_the_standing_toast() {
        let mut notices = Notices::new(moment(0));
        notices.say(Standing::NoReader);
        notices.push(Level::Info, said(Standing::NoReader.text()));
        assert!(notices.forget(Standing::NoReader));
        assert!(!notices.forget(Standing::NoReader));
        assert_eq!(texts(notices.toasts()), [Standing::NoReader.text()]);
    }

    #[test]
    fn the_logged_text_has_a_line_per_notice_newest_first_with_time_and_level() {
        assert_eq!(Notices::new(moment(0)).logged(), None);
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Warn, said("folds: unread"));
        notices.clock(moment(1_500));
        notices.push(Level::Info, said("nothing needs you"));
        assert_eq!(
            notices.logged().as_deref(),
            Some(
                "2023-11-14T22:13:21.500Z info nothing needs you\n\
                 2023-11-14T22:13:20.000Z warn folds: unread"
            )
        );
    }

    #[test]
    fn scaled_toast_timing_multiplies_fade_durations() {
        let mut notices = Notices::new(moment(0));
        notices.set_timing(ToastTiming::Auto(ToastScale::from_factor(10.0).unwrap()));
        notices.push(Level::Info, said("scaled info"));
        let expected = millis(INFO_SHOWS) * 10;
        assert_eq!(notices.due(), Some(moment(expected).steady));
        notices.clock(moment(expected - 1));
        assert!(!notices.fade());
        assert_eq!(texts(notices.toasts()), ["scaled info"]);
        notices.clock(moment(expected));
        assert!(notices.fade());
        assert_eq!(notices.toasts().len(), 0);
        assert_eq!(notices.due(), None);
    }

    #[test]
    fn auto_fade_off_retains_toasts_until_dismissed() {
        let mut notices = Notices::new(moment(0));
        notices.set_timing(ToastTiming::Off);
        notices.push(Level::Info, said("stays"));
        notices.push(Level::Error, said("also stays"));
        assert_eq!(notices.due(), None);
        assert_eq!(notices.toggle_pause(), Fading::Never);
        assert_eq!(notices.due(), None);
        notices.clock(moment(1_000_000));
        assert!(!notices.fade());
        assert_eq!(texts(notices.toasts()), ["also stays", "stays"]);
        assert!(notices.dismiss());
        assert_eq!(texts(notices.toasts()), ["stays"]);
    }

    #[test]
    fn pausing_toasts_halts_fading_until_resumed_or_dismissed() {
        let mut notices = Notices::new(moment(0));
        notices.push(Level::Info, said("info"));
        notices.push(Level::Error, said("error"));
        assert_eq!(notices.toggle_pause(), Fading::Paused(ToastScale::DEFAULT));
        assert_eq!(notices.due(), None);

        let after_info = millis(INFO_SHOWS) + 1_000;
        notices.clock(moment(after_info));
        assert!(!notices.fade());
        assert_eq!(texts(notices.toasts()), ["error", "info"]);

        assert_eq!(notices.toggle_pause(), Fading::After(ToastScale::DEFAULT));
        assert_eq!(notices.due(), Some(moment(millis(INFO_SHOWS)).steady));
        assert!(notices.fade());
        assert_eq!(texts(notices.toasts()), ["error"]);
        assert_eq!(notices.due(), Some(moment(millis(ERROR_SHOWS)).steady));
    }
}
