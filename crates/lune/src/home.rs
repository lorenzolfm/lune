use std::collections::HashMap;
use std::num::{NonZeroU64, NonZeroUsize};
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyModifiers, MouseEvent};
use lune_domain::projects::{Dir, ProjectId};
use lune_protocol::said::Said;
use luned::headless::Harness;
use luned::keys::SingleKeyShortcuts;
use luned::work::{self, Listed};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::actions::PressedKey;
use crate::ask::{self, Ask};
use crate::cadence::Cadence;
use crate::copied::Excerpt;
use crate::machines::Machine;
use crate::menu::Hint;
use crate::moonlight;
use crate::sidebar::{self, ACCENT};
use crate::sweep::cells;

pub const AGAIN: Duration = Duration::from_secs(60);

pub const KEPT_MAX: usize = 16;

const _: () = assert!(work::FRESH.as_millis() < AGAIN.as_millis());

const MARKED: &str = "◆";

const UNMARKED: &str = "◇";

const ASKING: &str = "asking gh for the open issues and pull requests…";

const UNHOSTED: &str = "no remote on GitHub, so nothing is listed here";

const ISSUES_OFF: &str = "   the repository has its issues turned off on GitHub";

const CONFLICTS: &str = "conflicts";

const SIDE_SEPARATOR: &str = " · ";

const LABEL_SEPARATOR: &str = ", ";

const _: () = assert!(CONFLICTS.is_ascii());

const ASK_ROWS_MIN: u16 = 4;

const CONTENT_WIDTH_MAX: usize = 120;

const PANE_WIDTH_WITH_METADATA_MIN: usize = 64;

const SIDE_GAP: usize = 2;

const _: () = assert!(PANE_WIDTH_WITH_METADATA_MIN <= CONTENT_WIDTH_MAX);

mod list_state {
    use std::num::NonZeroUsize;
    use std::time::Instant;

    use lune_protocol::github::Mergeability;
    use luned::asks::Marked;
    use luned::work::{self, Issues, Item, Listed};
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};

    use super::{
        AGAIN, ASKING, ISSUES_OFF, LABEL_SEPARATOR, SIDE_SEPARATOR, Side, UNHOSTED, row,
        side_width_issue, side_width_pull,
    };
    use crate::home::Focus;
    use crate::menu;
    use crate::moonlight;
    use crate::sidebar::{self, ACCENT};

    mod listed_work {
        use luned::work::{self, Work};

        use super::{side_width_issue, side_width_pull};

        #[derive(Debug)]
        pub(in crate::home) struct ListedWork {
            work: Work,
            number_width: usize,
            side_width: usize,
        }

        impl ListedWork {
            pub(super) fn new(work: Work) -> Self {
                assert!(
                    work.pulls().len() <= work::LISTED_MAX,
                    "listed pull requests fit within the protocol limit"
                );
                assert!(
                    work.issues().open().len() <= work::LISTED_MAX,
                    "listed issues fit within the protocol limit"
                );
                let number_width = work
                    .issues()
                    .open()
                    .iter()
                    .map(|it| it.number.width())
                    .chain(work.pulls().iter().map(|it| it.number.width()))
                    .max()
                    .unwrap_or(0);
                if work.pulls().is_empty() && work.issues().open().is_empty() {
                    assert_eq!(number_width, 0, "empty work has zero number width");
                } else {
                    assert!(
                        number_width >= 2,
                        "non-empty work formats prefixed positive numbers"
                    );
                }
                let side_width = work
                    .pulls()
                    .iter()
                    .map(side_width_pull)
                    .chain(work.issues().open().iter().map(side_width_issue))
                    .max()
                    .unwrap_or(0);
                Self {
                    work,
                    number_width,
                    side_width,
                }
            }

            pub(in crate::home) fn work(&self) -> &Work {
                &self.work
            }

            pub(super) fn number_width(&self) -> usize {
                self.number_width
            }

            pub(super) fn side_width(&self) -> usize {
                self.side_width
            }
        }
    }

    mod cached_list {
        use ratatui::text::Line;

        use super::ListCacheKey;

        #[derive(Debug)]
        pub(super) struct CachedList {
            key: ListCacheKey,
            lines: Vec<Line<'static>>,
        }

        impl CachedList {
            pub(super) fn new(key: ListCacheKey, lines: Vec<Line<'static>>) -> Self {
                assert!(
                    lines.len() <= key.window.rows.get(),
                    "cached list fits inside the viewport window"
                );
                Self { key, lines }
            }

            pub(super) fn key(&self) -> ListCacheKey {
                self.key
            }

            pub(super) fn lines(&self) -> &[Line<'static>] {
                self.lines.as_slice()
            }
        }
    }

    use cached_list::CachedList;
    use listed_work::ListedWork;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct ListWindow {
        pub(super) width: usize,
        pub(super) top: usize,
        pub(super) rows: NonZeroUsize,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct ListCacheKey {
        revision: u64,
        window: ListWindow,
        list_focused: bool,
    }

    #[derive(Clone, Copy, Debug)]
    struct ListLayout {
        pulls_start: usize,
        separator: usize,
        issues_heading: usize,
        issues_start: usize,
    }

    impl ListLayout {
        fn for_pulls(pulls_count: usize) -> Self {
            assert!(
                pulls_count <= work::LISTED_MAX,
                "pull request count fits within the protocol limit"
            );
            let pulls_start = 1;
            let separator = pulls_start + pulls_count.max(1);
            let issues_heading = separator + 1;
            let issues_start = issues_heading + 1;
            assert!(separator > pulls_start);
            assert_eq!(issues_start, issues_heading + 1);
            Self {
                pulls_start,
                separator,
                issues_heading,
                issues_start,
            }
        }

        fn total_lines(self, issues: &Issues) -> usize {
            match issues {
                Issues::Off => self.issues_heading + 2,
                Issues::Open(open) => {
                    assert!(
                        open.len() <= work::LISTED_MAX,
                        "issue count fits within the protocol limit"
                    );
                    self.issues_start + open.len().max(1)
                }
            }
        }
    }

    #[derive(Debug)]
    pub(super) enum Listing {
        Asking,
        Came { shown: Shown, next: Next },
    }

    #[derive(Debug)]
    pub(super) enum Shown {
        Listed {
            listed: ListedWork,
            stale: Option<String>,
        },
        Unhosted,
        Unlisted(String),
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Next {
        Asking,
        At(Instant),
    }

    #[derive(Debug)]
    pub(super) struct ListState {
        listing: Listing,
        cursor: Option<Item>,
        marked: Marked,
        revision: u64,
        cache: Option<CachedList>,
        #[cfg(test)]
        list_rebuilds: usize,
        #[cfg(test)]
        rows_formatted: usize,
    }

    impl ListState {
        pub(super) fn new() -> Self {
            Self {
                listing: Listing::Asking,
                cursor: None,
                marked: Marked::default(),
                revision: 0,
                cache: None,
                #[cfg(test)]
                list_rebuilds: 0,
                #[cfg(test)]
                rows_formatted: 0,
            }
        }

        pub(super) fn fetching(&self) -> bool {
            match self.listing {
                Listing::Asking
                | Listing::Came {
                    next: Next::Asking, ..
                } => true,
                Listing::Came {
                    next: Next::At(_), ..
                } => false,
            }
        }

        pub(super) fn relist(&mut self, now: Instant) -> bool {
            let Listing::Came { next, .. } = &mut self.listing else {
                return false;
            };
            let due = matches!(*next, Next::At(at) if now >= at + AGAIN);
            if due {
                *next = Next::Asking;
            }
            due
        }

        pub(super) fn due(&self) -> Option<Instant> {
            match self.listing {
                Listing::Came {
                    next: Next::At(at), ..
                } => Some(at + AGAIN),
                Listing::Came {
                    next: Next::Asking, ..
                }
                | Listing::Asking => None,
            }
        }

        pub(super) fn stale_reason(&self) -> Option<&str> {
            match &self.listing {
                Listing::Came {
                    shown:
                        Shown::Listed {
                            stale: Some(why), ..
                        },
                    ..
                } => Some(why.as_str()),
                Listing::Asking
                | Listing::Came {
                    shown: Shown::Listed { stale: None, .. } | Shown::Unhosted | Shown::Unlisted(_),
                    ..
                } => None,
            }
        }

        pub(super) fn marked(&self) -> &Marked {
            &self.marked
        }

        pub(super) fn item_count(&self) -> usize {
            let Listing::Came {
                shown: Shown::Listed { listed, .. },
                ..
            } = &self.listing
            else {
                return 0;
            };
            let work = listed.work();
            work.pulls().len() + work.issues().open().len()
        }

        pub(super) fn has_items(&self) -> bool {
            self.item_count() >= 1
        }

        pub(super) fn can_move(&self) -> bool {
            self.item_count() >= 2
        }

        #[cfg(test)]
        pub(super) fn cursor(&self) -> Option<Item> {
            self.cursor
        }

        #[cfg(test)]
        pub(super) fn listing(&self) -> &Listing {
            &self.listing
        }

        #[cfg(test)]
        pub(super) fn list_rebuilds(&self) -> usize {
            self.list_rebuilds
        }

        #[cfg(test)]
        pub(super) fn rows_formatted(&self) -> usize {
            self.rows_formatted
        }

        fn bump_revision(&mut self) {
            self.revision = self
                .revision
                .checked_add(1)
                .expect("list revisions do not wrap");
        }

        pub(super) fn listed(&mut self, listed: Result<Listed, String>, now: Instant) {
            let was = self.at(&self.items());
            let last = match std::mem::replace(&mut self.listing, Listing::Asking) {
                Listing::Asking => None,
                Listing::Came {
                    shown,
                    next: Next::Asking,
                } => Some(shown),
                Listing::Came {
                    next: Next::At(_), ..
                } => {
                    unreachable!("a listing comes only when one was asked")
                }
            };
            let shown = match (listed, last) {
                (Ok(Listed::Work(work)), _) => Shown::Listed {
                    listed: ListedWork::new(work),
                    stale: None,
                },
                (Ok(Listed::Unhosted), _) => Shown::Unhosted,
                (Err(why), Some(Shown::Listed { listed, .. })) => Shown::Listed {
                    listed,
                    stale: Some(why),
                },
                (Err(why), None | Some(Shown::Unhosted | Shown::Unlisted(_))) => {
                    Shown::Unlisted(why)
                }
            };
            self.listing = Listing::Came {
                shown,
                next: Next::At(now),
            };
            let items = self.items();
            self.marked.retain(|item| items.contains(item));
            let near = was.map_or(0, |was| was.min(items.len().saturating_sub(1)));
            let kept = self.cursor.filter(|item| items.contains(item));
            self.cursor = kept.or_else(|| items.get(near).copied());
            self.cache = None;
            self.bump_revision();
            self.held_on(&items);
        }

        fn held_on(&self, items: &[Item]) {
            assert_eq!(
                self.cursor.is_some(),
                !items.is_empty(),
                "the cursor is on an item once any is listed"
            );
            if let Some(cursor) = self.cursor {
                assert!(items.contains(&cursor), "the cursor is on a listed item");
            }
            assert!(
                self.marked.iter().all(|marked| items.contains(marked)),
                "only what is listed is marked"
            );
        }

        fn at(&self, items: &[Item]) -> Option<usize> {
            self.cursor
                .and_then(|cursor| items.iter().position(|item| *item == cursor))
        }

        fn items(&self) -> Vec<Item> {
            let Listing::Came {
                shown: Shown::Listed { listed, .. },
                ..
            } = &self.listing
            else {
                return Vec::new();
            };
            let work = listed.work();
            let pulls = work.pulls().iter().map(|pull| Item::Pull(pull.number));
            pulls
                .chain(
                    work.issues()
                        .open()
                        .iter()
                        .map(|issue| Item::Issue(issue.number)),
                )
                .collect()
        }

        fn set_cursor(&mut self, next: Option<Item>, items: &[Item]) {
            if self.cursor != next {
                self.cursor = next;
                self.bump_revision();
            }
            self.held_on(items);
        }

        pub(super) fn step_up(&mut self) {
            let items = self.items();
            let at = self.at(&items).map_or(0, |at| at.saturating_sub(1));
            let next = items.get(at).copied();
            self.set_cursor(next, &items);
        }

        pub(super) fn step_down(&mut self) {
            let items = self.items();
            let last = items.len().saturating_sub(1);
            let at = self.at(&items).map_or(0, |at| (at + 1).min(last));
            let next = items.get(at).copied();
            self.set_cursor(next, &items);
        }

        pub(super) fn mark(&mut self) {
            let Some(item) = self.cursor else {
                return;
            };
            assert!(self.items().contains(&item), "only a listed item is marked");
            self.marked.toggle(item);
            self.bump_revision();
        }

        pub(super) fn cursor_line(&self) -> Option<usize> {
            let Listing::Came {
                shown: Shown::Listed { listed, .. },
                ..
            } = &self.listing
            else {
                assert_eq!(
                    self.cursor, None,
                    "a cursor exists only when work is listed"
                );
                return None;
            };
            let cursor = self.cursor?;
            let work = listed.work();
            let layout = ListLayout::for_pulls(work.pulls().len());
            let line = match cursor {
                Item::Pull(number) => {
                    let index = work
                        .pulls()
                        .iter()
                        .position(|pull| pull.number == number)
                        .expect("the cursor pull request is listed");
                    layout.pulls_start + index
                }
                Item::Issue(number) => {
                    let index = work
                        .issues()
                        .open()
                        .iter()
                        .position(|issue| issue.number == number)
                        .expect("the cursor issue is listed");
                    layout.issues_start + index
                }
            };
            assert!(
                line < layout.total_lines(work.issues()),
                "cursor line is within the listed lines"
            );
            Some(line)
        }

        pub(super) fn visible_lines(
            &mut self,
            window: ListWindow,
            focus: Focus,
        ) -> &[Line<'static>] {
            let list_focused = focus == Focus::Insert;
            let key = ListCacheKey {
                revision: self.revision,
                window,
                list_focused,
            };
            let hit = self
                .cache
                .as_ref()
                .is_some_and(|cached| cached.key() == key);
            if hit {
                let lines = self
                    .cache
                    .as_ref()
                    .expect("cache hit implies cached list is present")
                    .lines();
                assert!(
                    lines.len() <= window.rows.get(),
                    "cached list fits inside the viewport window"
                );
                return lines;
            }
            #[cfg(test)]
            let mut formatted = 0;
            let lines = self.list_lines_window(
                window,
                list_focused,
                #[cfg(test)]
                &mut formatted,
            );
            #[cfg(test)]
            {
                self.list_rebuilds += 1;
                self.rows_formatted += formatted;
            }
            self.cache.insert(CachedList::new(key, lines)).lines()
        }

        fn list_lines_window(
            &self,
            window: ListWindow,
            list_focused: bool,
            #[cfg(test)] rows_formatted: &mut usize,
        ) -> Vec<Line<'static>> {
            let width = window.width;
            let top = window.top;
            let below = window.rows.get();
            let end = top.saturating_add(below);
            let dim = Style::new().fg(moonlight::MUTE);
            let shown = match &self.listing {
                Listing::Asking => {
                    let lines = if top == 0 {
                        vec![Line::styled(
                            sidebar::cut(&format!("   {ASKING}"), width.saturating_sub(1)),
                            dim,
                        )]
                    } else {
                        Vec::new()
                    };
                    assert!(lines.len() <= below);
                    return lines;
                }
                Listing::Came { shown, .. } => shown,
            };
            let listed = match shown {
                Shown::Unhosted => {
                    let lines: Vec<Line<'static>> = menu::wrap(&format!(" {UNHOSTED}"), width, dim)
                        .into_iter()
                        .skip(top)
                        .take(below)
                        .collect();
                    assert!(lines.len() <= below);
                    return lines;
                }
                Shown::Unlisted(why) => {
                    let said = format!(" gh lists nothing here: {why}");
                    let red = Style::new().fg(moonlight::RED);
                    let lines: Vec<Line<'static>> = menu::wrap(&said, width, red)
                        .into_iter()
                        .skip(top)
                        .take(below)
                        .collect();
                    assert!(lines.len() <= below);
                    return lines;
                }
                Shown::Listed { listed, .. } => listed,
            };
            let work = listed.work();
            let number_width = listed.number_width();
            let max_side_width = listed.side_width();
            let pulls = work.pulls();
            let layout = ListLayout::for_pulls(pulls.len());
            let total_lines = layout.total_lines(work.issues());
            let expected_lines = total_lines.saturating_sub(top).min(below);
            let mut lines = Vec::with_capacity(expected_lines);
            let heading = |title: &str, count: usize, more: bool| {
                let more = if more { "+" } else { "" };
                Line::from(vec![
                    Span::styled(
                        format!(" {title}"),
                        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!(" · {count}{more}"), dim),
                ])
            };
            if top == 0 {
                lines.push(heading("Pull requests", pulls.len(), work.more().pulls));
            }
            if pulls.is_empty() {
                if (top..end).contains(&layout.pulls_start) {
                    lines.push(Line::styled(
                        sidebar::cut("   no open pull requests", width.saturating_sub(1)),
                        dim,
                    ));
                }
            } else {
                let start = top.saturating_sub(layout.pulls_start);
                let stop = end.saturating_sub(layout.pulls_start).min(pulls.len());
                if start < stop {
                    for pull in &pulls[start..stop] {
                        assert!(
                            number_width >= pull.number.width(),
                            "precomputed number width covers every pull request number"
                        );
                        let here = self.cursor == Some(Item::Pull(pull.number));
                        let state = selection_state(here, list_focused);
                        let marked = self.marked.contains(&Item::Pull(pull.number));
                        let plain;
                        let side = if pull.mergeability == Some(Mergeability::Conflicting) {
                            Side::Conflicting {
                                branch: &pull.branch,
                                draft: pull.draft,
                            }
                        } else if pull.draft {
                            plain = format!("{}{SIDE_SEPARATOR}draft", pull.branch);
                            Side::Plain(&plain)
                        } else {
                            Side::Plain(pull.branch.as_str())
                        };
                        let pull_label = pull.number.to_string();
                        lines.push(row(
                            width,
                            (state, marked),
                            (&pull_label, number_width),
                            &pull.title,
                            (side, max_side_width),
                        ));
                        #[cfg(test)]
                        {
                            *rows_formatted += 1;
                        }
                    }
                }
            }
            if (top..end).contains(&layout.separator) {
                lines.push(Line::default());
            }
            let issues = match work.issues() {
                Issues::Open(issues) => issues,
                Issues::Off => {
                    if (top..end).contains(&layout.issues_heading) {
                        lines.push(Line::styled(
                            " Issues",
                            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
                        ));
                    }
                    if (top..end).contains(&(layout.issues_heading + 1)) {
                        lines.push(Line::styled(
                            sidebar::cut(ISSUES_OFF, width.saturating_sub(1)),
                            dim,
                        ));
                    }
                    assert_eq!(
                        lines.len(),
                        expected_lines,
                        "windowed list matches exact visible line count"
                    );
                    return lines;
                }
            };
            if (top..end).contains(&layout.issues_heading) {
                lines.push(heading("Issues", issues.len(), work.more().issues));
            }
            if issues.is_empty() {
                if (top..end).contains(&layout.issues_start) {
                    lines.push(Line::styled(
                        sidebar::cut("   no open issues", width.saturating_sub(1)),
                        dim,
                    ));
                }
            } else {
                let start = top.saturating_sub(layout.issues_start);
                let stop = end.saturating_sub(layout.issues_start).min(issues.len());
                if start < stop {
                    for issue in &issues[start..stop] {
                        assert!(
                            number_width >= issue.number.width(),
                            "precomputed number width covers every issue number"
                        );
                        let here = self.cursor == Some(Item::Issue(issue.number));
                        let state = selection_state(here, list_focused);
                        let marked = self.marked.contains(&Item::Issue(issue.number));
                        let side = issue.labels.join(LABEL_SEPARATOR);
                        let issue_label = issue.number.to_string();
                        lines.push(row(
                            width,
                            (state, marked),
                            (&issue_label, number_width),
                            &issue.title,
                            (Side::Plain(&side), max_side_width),
                        ));
                        #[cfg(test)]
                        {
                            *rows_formatted += 1;
                        }
                    }
                }
            }
            assert_eq!(
                lines.len(),
                expected_lines,
                "windowed list matches exact visible line count"
            );
            lines
        }
    }

    fn selection_state(here: bool, list_focused: bool) -> moonlight::SelectionState {
        if !here {
            moonlight::SelectionState::None
        } else if list_focused {
            moonlight::SelectionState::Focused
        } else {
            moonlight::SelectionState::Resting
        }
    }
}

use list_state::{ListState, ListWindow};
#[cfg(test)]
use list_state::{Listing, Shown};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HomeId(NonZeroU64);

impl HomeId {
    #[must_use]
    fn next(previous: Option<HomeId>) -> HomeId {
        let id = match previous {
            None => NonZeroU64::MIN,
            Some(prev) => prev.0.checked_add(1).expect("home ids do not wrap"),
        };
        HomeId(id)
    }

    #[cfg(test)]
    #[must_use]
    pub fn of(number: u64) -> HomeId {
        HomeId(NonZeroU64::new(number).expect("test home id is non-zero"))
    }
}

#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "a home holds one, which goes from Not to As once"
)]
enum Named {
    Not { asks: ask::AskId },
    As { name: String, dir: Dir, ask: Ask },
}

#[derive(Debug)]
pub struct Home {
    number: HomeId,
    on: Machine,
    project: ProjectId,
    named: Named,
    list: ListState,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub on: Machine,
    pub project: ProjectId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Insert,
    Normal(SingleKeyShortcuts),
    Unfocused,
}

#[derive(Debug)]
pub enum Keyed {
    Ignored,
    Changed,
    Send(Box<ask::Pending>),
    SendNow {
        cancel: ask::TurnId,
        send: Box<ask::Pending>,
    },
    Copy(Excerpt),
    Cancel(ask::TurnId),
}

impl Home {
    pub fn new(number: HomeId, asks: ask::AskId, on: Machine, project: ProjectId) -> Home {
        Home {
            number,
            on,
            project,
            named: Named::Not { asks },
            list: ListState::new(),
        }
    }

    pub fn number(&self) -> HomeId {
        self.number
    }

    pub fn machine(&self) -> &Machine {
        &self.on
    }

    pub fn project(&self) -> ProjectId {
        self.project
    }

    pub fn which(&self) -> Key {
        Key {
            on: self.on.clone(),
            project: self.project,
        }
    }

    pub fn ask_numbered(&mut self, number: ask::AskId) -> Option<&mut Ask> {
        match &mut self.named {
            Named::As { ask, .. } if ask.number() == number => Some(ask),
            Named::As { .. } | Named::Not { .. } => None,
        }
    }

    #[must_use]
    pub fn named(&mut self, name: &str, dir: &Dir) -> bool {
        match &mut self.named {
            Named::Not { asks } => {
                let ask = Ask::homed(*asks, &self.on, dir, name);
                self.named = Named::As {
                    name: name.to_owned(),
                    dir: dir.clone(),
                    ask,
                };
                true
            }
            Named::As {
                name: named,
                dir: homed,
                ask,
            } => {
                if named != name || homed != dir {
                    name.clone_into(named);
                    dir.clone_into(homed);
                    ask.rehome(&self.on, dir, name);
                    return true;
                }
                false
            }
        }
    }

    pub fn known(&self) -> bool {
        matches!(self.named, Named::As { .. })
    }

    pub fn fetching(&self) -> bool {
        self.list.fetching()
    }

    pub fn relist(&mut self, now: Instant) -> bool {
        self.list.relist(now)
    }

    pub fn due(&self) -> Option<Instant> {
        self.list.due()
    }

    pub fn listed(&mut self, listed: Result<Listed, String>, now: Instant) {
        self.list.listed(listed, now);
    }

    pub fn key(
        &mut self,
        key: &PressedKey,
        asks: &mut Option<ask::AskId>,
        turns: &mut Option<ask::TurnId>,
        picked: Harness,
    ) -> Keyed {
        let bare = key.modifiers().is_empty();
        match key.code() {
            KeyCode::Up if bare => {
                self.step_up();
                Keyed::Changed
            }
            KeyCode::Down if bare => {
                self.step_down();
                Keyed::Changed
            }
            KeyCode::Tab if bare => {
                self.mark();
                self.step_down();
                Keyed::Changed
            }
            KeyCode::BackTab if key.modifiers().difference(KeyModifiers::SHIFT).is_empty() => {
                self.mark();
                self.step_up();
                Keyed::Changed
            }
            _ => self.prompt(key, asks, turns, picked),
        }
    }

    pub fn stop_turn(&mut self, asks: &mut Option<ask::AskId>) -> Option<ask::TurnId> {
        match &mut self.named {
            Named::As { ask, .. } => ask.stop_turn(asks),
            Named::Not { .. } => None,
        }
    }

    fn prompt(
        &mut self,
        key: &PressedKey,
        asks: &mut Option<ask::AskId>,
        turns: &mut Option<ask::TurnId>,
        picked: Harness,
    ) -> Keyed {
        let Named::As { ask, .. } = &mut self.named else {
            return Keyed::Ignored;
        };
        match ask.key_docked(key, self.list.marked()) {
            ask::DockedKeyed::Ignored => Keyed::Ignored,
            ask::DockedKeyed::Changed => Keyed::Changed,
            ask::DockedKeyed::Send => ask
                .prepare_turn(turns, self.list.marked().clone(), picked)
                .map_or(Keyed::Changed, |pending| Keyed::Send(Box::new(pending))),
            ask::DockedKeyed::SendNow => match ask.send_now(asks, turns, picked) {
                (Some(cancel), Some(pending)) => Keyed::SendNow {
                    cancel,
                    send: Box::new(pending),
                },
                (None, Some(pending)) => Keyed::Send(Box::new(pending)),
                (Some(cancel), None) => Keyed::Cancel(cancel),
                (None, None) => Keyed::Changed,
            },
            ask::DockedKeyed::Copy(excerpt) => Keyed::Copy(excerpt),
            ask::DockedKeyed::Interrupt => {
                ask.stop_turn(asks).map_or(Keyed::Ignored, Keyed::Cancel)
            }
        }
    }

    fn step_up(&mut self) {
        self.list.step_up();
    }

    fn step_down(&mut self) {
        self.list.step_down();
    }

    fn mark(&mut self) {
        self.list.mark();
    }

    pub fn paste(&mut self, text: &str) {
        if let Named::As { ask, .. } = &mut self.named {
            ask.paste(text);
        }
    }

    pub fn turning(&self) -> bool {
        self.turning_ask_turn().is_some()
    }

    pub fn has_reply(&self) -> bool {
        matches!(&self.named, Named::As { ask, .. } if ask.has_reply())
    }

    pub fn offers_read_aloud(&self) -> bool {
        matches!(&self.named, Named::As { ask, .. } if ask.offers_read_aloud())
    }

    pub fn read_aloud(&mut self) -> ask::ReadAloud {
        match &mut self.named {
            Named::As { ask, .. } => ask.read_aloud(),
            Named::Not { .. } => ask::ReadAloud::Nothing,
        }
    }

    pub fn turning_ask_turn(&self) -> Option<ask::TurnId> {
        match &self.named {
            Named::As { ask, .. } => ask.turning_turn(),
            Named::Not { .. } => None,
        }
    }

    pub fn mouse(&mut self, mouse: MouseEvent) -> ask::Mouse {
        let Named::As { ask, .. } = &mut self.named else {
            return ask::Mouse::Ignored;
        };
        ask.mouse(mouse)
    }

    pub fn pressed(&self) -> bool {
        matches!(&self.named, Named::As { ask, .. } if ask.pressed())
    }

    pub fn unsweep(&mut self) {
        if let Named::As { ask, .. } = &mut self.named {
            ask.unsweep();
        }
    }

    pub fn let_go(&mut self) {
        if let Named::As { ask, .. } = &mut self.named {
            ask.let_go();
        }
    }

    pub fn unshown(&mut self) {
        if let Named::As { ask, .. } = &mut self.named {
            ask.unshown();
        }
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        focus: Focus,
        wall: SystemTime,
        reads: bool,
    ) -> (Cadence, Option<crate::cursor::CursorPlacement>) {
        let mut cadence = Cadence::default();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buffer.cell_mut((x, y)) {
                    cell.reset();
                }
            }
        }
        if area.width < 3 {
            self.unshown();
            return (cadence, None);
        }
        let hints = self.hints(focus, reads);
        let on = &self.on;
        let Named::As { dir, ask, .. } = &mut self.named else {
            let cursor = self.draw_lists(buffer, area, focus);
            return (cadence, cursor);
        };
        let most = (area.height / 2).max(ASK_ROWS_MIN).min(area.height);
        assert!(most <= area.height, "docked ask budget fits in home area");
        let right = match on {
            Machine::Local => sidebar::short_cwd(dir.as_str()),
            Machine::Remote(on) => format!("{} on {on}", sidebar::short_cwd(dir.as_str())),
        };
        let cursor = focus == Focus::Insert;
        let (rows, ask_cadence, ask_cursor) =
            ask.draw_docked(buffer, area, most, &right, &hints, cursor, wall);
        assert!(rows <= area.height, "docked ask height fits in home area");
        cadence.merge(ask_cadence);
        let lists = Rect::new(area.x, area.y, area.width, area.height - rows);
        let list_cursor = self.draw_lists(buffer, lists, focus);
        (cadence, ask_cursor.or(list_cursor))
    }

    fn hints(&self, focus: Focus, reads: bool) -> Vec<(Hint, &'static str)> {
        let mut hints = match focus {
            Focus::Unfocused => Vec::new(),
            Focus::Normal(shortcuts) => {
                let insert = match shortcuts {
                    SingleKeyShortcuts::Enabled => Hint::Char('i'),
                    SingleKeyShortcuts::Alt => Hint::Alt('i'),
                    SingleKeyShortcuts::Disabled => Hint::Enter,
                };
                vec![(insert, "Insert"), (Hint::Space, "Menu")]
            }
            Focus::Insert => {
                let mut hints = Vec::with_capacity(4);
                if self.list.can_move() {
                    hints.push((Hint::Moves, "Move"));
                }
                if self.list.has_items() {
                    hints.push((Hint::Tab, "Mark"));
                }
                if self.turning() {
                    hints.push((Hint::Enter, "Queue"));
                    hints.push((Hint::Esc, "Stop"));
                } else {
                    hints.push((Hint::Enter, "Send"));
                }
                hints
            }
        };
        if focus != Focus::Unfocused && self.has_reply() {
            hints.push((Hint::Alt('y'), "Copy"));
        }
        if focus != Focus::Unfocused && reads && self.offers_read_aloud() {
            hints.push((Hint::Alt(ask::READ_KEY), "Read aloud"));
        }
        hints
    }

    fn draw_lists(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        focus: Focus,
    ) -> Option<crate::cursor::CursorPlacement> {
        let rows = usize::from(area.height);
        if rows == 0 {
            return None;
        }
        let width = usize::from(area.width);
        let head = project_head(&self.named, width);
        let mut head = vec![head];
        if let Some(why) = self.list.stale_reason() {
            let why = format!(" not listed again: {why}");
            head.push(Line::styled(
                sidebar::cut(&why, width),
                Style::new().fg(moonlight::RED),
            ));
        }
        head.push(Line::default());
        let head_len = head.len();
        let Some(below) = NonZeroUsize::new(rows.saturating_sub(head_len)) else {
            for (line, y) in head.iter().take(rows).zip(area.top()..area.bottom()) {
                buffer.set_line(area.x, y, line, area.width);
            }
            return crate::cursor::navigation_on_row(buffer, area, area.y);
        };
        let at = self.list.cursor_line();
        let top = match at {
            Some(at) if at >= below.get() => at + 1 - below.get(),
            Some(_) | None => 0,
        };
        if let Some(at) = at {
            assert!(at >= top, "scroll top does not pass the cursor");
            assert!(at < top + below.get(), "scroll window contains the cursor");
        }
        let window = ListWindow {
            width,
            top,
            rows: below,
        };
        let lines = self.list.visible_lines(window, focus);
        assert!(
            lines.len() <= below.get(),
            "visible list lines fit below the header"
        );
        for (line, y) in head
            .iter()
            .chain(lines.iter())
            .take(rows)
            .zip(area.top()..area.bottom())
        {
            buffer.set_line(area.x, y, line, area.width);
        }
        let target_row = at.map_or(0, |at| head_len + at.saturating_sub(top));
        let target_y = area
            .y
            .saturating_add(u16::try_from(target_row).unwrap_or(u16::MAX));
        crate::cursor::navigation_on_row(buffer, area, target_y)
    }
}

#[derive(Debug)]
struct Held {
    shown: u64,
    home: Home,
}

#[derive(Debug, Default)]
pub struct Homes {
    held: HashMap<Key, Held>,
    shown: u64,
    made: Option<HomeId>,
}

impl Homes {
    #[must_use]
    pub fn show(&mut self, key: &Key, make: impl FnOnce(HomeId) -> Home) -> Option<Home> {
        self.shown += 1;
        if let Some(held) = self.held.get_mut(key) {
            held.shown = self.shown;
            return None;
        }
        assert!(
            self.held.len() <= KEPT_MAX,
            "lune keeps so many homes at most"
        );
        let dropped = (self.held.len() == KEPT_MAX).then(|| self.make_room());
        let number = HomeId::next(self.made);
        self.made = Some(number);
        let home = make(number);
        assert_eq!(
            home.which(),
            *key,
            "a home is made for the project it is shown for"
        );
        self.held.insert(
            key.clone(),
            Held {
                shown: self.shown,
                home,
            },
        );
        dropped
    }

    fn make_room(&mut self) -> Home {
        let oldest = |idle: bool| {
            let held = self
                .held
                .iter()
                .filter(|(_, held)| !idle || !held.home.turning());
            held.min_by_key(|(_, held)| held.shown)
                .map(|(key, _)| key.clone())
        };
        let oldest = oldest(true).or_else(|| oldest(false));
        let dropped = oldest.and_then(|key| self.held.remove(&key));
        dropped
            .expect("a full list of homes holds one to drop")
            .home
    }

    pub fn shown(&self, key: &Key) -> &Home {
        let held = self.held.get(key).expect("a shown home is held");
        &held.home
    }

    pub fn shown_mut(&mut self, key: &Key) -> &mut Home {
        let held = self.held.get_mut(key).expect("a shown home is held");
        &mut held.home
    }

    #[must_use]
    pub fn forget(&mut self, gone: impl Fn(&Home) -> bool) -> Vec<Home> {
        let forgotten: Vec<Home> = self
            .held
            .extract_if(|_, held| gone(&held.home))
            .map(|(_, held)| held.home)
            .collect();
        assert!(
            forgotten.len() <= KEPT_MAX,
            "at most {KEPT_MAX} kept homes can be forgotten"
        );
        forgotten
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Home> {
        self.held.values_mut().map(|held| &mut held.home)
    }
}

#[derive(Clone, Copy)]
enum Side<'a> {
    Plain(&'a str),
    Conflicting { branch: &'a Said, draft: bool },
}

fn project_head(named: &Named, width: usize) -> Line<'static> {
    let dim = Style::new().fg(moonlight::MUTE);
    let Named::As { name, dir, .. } = named else {
        return Line::styled(sidebar::cut(" …", width), dim);
    };
    let budget = width.saturating_sub(2);
    let shown_name = sidebar::cut(name, budget);
    let name_width = cells(&shown_name);
    assert!(name_width <= budget);
    let remaining = budget - name_width;
    let mut spans = vec![
        Span::raw(" "),
        Span::styled(
            shown_name,
            Style::new()
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if remaining > 2 {
        let short_cwd = sidebar::short_cwd(dir.as_str());
        let shown_cwd = sidebar::cut(&short_cwd, remaining - 2);
        assert!(cells(&shown_cwd) <= remaining - 2);
        spans.push(Span::styled(format!("  {shown_cwd}"), dim));
    }
    Line::from(spans)
}

fn side_width_pull(pull: &work::Pull) -> usize {
    let mut width = cells(pull.branch.as_str());
    if pull.mergeability == Some(lune_protocol::github::Mergeability::Conflicting) {
        width += CONFLICTS.len() + cells(SIDE_SEPARATOR);
    }
    if pull.draft {
        width += cells(SIDE_SEPARATOR) + "draft".len();
    }
    width
}

fn side_width_issue(issue: &work::Issue) -> usize {
    let labels: usize = issue.labels.iter().map(|label| cells(label)).sum();
    labels + issue.labels.len().saturating_sub(1) * cells(LABEL_SEPARATOR)
}

fn row(
    width: usize,
    (state, marked): (moonlight::SelectionState, bool),
    (number, number_width): (&str, usize),
    title: &str,
    (side, max_side_width): (Side<'_>, usize),
) -> Line<'static> {
    let effective_width = width.min(CONTENT_WIDTH_MAX);
    let dim = Style::new().fg(moonlight::MUTE);
    let mark = if marked {
        Span::styled(MARKED, Style::new().fg(ACCENT))
    } else {
        Span::styled(UNMARKED, dim)
    };
    let number = Span::styled(
        format!(" {number:<number_width$}  "),
        Style::new().fg(moonlight::CYAN),
    );
    let lead = moonlight::SELECTION_GUTTER + mark.width() + number.width();
    let room = effective_width.saturating_sub(lead + 1);
    let shown_room = if width < PANE_WIDTH_WITH_METADATA_MIN {
        match side {
            Side::Plain(_) => 0,
            Side::Conflicting { .. } => CONFLICTS.len().min((room / 2).saturating_sub(SIDE_GAP)),
        }
    } else {
        max_side_width.min(room / 3)
    };
    let side_room = if shown_room == 0 {
        0
    } else {
        SIDE_GAP + shown_room
    };
    assert!(side_room <= room);
    let title_room = room - side_room;
    let title = sidebar::cut(title, title_room);
    let title_width = cells(&title);
    assert!(title_width <= title_room);
    let title_style = if state == moonlight::SelectionState::Focused {
        Style::new()
            .fg(moonlight::TEXT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(moonlight::TEXT)
    };
    let mut spans = vec![mark, number, Span::styled(title, title_style)];
    if shown_room > 0 {
        let gap = title_room - title_width + SIDE_GAP;
        match side {
            Side::Plain("") => {}
            Side::Plain(text) => {
                spans.push(Span::raw(" ".repeat(gap)));
                spans.push(Span::styled(sidebar::cut(text, shown_room), dim));
            }
            Side::Conflicting { branch, draft } => {
                let red = Style::new().fg(moonlight::RED);
                spans.push(Span::raw(" ".repeat(gap)));
                spans.push(Span::styled(sidebar::cut(CONFLICTS, shown_room), red));
                if shown_room > CONFLICTS.len() {
                    let rest = if draft {
                        format!("{SIDE_SEPARATOR}{branch}{SIDE_SEPARATOR}draft")
                    } else {
                        format!("{SIDE_SEPARATOR}{branch}")
                    };
                    let rest = sidebar::cut(&rest, shown_room - CONFLICTS.len());
                    spans.push(Span::styled(rest, dim));
                }
            }
        }
    }
    let mut line = Line::from(spans);
    if state != moonlight::SelectionState::None {
        let content_width = effective_width.saturating_sub(moonlight::SELECTION_GUTTER);
        let painted: usize = line.spans.iter().map(|span| cells(&span.content)).sum();
        let pad = content_width.saturating_sub(painted);
        if pad > 0 {
            line.spans.push(Span::raw(" ".repeat(pad)));
        }
    }
    moonlight::selection_line(line, state, state.pane_ground())
}

#[cfg(test)]
mod tests {

    use lune_protocol::github::Mergeability;
    use luned::asks::{AskWire, Marked};
    use luned::work::{Issue, IssueNumber, Issues, Item, More, Pull, PullNumber, Work};
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::menu;

    fn issue_num(at: u32) -> IssueNumber {
        IssueNumber::of(at).unwrap()
    }

    fn pull_num(at: u32) -> PullNumber {
        PullNumber::of(at).unwrap()
    }

    fn said(text: &str) -> Said {
        Said::new(text.to_owned()).unwrap()
    }

    fn work(issues: &[(u32, &str, &[&str])], pulls: &[(u32, &str, &str, bool)]) -> Listed {
        let issues = issues.iter().map(|(at, title, labels)| Issue {
            number: issue_num(*at),
            title: (*title).to_owned(),
            labels: labels.iter().map(|it| (*it).to_owned()).collect(),
        });
        let pulls = pulls.iter().map(|(at, title, branch, draft)| Pull {
            number: pull_num(*at),
            title: (*title).to_owned(),
            draft: *draft,
            branch: said(branch),
            author: None,
            mergeability: None,
        });
        Listed::Work(
            Work::new(
                Issues::Open(issues.collect()),
                pulls.collect(),
                More::default(),
            )
            .unwrap(),
        )
    }

    fn listed() -> Listed {
        let issues: [(u32, &str, &[&str]); 2] = [
            (507, "Open a project on a home view", &["enhancement"]),
            (98, "Menu says no", &[]),
        ];
        work(&issues, &[(524, "Say view, not pane", "issue-511", true)])
    }

    fn home() -> Home {
        let mut home = Home::new(
            HomeId::of(1),
            ask::AskId::of(1),
            Machine::Local,
            ProjectId::of(3).unwrap(),
        );
        let _ = home.named("lune", &Dir::parse("/w/lune").unwrap());
        home
    }

    fn press(home: &mut Home, code: KeyCode) {
        let mut asks = Some(ask::AskId::of(1));
        let mut turns = None;
        let pressed =
            PressedKey::parse(crossterm::event::KeyEvent::from(code)).expect("test key is a press");
        let _ = home.key(&pressed, &mut asks, &mut turns, Harness::ClaudeCode);
    }

    fn shown_with(home: &mut Home, width: u16, height: u16, focus: Focus) -> Vec<String> {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        home.draw(&mut buffer, area, focus, SystemTime::UNIX_EPOCH, false);
        for cell in buffer.content().iter().filter(|cell| cell.symbol() != " ") {
            assert!(moonlight::all().contains(&cell.fg) || cell.fg == ratatui::style::Color::Reset);
        }
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .map(|line| line.trim_end().to_owned())
            .collect()
    }

    fn shown(home: &mut Home, width: u16, height: u16) -> Vec<String> {
        shown_with(home, width, height, Focus::Insert)
    }

    #[test]
    fn the_lists_show_pull_requests_then_issues_and_tab_marks_and_steps_on() {
        let (mut home, now) = (home(), Instant::now());
        assert!(!home.relist(now), "a new home is asking already");
        assert_eq!(
            shown(&mut home, 60, 12)[2],
            "   asking gh for the open issues and pull requests…"
        );
        home.listed(Ok(listed()), now);
        press(&mut home, KeyCode::Tab);
        press(&mut home, KeyCode::Tab);
        assert_eq!(
            *home.list.marked(),
            Marked::new([issue_num(507)], [pull_num(524)]).unwrap()
        );
        press(&mut home, KeyCode::Up);
        press(&mut home, KeyCode::BackTab);
        assert_eq!(
            *home.list.marked(),
            Marked::new([], [pull_num(524)]).unwrap(),
            "a second mark takes it off"
        );
        press(&mut home, KeyCode::Down);
        assert_eq!(
            shown(&mut home, 60, 14)[..9],
            [
                " lune  w/lune",
                "",
                " Pull requests · 1",
                "  ◆ !524  Say view, not pane",
                "",
                " Issues · 2",
                "▸ ◇ #507  Open a project on a home view",
                "  ◇ #98   Menu says no",
                "",
            ]
        );
        assert_eq!(
            shown(&mut home, 60, 14)[10..],
            [
                "╭─ Ask ─────────────────────────────────────────── w/lune ─╮",
                "│ ›                                                        │",
                "│ <↓↑> - Move, <TAB> - Mark, <ENTER> - Send                │",
                "╰──────────────────────────────────────────────────────────╯",
            ]
        );
        for typed in "go".chars() {
            press(&mut home, KeyCode::Char(typed));
        }
        let typed = "│ › go                                                     │";
        assert_eq!(
            shown(&mut home, 60, 14)[11],
            typed,
            "the rest of the keys are the prompt's"
        );
    }

    #[test]
    fn the_work_is_asked_once_at_a_time_and_again_a_minute_after_it_came() {
        let (mut home, now) = (home(), Instant::now());
        assert_eq!(home.due(), None);
        assert!(home.fetching(), "a new home is fetched for");
        assert!(
            !home.relist(now + AGAIN),
            "a new home asks no more while its first ask is out"
        );
        home.listed(Ok(listed()), now);
        assert!(!home.fetching());
        assert_eq!(home.due(), Some(now + AGAIN));
        assert!(!home.relist(now + AGAIN.saturating_sub(Duration::from_millis(1))));
        assert!(home.relist(now + AGAIN));
        assert!(home.fetching(), "a home due again is fetched for");
        assert_eq!(home.due(), None);
        assert!(
            !home.relist(now + AGAIN * 2),
            "and not again while it is asked"
        );
    }

    #[test]
    fn a_listing_that_fails_keeps_the_last_and_one_that_comes_drops_the_marks_of_what_went() {
        let (mut home, now) = (home(), Instant::now());
        home.listed(Err("gh is not on the PATH".to_owned()), now);
        assert_eq!(
            shown(&mut home, 60, 10)[2],
            " gh lists nothing here: gh is not on the PATH"
        );
        home.relist(now + AGAIN);
        home.listed(Ok(listed()), now + AGAIN);
        press(&mut home, KeyCode::Tab);
        press(&mut home, KeyCode::Tab);
        assert_eq!(
            *home.list.marked(),
            Marked::new([issue_num(507)], [pull_num(524)]).unwrap()
        );
        home.relist(now + AGAIN * 2);
        home.listed(Err("HTTP 502".to_owned()), now + AGAIN * 2);
        let lines = shown(&mut home, 60, 14);
        assert_eq!(lines[1], " not listed again: HTTP 502");
        assert!(lines[4].contains("!524"), "{lines:?}");
        home.relist(now + AGAIN * 3);
        let issues: [(u32, &str, &[&str]); 1] = [(98, "Menu says no", &[])];
        home.listed(
            Ok(work(&issues, &[(524, "Say view", "issue-511", false)])),
            now + AGAIN * 3,
        );
        assert_eq!(
            *home.list.marked(),
            Marked::new([], [pull_num(524)]).unwrap(),
            "#507 was closed"
        );
        assert_eq!(
            home.list.cursor(),
            Some(Item::Issue(issue_num(98))),
            "the cursor stays on its row"
        );
        press(&mut home, KeyCode::Down);
        assert_eq!(
            home.list.cursor(),
            Some(Item::Issue(issue_num(98))),
            "and no further than the last"
        );
    }

    #[test]
    fn a_new_pull_request_on_top_leaves_the_cursor_on_its_item_and_one_that_closed_gives_its_place()
    {
        let (mut home, now) = (home(), Instant::now());
        home.listed(Ok(listed()), now);
        press(&mut home, KeyCode::Down);
        assert_eq!(home.list.cursor(), Some(Item::Issue(issue_num(507))));
        home.relist(now + AGAIN);
        let pulls = [
            (545, "Fresh", "issue-544", false),
            (524, "Say view, not pane", "issue-511", true),
        ];
        let issues: [(u32, &str, &[&str]); 2] =
            [(507, "Open a project", &[]), (98, "Menu says no", &[])];
        home.listed(Ok(work(&issues, &pulls)), now + AGAIN);
        assert_eq!(
            home.list.cursor(),
            Some(Item::Issue(issue_num(507))),
            "a row above came, and the cursor kept #507"
        );
        press(&mut home, KeyCode::Tab);
        assert_eq!(
            *home.list.marked(),
            Marked::new([issue_num(507)], []).unwrap()
        );
        assert_eq!(home.list.cursor(), Some(Item::Issue(issue_num(98))));
        press(&mut home, KeyCode::Up);
        home.relist(now + AGAIN * 2);
        let issues: [(u32, &str, &[&str]); 1] = [(98, "Menu says no", &[])];
        home.listed(Ok(work(&issues, &pulls)), now + AGAIN * 2);
        assert_eq!(
            home.list.cursor(),
            Some(Item::Issue(issue_num(98))),
            "#507 closed, and #98 took its place"
        );
        assert_eq!(*home.list.marked(), Marked::default());
    }

    #[test]
    fn a_repository_with_its_issues_off_lists_its_pull_requests_and_says_its_issues_are_off() {
        let (mut home, now) = (home(), Instant::now());
        let pull = Pull {
            number: pull_num(524),
            title: "Say view, not pane".to_owned(),
            draft: false,
            branch: said("issue-511"),
            author: None,
            mergeability: None,
        };
        home.listed(
            Ok(Listed::Work(
                Work::new(Issues::Off, vec![pull], More::default()).unwrap(),
            )),
            now,
        );
        let lines = shown(&mut home, 70, 14);
        assert_eq!(lines[2], " Pull requests · 1");
        assert!(
            lines[3].starts_with("▸ ◇ !524  Say view, not pane") && lines[3].ends_with("issue-511"),
            "{lines:?}"
        );
        assert_eq!(lines[5..7], [" Issues", ISSUES_OFF]);
        press(&mut home, KeyCode::Tab);
        assert_eq!(
            *home.list.marked(),
            Marked::new([], [pull_num(524)]).unwrap()
        );
        press(&mut home, KeyCode::Down);
        assert_eq!(
            home.list.cursor(),
            Some(Item::Pull(pull_num(524))),
            "no issue is listed to go down to"
        );
    }

    #[test]
    fn a_full_list_says_there_are_more_and_a_project_off_github_says_it_lists_nothing() {
        let (mut home, now) = (home(), Instant::now());
        let issues = (1..=50).map(|at| Issue {
            number: issue_num(at),
            title: "many".to_owned(),
            labels: vec![],
        });
        let more = More {
            issues: true,
            pulls: false,
        };
        let full = Work::new(Issues::Open(issues.collect()), vec![], more).unwrap();
        home.listed(Ok(Listed::Work(full)), now);
        let lines = shown(&mut home, 60, 14);
        assert_eq!(lines[2], " Pull requests · 0");
        assert_eq!(lines[5], " Issues · 50+");
        home.relist(now + AGAIN);
        home.listed(Ok(Listed::Unhosted), now + AGAIN);
        assert_eq!(home.list.cursor(), None, "nothing is listed to be on");
        let lines = shown(&mut home, 60, 14);
        assert_eq!(lines[2], " no remote on GitHub, so nothing is listed here");
        press(&mut home, KeyCode::Tab);
        assert_eq!(*home.list.marked(), Marked::default());
        assert_eq!(
            home.due(),
            Some(now + AGAIN * 2),
            "it asks again, as a remote may be added"
        );
        home.relist(now + AGAIN * 2);
        home.listed(
            Err("git did not say the remotes".to_owned()),
            now + AGAIN * 2,
        );
        assert_eq!(
            shown(&mut home, 60, 14)[2],
            " gh lists nothing here: git did not say the remotes"
        );
    }

    #[test]
    fn a_home_takes_no_prompt_until_it_knows_its_project_s_folder() {
        let mut home = Home::new(
            HomeId::of(1),
            ask::AskId::of(1),
            Machine::Local,
            ProjectId::of(3).unwrap(),
        );
        assert_eq!(
            (home.known(), home.ask_numbered(ask::AskId::of(1)).is_some()),
            (false, false)
        );
        for typed in "go".chars() {
            press(&mut home, KeyCode::Char(typed));
        }
        press(&mut home, KeyCode::Enter);
        let unnamed = shown(&mut home, 60, 14);
        assert_eq!(
            unnamed[..3],
            [
                " …",
                "",
                "   asking gh for the open issues and pull requests…"
            ]
        );
        assert!(
            unnamed[3..].iter().all(String::is_empty),
            "and no prompt shows: {unnamed:?}"
        );
        let _ = home.named("lune", &Dir::parse("/w/lune").unwrap());
        assert_eq!(
            (home.known(), home.ask_numbered(ask::AskId::of(1)).is_some()),
            (true, true)
        );
        assert!(
            home.ask_numbered(ask::AskId::of(2)).is_none(),
            "a prompt is heard only by its own number"
        );
        let named = shown(&mut home, 60, 14);
        assert!(
            named.contains(
                &"│ ›                                                        │".to_owned()
            ),
            "{named:?}"
        );
    }

    #[test]
    fn a_home_shown_again_is_not_made_again_and_the_one_shown_longest_ago_makes_room() {
        let of = |id: u64| ProjectId::of(id).unwrap();
        let key = |id: u64| Key {
            on: Machine::Local,
            project: of(id),
        };
        let made =
            |id: u64| move |number| Home::new(number, ask::AskId::of(id), Machine::Local, of(id));
        let mut homes = Homes::default();
        for id in 1..=u64::try_from(KEPT_MAX).unwrap() {
            assert!(
                homes.show(&key(id), made(id)).is_none(),
                "room is left up to the most"
            );
        }
        let again = homes.show(&key(1), |_| panic!("a held home is shown again, not made"));
        assert!(again.is_none());
        assert_eq!(homes.shown(&key(1)).number(), HomeId::of(1));
        let dropped = homes.show(&key(17), made(17));
        assert_eq!(
            dropped.map(|home| home.number()),
            Some(HomeId::of(2)),
            "1 was shown since, so 2 is the oldest"
        );
        assert_eq!(homes.shown(&key(17)).number(), HomeId::of(17));
        let forgotten = homes.forget(|home| home.project() == of(3));
        assert_eq!(forgotten.len(), 1);
        assert_eq!(forgotten[0].project(), of(3));
        let far = Key {
            on: Machine::Remote("nixos".parse().unwrap()),
            project: of(3),
        };
        let dropped = homes.show(&far, |number| {
            Home::new(number, ask::AskId::of(18), far.on.clone(), far.project)
        });
        assert!(dropped.is_none(), "the forgotten home made room");
        assert_eq!(
            homes.shown(&far).machine(),
            &far.on,
            "a home is of its machine as well as its project"
        );
        assert_eq!(homes.iter_mut().count(), KEPT_MAX);
    }

    #[test]
    fn esc_and_ctrl_c_with_no_turn_keep_the_talk_and_marks() {
        use crossterm::event::{KeyEvent, KeyEventKind};

        let (mut home, now) = (home(), Instant::now());
        home.listed(Ok(listed()), now);
        press(&mut home, KeyCode::Tab);
        press(&mut home, KeyCode::Char('x'));
        let mut asks = Some(ask::AskId::of(1));
        let mut turns = None;
        for event in [
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::SHIFT),
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::SHIFT, KeyEventKind::Repeat),
        ] {
            let key = PressedKey::parse(event).expect("test key is not a release");
            let keyed = home.key(&key, &mut asks, &mut turns, Harness::ClaudeCode);
            assert!(matches!(keyed, Keyed::Ignored), "{key:?} -> {keyed:?}");
            assert_eq!(
                (asks, home.list.marked().iter().count()),
                (Some(ask::AskId::of(1)), 1),
                "{key:?} keeps the idle home's ask and marks"
            );
            assert!(home.ask_numbered(ask::AskId::of(1)).is_some());
            assert!(shown(&mut home, 60, 14).contains(
                &"│ › x                                                      │".to_owned()
            ));
        }
    }

    #[test]
    fn turning_home_ignores_esc_and_repeats_and_stops_on_stop_turn_or_ctrl_c_press() {
        use crossterm::event::{KeyEvent, KeyEventKind};

        let mut home = home();
        let mut asks = Some(ask::AskId::of(1));
        let mut turns = None;
        let turn = home
            .ask_numbered(ask::AskId::of(1))
            .expect("named home holds ask")
            .in_a_turn(Harness::ClaudeCode, None);
        for event in [
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::SHIFT),
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::SHIFT, KeyEventKind::Repeat),
            KeyEvent::new_with_kind(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
                KeyEventKind::Repeat,
            ),
        ] {
            let key = PressedKey::parse(event).expect("test key is not a release");
            let keyed = home.key(&key, &mut asks, &mut turns, Harness::ClaudeCode);
            assert!(matches!(keyed, Keyed::Ignored), "{key:?} -> {keyed:?}");
            assert_eq!(home.turning_ask_turn(), Some(turn));
        }

        assert_eq!(home.stop_turn(&mut asks), Some(turn));
        assert!(!home.turning());
        assert_eq!(asks, Some(ask::AskId::of(2)));
        assert_eq!(home.stop_turn(&mut asks), None);

        let second = home
            .ask_numbered(ask::AskId::of(2))
            .expect("stopped home advances ask id")
            .in_a_turn(Harness::ClaudeCode, None);
        let interrupt = PressedKey::parse(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
            .expect("Ctrl+c is a press");
        assert!(matches!(
            home.key(&interrupt, &mut asks, &mut turns, Harness::ClaudeCode),
            Keyed::Cancel(canceled) if canceled == second
        ));
        assert!(!home.turning());
    }

    #[test]
    fn a_queued_prompt_is_sent_with_what_was_marked_when_it_was_queued() {
        fn told(pending: &ask::Pending) -> (String, Vec<u32>, Vec<u32>) {
            let AskWire::General(request) = pending.asked().to_wire(None) else {
                panic!("a home asks in general: {pending:?}");
            };
            (request.words, request.marked_issues, request.marked_pulls)
        }

        let (mut home, now) = (home(), Instant::now());
        home.listed(Ok(listed()), now);
        let first = home
            .ask_numbered(ask::AskId::of(1))
            .expect("named home holds ask")
            .in_a_turn(Harness::ClaudeCode, None);

        press(&mut home, KeyCode::Tab);
        home.paste("close these");
        press(&mut home, KeyCode::Enter);
        press(&mut home, KeyCode::Up);
        press(&mut home, KeyCode::Tab);
        press(&mut home, KeyCode::Tab);
        home.paste("label these");
        press(&mut home, KeyCode::Enter);
        press(&mut home, KeyCode::Tab);

        let mut turns = Some(first);
        let mut turn = first;
        for expected in [
            ("close these".to_owned(), vec![], vec![524]),
            ("label these".to_owned(), vec![507], vec![]),
        ] {
            let (_, next) = home
                .ask_numbered(ask::AskId::of(1))
                .expect("a clean end keeps the ask number")
                .heard_then_next(
                    turn,
                    ask::Heard::Ended(Ok(())),
                    &mut turns,
                    Harness::ClaudeCode,
                );
            let next = next.expect("a clean end sends the next queued prompt");
            assert_eq!(told(&next), expected);
            turn = next.turn();
        }
    }

    #[test]
    fn normal_focus_on_home_hides_prompt_cursor_and_shows_normal_hints() {
        let (mut home, now) = (home(), Instant::now());
        home.listed(Ok(listed()), now);
        press(&mut home, KeyCode::Char('x'));
        assert_eq!(
            shown_with(
                &mut home,
                60,
                14,
                Focus::Normal(SingleKeyShortcuts::Enabled)
            )[10..],
            [
                "╭─ Ask ─────────────────────────────────────────── w/lune ─╮",
                "│ › x                                                      │",
                "│ <i> - Insert, <SPACE> - Menu                             │",
                "╰──────────────────────────────────────────────────────────╯",
            ]
        );
        assert_eq!(
            shown_with(&mut home, 60, 14, Focus::Unfocused)[10..],
            [
                "╭─ Ask ─────────────────────────────────────────── w/lune ─╮",
                "│ › x                                                      │",
                "│                                                          │",
                "╰──────────────────────────────────────────────────────────╯",
            ]
        );
    }

    #[test]
    fn text_in_a_home_s_ask_box_can_be_selected_and_copied_while_the_lists_above_cannot() {
        use crossterm::event::{MouseButton, MouseEventKind};

        let event = |kind, column, row| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let mut home = home();
        let asked = home
            .ask_numbered(ask::AskId::of(1))
            .expect("named home holds ask");
        let turn = asked.in_a_turn(Harness::ClaudeCode, None);
        asked.heard(
            turn,
            ask::Heard::Step(luned::asks::Step::Said("Ready to merge #524.".to_owned())),
        );
        asked.heard(turn, ask::Heard::Ended(Ok(())));
        let area = Rect::new(10, 0, 50, 16);
        let mut buffer = Buffer::empty(area);
        home.draw(
            &mut buffer,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        let left = MouseButton::Left;
        assert_eq!(
            home.mouse(event(MouseEventKind::Down(left), 12, 0)),
            ask::Mouse::Ignored,
            "lists above the ask box do not start ask selection"
        );

        let answer_y = (area.top()..area.bottom())
            .find(|&y| {
                let row: String = (area.left()..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                row.contains("Ready to merge #524.")
            })
            .expect("answer row drawn inside home ask box");
        let start_x = area.x + 2;
        let end_x = area.x + 21;
        assert_eq!(
            home.mouse(event(MouseEventKind::Down(left), start_x, answer_y)),
            ask::Mouse::Started
        );
        assert_eq!(
            home.mouse(event(MouseEventKind::Drag(left), end_x, answer_y)),
            ask::Mouse::Active
        );
        let ask::Mouse::Copied(excerpt) =
            home.mouse(event(MouseEventKind::Up(left), end_x, answer_y))
        else {
            panic!("releasing drag inside home ask box copies excerpt");
        };
        assert_eq!(&*excerpt, "Ready to merge #524.");

        let mut redrawn = Buffer::empty(area);
        home.draw(
            &mut redrawn,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert!(
            redrawn[(start_x, answer_y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            redrawn[(end_x, answer_y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        home.unsweep();
        let mut cleared = Buffer::empty(area);
        home.draw(
            &mut cleared,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert!(
            !cleared[(start_x, answer_y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
    }

    #[test]
    fn a_conflicting_pull_request_shows_conflicts_in_red_ahead_of_its_branch() {
        let (mut home, now) = (home(), Instant::now());
        let pulls = vec![
            Pull {
                number: pull_num(524),
                title: "Fix merge".to_owned(),
                draft: false,
                branch: said("issue-511"),
                author: None,
                mergeability: Some(Mergeability::Conflicting),
            },
            Pull {
                number: pull_num(526),
                title: "Clean change".to_owned(),
                draft: false,
                branch: said("issue-520"),
                author: None,
                mergeability: Some(Mergeability::Mergeable),
            },
        ];
        home.listed(
            Ok(Listed::Work(
                Work::new(Issues::Open(vec![]), pulls, More::default()).unwrap(),
            )),
            now,
        );
        let area = Rect::new(0, 0, 90, 10);
        let mut buffer = Buffer::empty(area);
        home.draw(
            &mut buffer,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        let line = |y: u16| {
            let text: String = (0..area.width).map(|x| buffer[(x, y)].symbol()).collect();
            text.trim_end().to_owned()
        };
        assert!(line(3).ends_with("conflicts · issue-511"), "{}", line(3));
        assert!(
            line(4).ends_with("issue-520") && !line(4).contains("conflicts"),
            "{}",
            line(4)
        );
        let cells: Vec<&str> = (0..area.width).map(|x| buffer[(x, 3)].symbol()).collect();
        let start = cells
            .windows("conflicts".len())
            .position(|it| it.concat() == "conflicts");
        let start = u16::try_from(start.expect("conflicts")).unwrap();
        assert_eq!(
            buffer[(start, 3)].fg,
            moonlight::readable_on(moonlight::RED, moonlight::SELECTION_FOCUSED)
        );
        let dot = start + u16::try_from("conflicts".len()).unwrap();
        assert_eq!(
            buffer[(dot, 3)].fg,
            moonlight::readable_on(moonlight::MUTE, moonlight::SELECTION_FOCUSED)
        );
        let narrow_60 = shown(&mut home, 60, 10);
        assert!(narrow_60[3].ends_with("conflicts"), "{narrow_60:?}");
        assert!(!narrow_60[3].contains("issue-511"), "{narrow_60:?}");
        assert!(!narrow_60[4].contains("issue-520"), "{narrow_60:?}");

        let narrow = Rect::new(0, 0, 45, 10);
        let mut narrow_buffer = Buffer::empty(narrow);
        home.draw(
            &mut narrow_buffer,
            narrow,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        let narrow_line: String = (0..narrow.width)
            .map(|x| narrow_buffer[(x, 3)].symbol())
            .collect();
        let narrow_line = narrow_line.trim_end();
        assert!(narrow_line.ends_with("conflicts"), "{narrow_line:?}");
        let badge_x = u16::try_from(narrow_line.rfind("conflicts").expect("conflicts")).unwrap();
        assert_eq!(
            narrow_buffer[(badge_x, 3)].fg,
            moonlight::readable_on(moonlight::RED, moonlight::SELECTION_FOCUSED)
        );
    }

    #[test]
    fn docked_ask_supports_alt_y_and_single_click_copy_hint() {
        use crossterm::event::{MouseButton, MouseEventKind};

        let event = |kind, column, row| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let mut home = home();
        let mut asks = Some(ask::AskId::of(1));
        let mut turns = None;
        let alt_y = PressedKey::press(KeyCode::Char('y'), KeyModifiers::ALT);

        assert!(matches!(
            home.key(&alt_y, &mut asks, &mut turns, Harness::ClaudeCode),
            Keyed::Ignored
        ));

        let area = Rect::new(10, 0, 64, 16);
        let mut before = Buffer::empty(area);
        home.draw(
            &mut before,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        let before_text: String = (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| before[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!before_text.contains("Copy"), "{before_text}");

        let asked = home
            .ask_numbered(ask::AskId::of(1))
            .expect("named home holds ask");
        let turn = asked.in_a_turn(Harness::ClaudeCode, None);
        asked.heard(
            turn,
            ask::Heard::Step(luned::asks::Step::Said("Docked reply text.".to_owned())),
        );
        asked.heard(turn, ask::Heard::Ended(Ok(())));

        let Keyed::Copy(excerpt) = home.key(&alt_y, &mut asks, &mut turns, Harness::ClaudeCode)
        else {
            panic!("Alt+y in docked Ask copies latest reply");
        };
        assert_eq!(&*excerpt, "Docked reply text.");

        let mut after = Buffer::empty(area);
        home.draw(
            &mut after,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        let (copy_x, copy_y) = (area.top()..area.bottom())
            .find_map(|y| {
                let cells: Vec<&str> = (area.left()..area.right())
                    .map(|x| after[(x, y)].symbol())
                    .collect();
                cells
                    .windows(4)
                    .position(|window| window == ["C", "o", "p", "y"])
                    .map(|col| (area.left() + u16::try_from(col).unwrap(), y))
            })
            .expect("docked Ask footer draws Copy hint when a reply exists");

        let left = MouseButton::Left;
        assert_eq!(
            home.mouse(event(MouseEventKind::Down(left), copy_x, copy_y)),
            ask::Mouse::Copied(Excerpt::of("Docked reply text.".to_owned()).unwrap())
        );
    }

    fn reference_draw_lists(home: &Home, buffer: &mut Buffer, area: Rect, focus: Focus) {
        let width = usize::from(area.width);
        let head_line = project_head(&home.named, width);
        let mut head = vec![head_line];
        if let Listing::Came {
            shown: Shown::Listed {
                stale: Some(why), ..
            },
            ..
        } = home.list.listing()
        {
            let why = format!(" not listed again: {why}");
            head.push(Line::styled(
                sidebar::cut(&why, width),
                Style::new().fg(moonlight::RED),
            ));
        }
        head.push(Line::default());

        let (lines, at) = reference_list_lines(home, width, focus == Focus::Insert);
        let rows = usize::from(area.height);
        let below = rows.saturating_sub(head.len());
        let top = match at {
            Some(at) if at >= below => at + 1 - below,
            Some(_) | None => 0,
        };
        let shown = head
            .into_iter()
            .chain(lines.into_iter().skip(top))
            .take(rows);
        for (line, y) in shown.zip(area.top()..area.bottom()) {
            buffer.set_line(area.x, y, &line, area.width);
        }
    }

    fn reference_list_lines(
        home: &Home,
        width: usize,
        list_focused: bool,
    ) -> (Vec<Line<'static>>, Option<usize>) {
        let dim = Style::new().fg(moonlight::MUTE);
        let shown = match home.list.listing() {
            Listing::Asking => {
                return (
                    vec![Line::styled(
                        sidebar::cut(&format!("   {ASKING}"), width.saturating_sub(1)),
                        dim,
                    )],
                    None,
                );
            }
            Listing::Came { shown, .. } => shown,
        };
        let work = match shown {
            Shown::Unhosted => return (menu::wrap(&format!(" {UNHOSTED}"), width, dim), None),
            Shown::Unlisted(why) => {
                let said = format!(" gh lists nothing here: {why}");
                let red = Style::new().fg(moonlight::RED);
                return (menu::wrap(&said, width, red), None);
            }
            Shown::Listed { listed, .. } => listed.work(),
        };
        let width_num = work
            .issues()
            .open()
            .iter()
            .map(|it| it.number.width())
            .chain(work.pulls().iter().map(|it| it.number.width()))
            .max()
            .unwrap_or(0);
        let max_side_width = work
            .pulls()
            .iter()
            .map(side_width_pull)
            .chain(work.issues().open().iter().map(side_width_issue))
            .max()
            .unwrap_or(0);
        let (mut lines, mut at) = (Vec::new(), None);
        let heading = |title: &str, count: usize, more: bool| {
            let more = if more { "+" } else { "" };
            Line::from(vec![
                Span::styled(
                    format!(" {title}"),
                    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" · {count}{more}"), dim),
            ])
        };
        lines.push(heading(
            "Pull requests",
            work.pulls().len(),
            work.more().pulls,
        ));
        if work.pulls().is_empty() {
            lines.push(Line::styled(
                sidebar::cut("   no open pull requests", width.saturating_sub(1)),
                dim,
            ));
        }
        for pull in work.pulls() {
            let here = home.list.cursor() == Some(Item::Pull(pull.number));
            at = at.or(here.then_some(lines.len()));
            let state = if !here {
                moonlight::SelectionState::None
            } else if list_focused {
                moonlight::SelectionState::Focused
            } else {
                moonlight::SelectionState::Resting
            };
            let marked = home.list.marked().contains(&Item::Pull(pull.number));
            let plain;
            let side = if pull.mergeability == Some(Mergeability::Conflicting) {
                Side::Conflicting {
                    branch: &pull.branch,
                    draft: pull.draft,
                }
            } else if pull.draft {
                plain = format!("{}{SIDE_SEPARATOR}draft", pull.branch);
                Side::Plain(&plain)
            } else {
                Side::Plain(pull.branch.as_str())
            };
            let pull_label = pull.number.to_string();
            lines.push(row(
                width,
                (state, marked),
                (&pull_label, width_num),
                &pull.title,
                (side, max_side_width),
            ));
        }
        lines.push(Line::default());
        let issues = match work.issues() {
            Issues::Open(issues) => issues,
            Issues::Off => {
                lines.push(Line::styled(
                    " Issues",
                    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
                ));
                lines.push(Line::styled(
                    sidebar::cut(ISSUES_OFF, width.saturating_sub(1)),
                    dim,
                ));
                return (lines, at);
            }
        };
        lines.push(heading("Issues", issues.len(), work.more().issues));
        if issues.is_empty() {
            lines.push(Line::styled(
                sidebar::cut("   no open issues", width.saturating_sub(1)),
                dim,
            ));
        }
        for issue in issues {
            let here = home.list.cursor() == Some(Item::Issue(issue.number));
            at = at.or(here.then_some(lines.len()));
            let state = if !here {
                moonlight::SelectionState::None
            } else if list_focused {
                moonlight::SelectionState::Focused
            } else {
                moonlight::SelectionState::Resting
            };
            let marked = home.list.marked().contains(&Item::Issue(issue.number));
            let side = issue.labels.join(", ");
            let issue_label = issue.number.to_string();
            lines.push(row(
                width,
                (state, marked),
                (&issue_label, width_num),
                &issue.title,
                (Side::Plain(&side), max_side_width),
            ));
        }
        (lines, at)
    }

    fn assert_lists_match_reference(home: &mut Home, area: Rect) {
        for focus in [Focus::Insert, Focus::Normal(SingleKeyShortcuts::Enabled)] {
            let mut actual = Buffer::empty(area);
            let mut expected = Buffer::empty(area);
            home.draw_lists(&mut actual, area, focus);
            reference_draw_lists(home, &mut expected, area, focus);
            assert_eq!(actual, expected, "mismatch for area {area:?} {focus:?}");
        }
    }

    fn full_work() -> Listed {
        let issues: Vec<Issue> = (1..=50)
            .map(|at| Issue {
                number: issue_num(1000 + at),
                title: format!("Issue title number {at} with enough text to wrap or truncate"),
                labels: vec!["bug".to_owned(), "priority-high".to_owned()],
            })
            .collect();
        let pulls: Vec<Pull> = (1..=50)
            .map(|at| Pull {
                number: pull_num(2000 + at),
                title: format!("Pull request title {at} touching home list rendering"),
                draft: at % 3 == 0,
                branch: said(&format!("feature/branch-{at}")),
                author: None,
                mergeability: (at % 5 == 0).then_some(Mergeability::Conflicting),
            })
            .collect();
        Listed::Work(Work::new(Issues::Open(issues), pulls, More::default()).unwrap())
    }

    #[test]
    fn windowed_lists_match_reference_across_scrolling_marking_and_states() {
        let (mut home, now) = (home(), Instant::now());
        let area = Rect::new(0, 0, 60, 14);
        assert_lists_match_reference(&mut home, area);
        for tiny_height in 0..=4 {
            assert_lists_match_reference(&mut home, Rect::new(0, 0, 60, tiny_height));
        }
        assert_lists_match_reference(&mut home, Rect::new(0, 0, 60, 500));

        home.listed(Ok(full_work()), now);
        for step in 0..105 {
            if step % 11 == 0 {
                press(&mut home, KeyCode::Tab);
            } else {
                press(&mut home, KeyCode::Down);
            }
            assert_lists_match_reference(&mut home, area);
        }
        for _ in 0..105 {
            press(&mut home, KeyCode::Up);
            assert_lists_match_reference(&mut home, area);
        }
        for tiny_height in 0..=4 {
            assert_lists_match_reference(&mut home, Rect::new(0, 0, 60, tiny_height));
        }
        assert_lists_match_reference(&mut home, Rect::new(0, 0, 60, 500));

        home.relist(now + AGAIN);
        home.listed(Err("network timeout".to_owned()), now + AGAIN);
        assert_lists_match_reference(&mut home, area);
        for tiny_height in 0..=4 {
            assert_lists_match_reference(&mut home, Rect::new(0, 0, 60, tiny_height));
        }
        assert_lists_match_reference(&mut home, Rect::new(0, 0, 60, 500));

        home.relist(now + AGAIN * 2);
        home.listed(Ok(work(&[], &[])), now + AGAIN * 2);
        assert_lists_match_reference(&mut home, area);

        home.relist(now + AGAIN * 3);
        let only_issues: [(u32, &str, &[&str]); 2] = [
            (7, "Short number", &["docs"]),
            (10000, "Wide number", &["bug"]),
        ];
        home.listed(Ok(work(&only_issues, &[])), now + AGAIN * 3);
        assert_lists_match_reference(&mut home, area);
        press(&mut home, KeyCode::Down);
        assert_lists_match_reference(&mut home, area);

        home.relist(now + AGAIN * 4);
        let pulls = vec![Pull {
            number: pull_num(42),
            title: "Only PR".to_owned(),
            draft: false,
            branch: said("main-fix"),
            author: None,
            mergeability: None,
        }];
        home.listed(
            Ok(Listed::Work(
                Work::new(Issues::Off, pulls, More::default()).unwrap(),
            )),
            now + AGAIN * 4,
        );
        assert_lists_match_reference(&mut home, area);

        home.relist(now + AGAIN * 5);
        home.listed(
            Ok(Listed::Work(
                Work::new(Issues::Off, Vec::new(), More::default()).unwrap(),
            )),
            now + AGAIN * 5,
        );
        assert_lists_match_reference(&mut home, area);

        home.relist(now + AGAIN * 6);
        home.listed(Ok(Listed::Unhosted), now + AGAIN * 6);
        assert_lists_match_reference(&mut home, area);

        home.relist(now + AGAIN * 7);
        home.listed(Err("gh missing".to_owned()), now + AGAIN * 7);
        assert_lists_match_reference(&mut home, area);
    }

    #[test]
    fn list_cache_hits_on_unchanged_redraws_and_invalidates_on_mutations_and_resize() {
        let (mut home, now) = (home(), Instant::now());
        home.listed(Ok(full_work()), now);
        let area = Rect::new(0, 0, 60, 24);
        let mut buffer = Buffer::empty(area);

        home.draw(
            &mut buffer,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 1);
        let first_rows = home.list.rows_formatted();
        assert!(first_rows > 0 && first_rows < 24, "formatted {first_rows}");

        for _ in 0..10 {
            home.draw(
                &mut buffer,
                area,
                Focus::Insert,
                SystemTime::UNIX_EPOCH,
                false,
            );
        }
        assert_eq!(home.list.list_rebuilds(), 1);
        assert_eq!(home.list.rows_formatted(), first_rows);

        for tiny_height in 0..=2 {
            let tiny = Rect::new(0, 0, 60, tiny_height);
            let mut tiny_buf = Buffer::empty(tiny);
            home.draw_lists(&mut tiny_buf, tiny, Focus::Insert);
        }
        assert_eq!(
            home.list.list_rebuilds(),
            1,
            "zero-row list viewports do not rebuild or evict the cache"
        );
        home.draw(
            &mut buffer,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(
            home.list.list_rebuilds(),
            1,
            "cache remains warm after a zero-row list viewport"
        );

        press(&mut home, KeyCode::Up);
        home.draw(
            &mut buffer,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(
            home.list.list_rebuilds(),
            1,
            "clamped step_up does not invalidate cache"
        );

        press(&mut home, KeyCode::Down);
        home.draw(
            &mut buffer,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 2);

        press(&mut home, KeyCode::Up);
        home.draw(
            &mut buffer,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 3);

        home.mark();
        home.draw(
            &mut buffer,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 4);

        let wider = Rect::new(0, 0, 80, 24);
        let mut wider_buf = Buffer::empty(wider);
        home.draw(
            &mut wider_buf,
            wider,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 5);

        let taller = Rect::new(0, 0, 80, 30);
        let mut taller_buf = Buffer::empty(taller);
        home.draw(
            &mut taller_buf,
            taller,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 6);

        assert!(home.relist(now + AGAIN));
        home.draw(
            &mut taller_buf,
            taller,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(
            home.list.list_rebuilds(),
            6,
            "starting a relist does not invalidate the cached visible rows"
        );

        home.listed(Err("stale".to_owned()), now + AGAIN);
        home.draw(
            &mut taller_buf,
            taller,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 7);

        home.relist(now + AGAIN * 2);
        home.listed(Ok(full_work()), now + AGAIN * 2);
        home.draw(
            &mut taller_buf,
            taller,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 8);
    }

    #[test]
    fn redraw_1000_frames_of_full_home_at_60x24() {
        let (mut home, now) = (home(), Instant::now());
        home.listed(Ok(full_work()), now);
        let area = Rect::new(0, 0, 60, 24);
        let mut buffer = Buffer::empty(area);
        for _ in 0..1000 {
            home.draw(
                &mut buffer,
                area,
                Focus::Insert,
                SystemTime::UNIX_EPOCH,
                false,
            );
        }
        assert_eq!(home.list.list_rebuilds(), 1);
        assert_eq!(home.list.rows_formatted(), 17);
        assert_eq!(buffer[(1, 0)].symbol(), "l");
    }

    #[test]
    fn docked_ask_keeps_primary_actions_as_the_footer_narrows() {
        let mut home = home();
        home.listed(Ok(listed()), Instant::now());
        let ask = home.ask_numbered(ask::AskId::of(1)).unwrap();
        let turn = ask.in_a_turn(Harness::ClaudeCode, None);
        let reply = "A line of the reply.\n".repeat(12);
        assert_eq!(
            ask.heard(turn, ask::Heard::Step(luned::asks::Step::Said(reply))),
            None
        );
        let footer = |home: &mut Home, width, focus| {
            let area = Rect::new(0, 0, width, 16);
            let mut buffer = Buffer::empty(area);
            home.draw(&mut buffer, area, focus, SystemTime::UNIX_EPOCH, true);
            let row: String = (0..width)
                .map(|x| buffer[(x, area.bottom() - 2)].symbol())
                .collect();
            assert!(!row.contains('/'), "{row}");
            row
        };

        for width in [48, 88, 168] {
            let row = footer(&mut home, width, Focus::Insert);
            assert!(row.contains("Queue"), "{row}");
            assert!(row.contains("Stop"), "{row}");
            assert!(row.contains("Mark"), "{row}");
            assert_eq!(row.contains("Copy"), width >= 88, "{row}");
            assert_eq!(row.contains("Read aloud"), width >= 88, "{row}");
            assert_eq!(row.contains("Move"), width >= 88, "{row}");
            assert_eq!(row.contains("Scroll"), width == 168, "{row}");
        }

        let ask = home.ask_numbered(ask::AskId::of(1)).unwrap();
        assert_eq!(ask.heard(turn, ask::Heard::Ended(Ok(()))), None);
        for width in [48, 88, 168] {
            let row = footer(&mut home, width, Focus::Insert);
            assert!(row.contains("Send"), "{row}");
            assert!(row.contains("Copy"), "{row}");
            assert!(!row.contains("Stop"), "{row}");
            assert!(!row.contains("Queue"), "{row}");
        }
        for (shortcuts, binding) in [
            (SingleKeyShortcuts::Enabled, "<i>"),
            (SingleKeyShortcuts::Alt, "<Alt i>"),
            (SingleKeyShortcuts::Disabled, "<ENTER>"),
        ] {
            let row = footer(&mut home, 48, Focus::Normal(shortcuts));
            assert!(row.contains(binding), "{row}");
            assert!(row.contains("Insert"), "{row}");
            assert!(row.contains("Menu"), "{row}");
            assert!(row.contains("Copy"), "{row}");
            assert!(!row.contains("Read aloud"), "{row}");
        }
    }

    #[test]
    fn docked_ask_offers_read_aloud_when_focused_and_readable_and_clicks_it() {
        use crossterm::event::{MouseButton, MouseEventKind};

        let mut home = home();
        assert!(!home.offers_read_aloud());
        assert_eq!(home.read_aloud(), ask::ReadAloud::Nothing);

        let area = Rect::new(0, 0, 80, 16);
        let render = |home: &mut Home, focus: Focus, reads: bool| {
            let mut buffer = Buffer::empty(area);
            home.draw(&mut buffer, area, focus, SystemTime::UNIX_EPOCH, reads);
            let text: String = (area.top()..area.bottom())
                .map(|y| {
                    (area.left()..area.right())
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            (buffer, text)
        };

        let asked = home
            .ask_numbered(ask::AskId::of(1))
            .expect("named home holds ask");
        let turn = asked.in_a_turn(Harness::ClaudeCode, None);
        assert_eq!(
            asked.heard(
                turn,
                ask::Heard::Step(luned::asks::Step::Said("Docked answer.".to_owned())),
            ),
            None
        );
        assert_eq!(asked.heard(turn, ask::Heard::Ended(Ok(()))), None);
        assert!(home.offers_read_aloud());

        assert!(
            !render(&mut home, Focus::Unfocused, true)
                .1
                .contains("Read aloud")
        );
        assert!(
            !render(&mut home, Focus::Insert, false)
                .1
                .contains("Read aloud")
        );
        let (buffer, focused_text) = render(&mut home, Focus::Insert, true);
        assert!(focused_text.contains("<Alt y> - Copy"), "{focused_text}");
        assert!(
            focused_text.contains("<Alt u> - Read aloud"),
            "{focused_text}"
        );

        let (read_x, read_y) = (area.top()..area.bottom())
            .find_map(|y| {
                let cells: Vec<&str> = (area.left()..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                cells
                    .windows(10)
                    .position(|window| window == ["R", "e", "a", "d", " ", "a", "l", "o", "u", "d"])
                    .map(|col| (area.left() + u16::try_from(col).unwrap(), y))
            })
            .expect("docked Ask footer draws Read aloud hint");
        assert_eq!(
            home.mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: read_x,
                row: read_y,
                modifiers: KeyModifiers::NONE,
            }),
            ask::Mouse::ReadAloud
        );

        assert_eq!(
            home.read_aloud(),
            ask::ReadAloud::Now("Docked answer.".to_owned())
        );
        assert!(!home.offers_read_aloud());
        assert_eq!(home.read_aloud(), ask::ReadAloud::AskedBefore);
        assert!(
            !render(&mut home, Focus::Insert, true)
                .1
                .contains("Read aloud")
        );
    }

    #[test]
    fn docked_ask_scrolls_with_page_keys_shift_arrows_and_wheel_while_bare_arrows_move_home_list() {
        use crossterm::event::MouseEventKind;

        let mut home = home();
        let now = Instant::now();
        home.listed(Ok(listed()), now);
        let asked = home
            .ask_numbered(ask::AskId::of(1))
            .expect("named home holds ask");
        let turn = asked.in_a_turn(Harness::ClaudeCode, None);
        let long_reply = (1..=16)
            .map(|n| format!("home reply {n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            asked.heard(turn, ask::Heard::Step(luned::asks::Step::Said(long_reply))),
            None
        );
        assert_eq!(asked.heard(turn, ask::Heard::Ended(Ok(()))), None);

        let area = Rect::new(0, 0, 80, 18);
        let render = |home: &mut Home| {
            let mut buffer = Buffer::empty(area);
            home.draw(
                &mut buffer,
                area,
                Focus::Insert,
                SystemTime::UNIX_EPOCH,
                false,
            );
            (area.top()..area.bottom())
                .map(|y| {
                    (area.left()..area.right())
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };

        let before = render(&mut home);
        assert!(
            before
                .iter()
                .any(|row| row.contains("<Pg↑↓>") && row.contains("Scroll")),
            "docked Ask footer shows scroll hint: {before:#?}"
        );
        assert!(before.iter().any(|row| row.contains("home reply 16")));
        assert!(before.iter().any(|row| row.contains(" above")));

        let initial_cursor = home.list.cursor_line();
        let mut asks = Some(ask::AskId::of(1));
        let mut turns = None;
        let bare_down = PressedKey::press(KeyCode::Down, KeyModifiers::NONE);
        assert!(matches!(
            home.key(&bare_down, &mut asks, &mut turns, Harness::ClaudeCode),
            Keyed::Changed
        ));
        let moved_cursor = home.list.cursor_line();
        assert_ne!(
            moved_cursor, initial_cursor,
            "bare Down moves Home list selection"
        );
        let after_bare_down = render(&mut home);
        assert!(
            after_bare_down
                .iter()
                .any(|row| row.contains("home reply 16")),
            "bare Down moves Home list without scrolling Ask"
        );

        let page_up = PressedKey::press(KeyCode::PageUp, KeyModifiers::NONE);
        assert!(matches!(
            home.key(&page_up, &mut asks, &mut turns, Harness::ClaudeCode),
            Keyed::Changed
        ));
        assert_eq!(
            home.list.cursor_line(),
            moved_cursor,
            "PageUp scrolls Ask without moving Home list"
        );
        let after_page_up = render(&mut home);
        assert!(
            after_page_up.iter().any(|row| row.contains(" below")),
            "PageUp scrolls docked Ask upward: {after_page_up:#?}"
        );

        let shift_up = PressedKey::press(KeyCode::Up, KeyModifiers::SHIFT);
        assert!(matches!(
            home.key(&shift_up, &mut asks, &mut turns, Harness::ClaudeCode),
            Keyed::Changed
        ));
        assert_eq!(home.list.cursor_line(), moved_cursor);

        let page_down = PressedKey::press(KeyCode::PageDown, KeyModifiers::NONE);
        let shift_down = PressedKey::press(KeyCode::Down, KeyModifiers::SHIFT);
        assert!(matches!(
            home.key(&shift_down, &mut asks, &mut turns, Harness::ClaudeCode),
            Keyed::Changed
        ));
        assert!(matches!(
            home.key(&page_down, &mut asks, &mut turns, Harness::ClaudeCode),
            Keyed::Changed
        ));
        let back_at_bottom = render(&mut home);
        assert!(
            !back_at_bottom.iter().any(|row| row.contains(" below")),
            "PageDown returns docked Ask to bottom: {back_at_bottom:#?}"
        );

        assert_eq!(
            home.mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: area.x + 2,
                row: area.y + 1,
                modifiers: KeyModifiers::NONE,
            }),
            ask::Mouse::Ignored,
            "wheel over Home list above docked Ask is ignored by Ask"
        );
        assert_eq!(
            home.mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: area.x + 2,
                row: area.bottom() - 2,
                modifiers: KeyModifiers::NONE,
            }),
            ask::Mouse::Active,
            "wheel over docked Ask scrolls Ask"
        );
        let after_wheel = render(&mut home);
        assert!(
            after_wheel.iter().any(|row| row.contains(" below")),
            "wheel scroll updates docked Ask overflow cue: {after_wheel:#?}"
        );

        let mut normal_buf = Buffer::empty(area);
        home.draw(
            &mut normal_buf,
            area,
            Focus::Normal(SingleKeyShortcuts::Enabled),
            SystemTime::UNIX_EPOCH,
            false,
        );
        let normal_rows: Vec<String> = (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| normal_buf[(x, y)].symbol())
                    .collect()
            })
            .collect();
        assert!(
            !normal_rows.iter().any(|row| row.contains("<Pg↑↓>")),
            "normal mode does not advertise PageUp/PageDown scroll hint when scroll keys are inactive: {normal_rows:#?}"
        );
    }

    fn sample_work() -> Listed {
        let pulls = vec![
            Pull {
                number: pull_num(1234),
                title: "Fix retry backoff in job queue".to_owned(),
                draft: false,
                branch: said("feat/retry-v2"),
                author: None,
                mergeability: Some(Mergeability::Conflicting),
            },
            Pull {
                number: pull_num(1235),
                title: "Add health check endpoint for worker".to_owned(),
                draft: false,
                branch: said("feat/health"),
                author: None,
                mergeability: Some(Mergeability::Mergeable),
            },
        ];
        let issues = vec![Issue {
            number: issue_num(1236),
            title: "Refactor auth token cache invalidation".to_owned(),
            labels: vec!["backend".to_owned(), "priority".to_owned()],
        }];
        Listed::Work(Work::new(Issues::Open(issues), pulls, More::default()).unwrap())
    }

    #[test]
    fn hints_truth_gate_move_and_mark_by_listed_item_count() {
        let (mut home, now) = (home(), Instant::now());
        assert_eq!(
            home.hints(Focus::Insert, false),
            vec![(Hint::Enter, "Send")]
        );
        let asking_rows = shown(&mut home, 52, 12);
        assert!(
            asking_rows.iter().any(|row| row.contains("<ENTER> - Send")
                && !row.contains("Move")
                && !row.contains("Mark")),
            "{asking_rows:#?}"
        );

        home.listed(Ok(Listed::Unhosted), now);
        assert_eq!(
            home.hints(Focus::Insert, false),
            vec![(Hint::Enter, "Send")]
        );

        home.relist(now + AGAIN);
        home.listed(Err("gh missing".to_owned()), now + AGAIN);
        assert_eq!(
            home.hints(Focus::Insert, false),
            vec![(Hint::Enter, "Send")]
        );

        home.relist(now + AGAIN * 2);
        home.listed(Ok(work(&[], &[])), now + AGAIN * 2);
        assert_eq!(
            home.hints(Focus::Insert, false),
            vec![(Hint::Enter, "Send")]
        );

        home.relist(now + AGAIN * 3);
        let one_issue: [(u32, &str, &[&str]); 1] = [(10, "Only issue", &[])];
        home.listed(Ok(work(&one_issue, &[])), now + AGAIN * 3);
        assert_eq!(
            home.hints(Focus::Insert, false),
            vec![(Hint::Tab, "Mark"), (Hint::Enter, "Send")]
        );

        home.relist(now + AGAIN * 4);
        home.listed(
            Ok(work(&[], &[(20, "Only PR", "feat/one", false)])),
            now + AGAIN * 4,
        );
        assert_eq!(
            home.hints(Focus::Insert, false),
            vec![(Hint::Tab, "Mark"), (Hint::Enter, "Send")]
        );

        home.relist(now + AGAIN * 5);
        home.listed(Ok(sample_work()), now + AGAIN * 5);
        assert_eq!(
            home.hints(Focus::Insert, false),
            vec![
                (Hint::Moves, "Move"),
                (Hint::Tab, "Mark"),
                (Hint::Enter, "Send"),
            ]
        );

        let mut asks = Some(ask::AskId::of(1));
        let _ = home
            .ask_numbered(ask::AskId::of(1))
            .expect("named home holds ask")
            .in_a_turn(Harness::ClaudeCode, None);
        assert_eq!(
            home.hints(Focus::Insert, false),
            vec![
                (Hint::Moves, "Move"),
                (Hint::Tab, "Mark"),
                (Hint::Enter, "Queue"),
                (Hint::Esc, "Stop"),
            ]
        );
        let _ = home.stop_turn(&mut asks);
    }

    #[test]
    fn selected_row_reflects_focus_state_and_invalidates_cache_on_focus_change() {
        let (mut home, now) = (home(), Instant::now());
        home.listed(Ok(sample_work()), now);
        let area = Rect::new(0, 0, 92, 16);

        let mut insert_buf = Buffer::empty(area);
        home.draw(
            &mut insert_buf,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 1);
        assert_eq!(insert_buf[(0, 3)].symbol(), "▸");
        assert_eq!(insert_buf[(0, 3)].bg, moonlight::SELECTION_FOCUSED);
        assert_eq!(insert_buf[(91, 3)].bg, moonlight::SELECTION_FOCUSED);
        assert!(insert_buf[(11, 3)].modifier.contains(Modifier::BOLD));
        assert_eq!(insert_buf[(0, 4)].symbol(), " ");
        assert_eq!(insert_buf[(0, 4)].bg, ratatui::style::Color::Reset);

        let mut normal_buf = Buffer::empty(area);
        home.draw(
            &mut normal_buf,
            area,
            Focus::Normal(SingleKeyShortcuts::Enabled),
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 2);
        assert_eq!(normal_buf[(0, 3)].symbol(), "▹");
        assert_eq!(normal_buf[(0, 3)].bg, moonlight::SURFACE);
        assert_eq!(normal_buf[(91, 3)].bg, moonlight::SURFACE);
        assert!(!normal_buf[(11, 3)].modifier.contains(Modifier::BOLD));

        let mut unfocused_buf = Buffer::empty(area);
        home.draw(
            &mut unfocused_buf,
            area,
            Focus::Unfocused,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 2);
        assert_eq!(unfocused_buf[(0, 3)].symbol(), "▹");
        assert_eq!(unfocused_buf[(0, 3)].bg, moonlight::SURFACE);
        assert!(!unfocused_buf[(11, 3)].modifier.contains(Modifier::BOLD));

        home.draw(
            &mut insert_buf,
            area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        assert_eq!(home.list.list_rebuilds(), 3);
        assert_eq!(insert_buf[(0, 3)].symbol(), "▸");
        assert_eq!(insert_buf[(0, 3)].bg, moonlight::SELECTION_FOCUSED);
    }

    #[test]
    fn item_numbers_use_cyan_and_all_widths_pass_moonlight_and_colourless_contrast() {
        let (mut home, now) = (home(), Instant::now());
        let _ = home.named(
            "payments-service",
            &Dir::parse("/work/acme-org/payments-service-api").unwrap(),
        );
        home.listed(Ok(sample_work()), now);
        press(&mut home, KeyCode::Tab);
        press(&mut home, KeyCode::Up);

        for width in [52_u16, 92, 172] {
            for focus in [
                Focus::Insert,
                Focus::Normal(SingleKeyShortcuts::Enabled),
                Focus::Unfocused,
            ] {
                let area = Rect::new(0, 0, width, 16);
                let mut buffer = Buffer::empty(area);
                home.draw(&mut buffer, area, focus, SystemTime::UNIX_EPOCH, false);

                for y in 0..10_u16 {
                    for x in 0..width {
                        assert_ne!(
                            buffer[(x, y)].fg,
                            moonlight::YELLOW,
                            "home list row must not reuse moonlight::YELLOW at ({x}, {y}) width {width} {focus:?}"
                        );
                    }
                }

                let selected_bg = if focus == Focus::Insert {
                    moonlight::SELECTION_FOCUSED
                } else {
                    moonlight::SURFACE
                };
                assert_eq!(
                    buffer[(4, 3)].fg,
                    moonlight::readable_on(moonlight::CYAN, selected_bg),
                    "selected PR number uses CYAN on row ground"
                );
                assert_eq!(buffer[(4, 4)].fg, moonlight::CYAN);
                assert_eq!(buffer[(4, 7)].fg, moonlight::CYAN);

                moonlight::assert_buffer_contrast(
                    &buffer,
                    &format!("home width={width} focus={focus:?}"),
                );

                let mut colourless = buffer.clone();
                moonlight::Look::Colourless.recolour(&mut colourless);
                if focus == Focus::Insert {
                    assert!(colourless[(0, 3)].modifier.contains(Modifier::REVERSED));
                    assert!(!colourless[(0, 4)].modifier.contains(Modifier::REVERSED));
                } else {
                    assert!(!colourless[(0, 3)].modifier.contains(Modifier::REVERSED));
                }
            }
        }
    }

    #[test]
    fn a_conflict_reserves_a_gap_only_when_the_badge_fits() {
        let mut home = home();
        home.listed(Ok(sample_work()), Instant::now());
        assert_eq!(shown(&mut home, 16, 12)[3], "▸ ◇ !1234  Fix…");
        assert_eq!(shown(&mut home, 17, 12)[3], "▸ ◇ !1234  Fix …");
        assert_eq!(shown(&mut home, 18, 12)[3], "▸ ◇ !1234  Fi…  …");
    }

    #[test]
    fn project_header_leaves_a_trailing_cell_after_a_multilingual_name() {
        let mut home = home();
        let _ = home.named("لاｶﾞلا", &Dir::parse("/work/payments").unwrap());
        let area = Rect::new(0, 0, 14, 1);
        let mut buffer = Buffer::empty(area);
        home.draw_lists(&mut buffer, area, Focus::Insert);
        assert_eq!(buffer[(9, 0)].symbol(), "w");
        assert_eq!(buffer[(12, 0)].symbol(), "…");
        assert_eq!(buffer[(13, 0)].symbol(), " ");
    }

    #[test]
    fn rails_and_selection_use_the_cells_painted_by_the_terminal() {
        for (branch, labels) in [("Pلاｶﾞxy", &["L"][..]), ("P", &["Lلا", "ｶﾞ"][..])] {
            let mut home = home();
            home.listed(
                Ok(work(&[(1, "Issue", labels)], &[(2, "لاｶﾞ", branch, false)])),
                Instant::now(),
            );
            for (width, rail) in [(64, 56), (120, 112), (172, 112)] {
                let area = Rect::new(0, 0, width, 8);
                let mut buffer = Buffer::empty(area);
                home.draw_lists(&mut buffer, area, Focus::Insert);
                assert_eq!(buffer[(rail, 3)].symbol(), "P");
                assert_eq!(buffer[(rail, 6)].symbol(), "L");
                assert_ne!(buffer[(rail + 6, 3)].symbol(), "…");
                assert_ne!(buffer[(rail + 6, 6)].symbol(), "…");
                assert_eq!(buffer[(rail + 7, 3)].bg, moonlight::SELECTION_FOCUSED);
                if width > 120 {
                    assert_eq!(buffer[(120, 3)].bg, ratatui::style::Color::Reset);
                }
            }
        }
    }

    #[test]
    fn narrow_medium_and_wide_layouts_ellipsize_headers_align_rails_and_bound_measure() {
        let (mut home, now) = (home(), Instant::now());
        let _ = home.named(
            "payments-service",
            &Dir::parse("/work/acme-org/payments-service-api-long-path").unwrap(),
        );
        let asking_narrow = shown(&mut home, 40, 12);
        assert!(asking_narrow[0].ends_with('…'), "{asking_narrow:?}");
        assert!(asking_narrow[0].width() < 40, "{asking_narrow:?}");
        assert!(asking_narrow[2].ends_with('…'), "{asking_narrow:?}");
        assert!(asking_narrow[2].width() < 40, "{asking_narrow:?}");

        let issues_off_work = Listed::Work(
            Work::new(
                Issues::Off,
                vec![Pull {
                    number: pull_num(1234),
                    title: "Fix retry backoff in job queue".to_owned(),
                    draft: false,
                    branch: said("feat/retry-v2"),
                    author: None,
                    mergeability: Some(Mergeability::Conflicting),
                }],
                More::default(),
            )
            .unwrap(),
        );
        home.listed(Ok(issues_off_work), now);
        let narrow_off = shown(&mut home, 52, 14);
        assert!(narrow_off[0].ends_with('…'), "{narrow_off:?}");
        assert!(narrow_off[0].width() < 52, "{narrow_off:?}");
        assert!(narrow_off[6].ends_with('…'), "{narrow_off:?}");
        assert!(narrow_off[6].width() < 52, "{narrow_off:?}");

        home.relist(now + AGAIN);
        home.listed(Ok(sample_work()), now + AGAIN);

        let narrow_52 = shown(&mut home, 52, 16);
        assert!(narrow_52[3].ends_with("conflicts"), "{narrow_52:?}");
        assert!(!narrow_52[3].contains("feat/retry-v2"), "{narrow_52:?}");
        assert!(
            narrow_52[4].ends_with("Add health check endpoint for worker"),
            "{narrow_52:?}"
        );
        assert!(!narrow_52[4].contains("feat/health"), "{narrow_52:?}");
        assert!(
            narrow_52[7].ends_with("Refactor auth token cache invalidation"),
            "{narrow_52:?}"
        );
        assert!(!narrow_52[7].contains("backend"), "{narrow_52:?}");

        let medium_92 = shown(&mut home, 92, 16);
        let col = |line: &str, needle: &str| {
            let byte = line.find(needle).unwrap_or_else(|| {
                panic!("missing {needle:?} in {line:?}");
            });
            line[..byte].width()
        };
        let pr1_col = col(&medium_92[3], "conflicts · feat/retry-v2");
        let pr2_col = col(&medium_92[4], "feat/health");
        let issue_col = col(&medium_92[7], "backend, priority");
        assert_eq!(pr1_col, 66, "{medium_92:#?}");
        assert_eq!(pr2_col, pr1_col, "{medium_92:#?}");
        assert_eq!(issue_col, pr1_col, "{medium_92:#?}");

        let wide_area = Rect::new(0, 0, 172, 16);
        let mut wide_buf = Buffer::empty(wide_area);
        home.draw(
            &mut wide_buf,
            wide_area,
            Focus::Insert,
            SystemTime::UNIX_EPOCH,
            false,
        );
        let wide_row = |y: u16| -> String {
            (0..wide_area.width)
                .map(|x| wide_buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        };
        let wide_pr1 = wide_row(3);
        let wide_pr2 = wide_row(4);
        let wide_issue = wide_row(7);
        let wide_col_1 = col(&wide_pr1, "conflicts · feat/retry-v2");
        let wide_col_2 = col(&wide_pr2, "feat/health");
        let wide_col_3 = col(&wide_issue, "backend, priority");
        assert_eq!(wide_col_1, 94, "{wide_pr1:?}");
        assert_eq!(wide_col_2, wide_col_1, "{wide_pr2:?}");
        assert_eq!(wide_col_3, wide_col_1, "{wide_issue:?}");
        assert!(wide_pr1.width() <= CONTENT_WIDTH_MAX);
        assert!(wide_pr2.width() <= CONTENT_WIDTH_MAX);
        assert!(wide_issue.width() <= CONTENT_WIDTH_MAX);
        assert_eq!(wide_buf[(119, 3)].bg, moonlight::SELECTION_FOCUSED);
        assert_eq!(wide_buf[(120, 3)].bg, ratatui::style::Color::Reset);
    }
}
