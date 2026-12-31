use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroU32;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use lune_domain::agent::{FlowHarness, Harness};
use lune_domain::flows::{
    DependencySummary, FlowLabel, FlowPlace, FlowStageKind, FlowStatus, FlowTitle,
};
use lune_domain::projects::{Dir, PROJECTS_MAX, Role, ViewId, WorktreeId};
use lune_domain::review_watch::{CycleStepReady, WatchedReviewRowState};
use lune_domain::reviews::{ReviewMode, ReviewStage};
use lune_domain::rows::{FlowRow, OrchestratorTerminal};
use lune_protocol::agent_status::AgentStatus;
use lune_protocol::github::{GitHubIssuePage, PullPage};
use lune_protocol::program_status::Title;
use luned::flows::review_store::SavedReview;
use luned::keys::SingleKeyShortcuts;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

use crate::icons;
use crate::indicators;
use crate::machines::Machine;
use crate::moonlight;
use crate::sidebar::{
    self, LiveMark, Place, Rest, SleepingPlace, SpinnerFrame, ViewKey, ViewPlace, WorktreePlace,
};
use crate::state;
use crate::sweep::cells;

pub const FILE: &str = "section";

pub const DONE_FOR: Duration = Duration::from_hours(24);

pub const ENTRIES_MAX: usize = 1024;
pub const CLEAR_LEFT_ORDERS: char = 'P';
pub const HIDE_REVIEW: char = 'h';
pub const TOGGLE_HIDDEN_REVIEWS: char = 'H';

const NAME_INDENT: usize = 1;

pub(crate) const DETAIL_INDENT: usize = 3;

pub(crate) const DOT: &str = " · ";

const TAB_GAP_WIDE: usize = 2;

const TAB_GAP_NARROW: usize = 1;

const _: () = assert!(DETAIL_INDENT > NAME_INDENT);
const _: () = assert!(ENTRIES_MAX >= 512);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Work,
    Flows,
    Reviews,
    Dashboard,
    Orchestrators,
    Inbox,
}

impl Section {
    pub const ALL: [Section; 6] = [
        Section::Work,
        Section::Flows,
        Section::Reviews,
        Section::Dashboard,
        Section::Orchestrators,
        Section::Inbox,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Section::Work => "Work",
            Section::Flows => "Flows",
            Section::Reviews => "Reviews",
            Section::Dashboard => "Dashboard",
            Section::Orchestrators => "Orchestrators",
            Section::Inbox => "Inbox",
        }
    }

    #[must_use]
    pub const fn icon(self) -> &'static str {
        match self {
            Section::Work => icons::WORK,
            Section::Flows => icons::FLOWS,
            Section::Reviews => icons::REVIEWS,
            Section::Dashboard => icons::DASHBOARD,
            Section::Orchestrators => icons::ORCHESTRATOR,
            Section::Inbox => icons::INBOX,
        }
    }

    #[must_use]
    pub const fn key(self) -> char {
        match self {
            Section::Work => '1',
            Section::Flows => '2',
            Section::Reviews => '3',
            Section::Dashboard => '4',
            Section::Orchestrators => '5',
            Section::Inbox => '6',
        }
    }

    #[must_use]
    pub const fn keyed(key: char) -> Option<Section> {
        let mut i = 0;
        while i < Section::ALL.len() {
            if Section::ALL[i].key() == key {
                return Some(Section::ALL[i]);
            }
            i += 1;
        }
        None
    }

    #[must_use]
    pub const fn showing(self) -> Option<Showing> {
        match self {
            Section::Work => Some(Showing::Work),
            Section::Flows => Some(Showing::Flows),
            Section::Reviews => Some(Showing::Reviews),
            Section::Dashboard => None,
            Section::Orchestrators => Some(Showing::Orchestrators),
            Section::Inbox => Some(Showing::Inbox),
        }
    }
}

const _: () = {
    let mut a = 0;
    while a < Section::ALL.len() {
        let mut b = a + 1;
        while b < Section::ALL.len() {
            assert!(
                Section::ALL[a].key() != Section::ALL[b].key(),
                "each section has a key of its own"
            );
            b += 1;
        }
        a += 1;
    }
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Showing {
    #[default]
    Work,
    Flows,
    Reviews,
    Orchestrators,
    Inbox,
}

impl Showing {
    pub const ALL: [Showing; 5] = [
        Showing::Work,
        Showing::Flows,
        Showing::Reviews,
        Showing::Orchestrators,
        Showing::Inbox,
    ];

    #[must_use]
    pub const fn section(self) -> Section {
        match self {
            Showing::Work => Section::Work,
            Showing::Flows => Section::Flows,
            Showing::Reviews => Section::Reviews,
            Showing::Orchestrators => Section::Orchestrators,
            Showing::Inbox => Section::Inbox,
        }
    }

    #[must_use]
    pub fn next(self) -> Showing {
        self.by(1)
    }

    #[must_use]
    pub fn before(self) -> Showing {
        self.by(Showing::ALL.len() - 1)
    }

    fn by(self, step: usize) -> Showing {
        let at = Showing::ALL
            .iter()
            .position(|showing| *showing == self)
            .expect("every showing is listed");
        Showing::ALL[(at + step) % Showing::ALL.len()]
    }

    const fn word(self) -> &'static str {
        match self {
            Showing::Work => "work",
            Showing::Flows => "flows",
            Showing::Reviews => "reviews",
            Showing::Orchestrators => "orchestrators",
            Showing::Inbox => "inbox",
        }
    }

    fn of_word(word: &str) -> Option<Showing> {
        Showing::ALL
            .into_iter()
            .find(|showing| showing.word() == word)
    }
}

pub struct Kept {
    showing: Showing,
    file: Result<PathBuf, state::Unset>,
}

impl Default for Kept {
    fn default() -> Self {
        Kept {
            showing: Showing::Work,
            file: Err(state::Unset),
        }
    }
}

impl Kept {
    pub fn of_state(state_folder: &state::Folder) -> (Self, Option<String>) {
        match state_folder.path(FILE) {
            Ok(file) => Kept::within(file),
            Err(unset) => (
                Kept {
                    showing: Showing::Work,
                    file: Err(unset),
                },
                None,
            ),
        }
    }

    fn within(file: PathBuf) -> (Self, Option<String>) {
        let read = match fs::read_to_string(&file) {
            Ok(text) => Showing::of_word(text.trim())
                .ok_or_else(|| format!("{:?} names no section", text.trim())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Showing::Work),
            Err(error) => Err(error.to_string()),
        };
        let (showing, unread) = match read {
            Ok(showing) => (showing, None),
            Err(why) => (Showing::Work, Some(format!("{}: {why}", file.display()))),
        };
        (
            Kept {
                showing,
                file: Ok(file),
            },
            unread,
        )
    }

    #[must_use]
    pub fn showing(&self) -> Showing {
        self.showing
    }

    pub fn keep(&mut self, showing: Showing) -> Result<(), String> {
        self.showing = showing;
        let file = self.file.as_ref().map_err(ToString::to_string)?;
        let folder = file.parent().expect("a file of the state folder is in it");
        let unfinished = folder.join(format!("{FILE}.{}", state::unfinished()));
        fs::create_dir_all(folder)
            .and_then(|()| fs::write(&unfinished, format!("{}\n", showing.word())))
            .and_then(|()| fs::rename(&unfinished, file))
            .map_err(|error| format!("{}: {error}", file.display()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub work: usize,
    pub flows: usize,
    pub reviews: usize,
    pub orchestrators: usize,
    pub inbox: usize,
}

impl Counts {
    #[must_use]
    pub const fn of(self, section: Section) -> usize {
        match section {
            Section::Work => self.work,
            Section::Flows => self.flows,
            Section::Reviews => self.reviews,
            Section::Dashboard => 0,
            Section::Orchestrators => self.orchestrators,
            Section::Inbox => self.inbox,
        }
    }
}

#[derive(Debug)]
pub struct Strip {
    pub line: Line<'static>,
    pub tabs: Vec<(Range<usize>, Section)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Named {
    Every,
    Counted,
    Shown,
    None,
}

#[must_use]
pub fn strip(width: usize, showing: Showing, counts: Counts, focused: bool) -> Strip {
    let tries = [
        (Named::Every, TAB_GAP_WIDE),
        (Named::Every, TAB_GAP_NARROW),
        (Named::Counted, TAB_GAP_NARROW),
        (Named::Shown, TAB_GAP_NARROW),
        (Named::None, TAB_GAP_NARROW),
    ];
    for (named, gap) in tries {
        let tabs = tabs(showing, counts, named);
        if strip_width(&tabs, gap) <= width {
            return laid_strip(&tabs, gap, showing, focused);
        }
    }
    let mut tabs = tabs(showing, counts, Named::None);
    while !tabs.is_empty() && strip_width(&tabs, TAB_GAP_NARROW) > width {
        let shed = tabs
            .iter()
            .rposition(|tab| tab.section != showing.section())
            .unwrap_or(tabs.len() - 1);
        tabs.remove(shed);
    }
    laid_strip(&tabs, TAB_GAP_NARROW, showing, focused)
}

struct Tab {
    section: Section,
    name: Option<&'static str>,
    count: Option<String>,
}

impl Tab {
    fn width(&self) -> usize {
        let name = self.name.map_or(0, |name| 1 + cells(name));
        let count = self.count.as_ref().map_or(0, |count| 1 + cells(count));
        cells(self.section.icon()) + name + count
    }
}

fn tabs(showing: Showing, counts: Counts, named: Named) -> Vec<Tab> {
    Section::ALL
        .into_iter()
        .map(|section| {
            let shown = section == showing.section();
            let count = counts.of(section);
            let name = match named {
                Named::Every => true,
                Named::Counted => shown || count > 0,
                Named::Shown => shown,
                Named::None => false,
            };
            Tab {
                section,
                name: name.then(|| section.name()),
                count: (count > 0).then(|| count.to_string()),
            }
        })
        .collect()
}

fn strip_width(tabs: &[Tab], gap: usize) -> usize {
    let tabs_width: usize = tabs.iter().map(Tab::width).sum();
    1 + tabs_width + gap * tabs.len().saturating_sub(1)
}

fn laid_strip(tabs: &[Tab], gap: usize, showing: Showing, focused: bool) -> Strip {
    let mut spans = vec![Span::raw(" ")];
    let mut laid = Vec::with_capacity(tabs.len());
    let mut at = 1;
    for (index, tab) in tabs.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(" ".repeat(gap)));
            at += gap;
        }
        let shown = tab.section == showing.section();
        let style = match (shown, focused) {
            (true, true) => Style::new()
                .fg(moonlight::ACCENT)
                .add_modifier(Modifier::BOLD),
            (true, false) => Style::new()
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
            (false, _) => Style::new().fg(moonlight::MUTE),
        };
        spans.push(Span::styled(tab.section.icon(), style));
        if let Some(name) = tab.name {
            spans.push(Span::styled(format!(" {name}"), style));
        }
        if let Some(count) = &tab.count {
            spans.push(Span::styled(
                format!(" {count}"),
                Style::new()
                    .fg(moonlight::YELLOW)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        laid.push((at..at + tab.width(), tab.section));
        at += tab.width();
    }
    let line = Line::from(spans);
    assert_eq!(cells(&line.to_string()), at, "the strip is as wide as laid");
    Strip { line, tabs: laid }
}

pub trait Entry {
    const LIMIT: usize = ENTRIES_MAX;

    type Key: Clone + PartialEq + fmt::Debug;
    type Group: Clone + PartialEq + fmt::Debug;

    fn key(&self) -> Self::Key;

    fn group(&self) -> Self::Group;

    fn heading(group: &Self::Group) -> Option<String>;

    fn lines(&self, width: usize, wall: SystemTime) -> Vec<Line<'static>>;

    fn age_at(&self, lines: Range<usize>) -> Option<(usize, SystemTime)>;

    fn relation_to(&self, _lit: &Self) -> Option<Relation> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    AwaitedBy,
    WaitsOn,
}

impl Relation {
    pub const AWAITED_BY: &'static str = "↑";
    pub const WAITS_ON: &'static str = "↓";

    const fn mark(self) -> &'static str {
        match self {
            Relation::AwaitedBy => Relation::AWAITED_BY,
            Relation::WaitsOn => Relation::WAITS_ON,
        }
    }
}

fn mark_relation(lines: &mut [Line<'static>], relation: Relation) {
    let first = lines.first_mut().expect("an entry takes a line at least");
    let was = first.width();
    let indent = first
        .spans
        .first_mut()
        .filter(|span| *span.content == *" ".repeat(NAME_INDENT))
        .expect("an entry with relations starts with its indent");
    *indent = Span::styled(
        relation.mark(),
        Style::new()
            .fg(moonlight::ACCENT)
            .add_modifier(Modifier::BOLD),
    );
    assert_eq!(first.width(), was, "a mark takes the place of the indent");
}

fn related_lines<E: Entry>(
    entry: &E,
    lit: Option<&E>,
    width: usize,
    wall: SystemTime,
) -> Vec<Line<'static>> {
    let mut lines = entry.lines(width, wall);
    if let Some(relation) = lit.and_then(|lit| entry.relation_to(lit)) {
        mark_relation(&mut lines, relation);
    }
    lines
}

#[cfg(test)]
pub struct Laid {
    pub lines: Vec<Line<'static>>,
    pub entries: Vec<Range<usize>>,
    pub sinces: Vec<(usize, SystemTime)>,
}

pub struct Viewport {
    pub top: usize,
    pub lines: Vec<Line<'static>>,
    pub lit: Option<Range<usize>>,
    pub sinces: Vec<(usize, SystemTime)>,
}

struct HeadingSpan {
    title: String,
    count: usize,
    span: Range<usize>,
}

struct EntrySpan {
    revealed_start: usize,
    span: Range<usize>,
}

impl EntrySpan {
    fn revealed(&self) -> Range<usize> {
        self.revealed_start..self.span.end
    }

    fn revealed_in(&self, room: usize) -> Range<usize> {
        let revealed = self.revealed();
        if revealed.len() <= room {
            revealed
        } else {
            self.span.clone()
        }
    }
}

struct SheetGeometry {
    width: usize,
    day_start: SystemTime,
    header: Vec<Line<'static>>,
    total_lines: usize,
    entries: Vec<EntrySpan>,
    headings: Vec<HeadingSpan>,
}

fn group_counts<E: Entry>(entries: &[E]) -> Vec<(E::Group, usize)> {
    let mut counts: Vec<(E::Group, usize)> = Vec::new();
    for entry in entries {
        let this = entry.group();
        if let Some((_, count)) = counts.last_mut().filter(|(group, _)| *group == this) {
            *count += 1;
        } else if let Some((_, count)) = counts.iter_mut().find(|(group, _)| *group == this) {
            *count += 1;
        } else {
            counts.push((this, 1));
        }
    }
    counts
}

fn count_of<G: PartialEq>(counts: &[(G, usize)], group: &G) -> usize {
    counts
        .iter()
        .find_map(|(seen, count)| (*seen == *group).then_some(*count))
        .expect("every listed group is counted")
}

fn fill_shown(
    lines: &mut [Line<'static>],
    shown: &Range<usize>,
    span: &Range<usize>,
    rendered: Vec<Line<'static>>,
) {
    assert_eq!(lines.len(), shown.len(), "each shown line has a slot");
    assert_eq!(
        rendered.len(),
        span.len(),
        "a cached span keeps its height all through its local day"
    );
    for (line, drawn) in span.clone().zip(rendered) {
        if shown.contains(&line) {
            lines[line - shown.start] = drawn;
        }
    }
}

impl SheetGeometry {
    fn build<E: Entry>(header: &[String], entries: &[E], width: usize, wall: SystemTime) -> Self {
        let day_start = crate::local_time::day_start(wall);
        let header = header_lines(header, width);
        let counts = group_counts(entries);
        let mut entry_spans: Vec<EntrySpan> = Vec::with_capacity(entries.len());
        let mut headings = Vec::new();
        let mut cursor = header.len();
        let mut group = None;
        for (at, entry) in entries.iter().enumerate() {
            let this = entry.group();
            if group.as_ref() != Some(&this)
                && let Some(title) = E::heading(&this)
            {
                if group.is_some() {
                    cursor += 1;
                }
                let count = count_of(&counts, &this);
                let start = cursor;
                cursor += heading(&title, count, width).len();
                headings.push(HeadingSpan {
                    title,
                    count,
                    span: start..cursor,
                });
                group = Some(this.clone());
            }
            let start = cursor;
            let height = entry.lines(width, wall).len();
            assert!(height > 0, "an entry takes a line at least");
            cursor += height;
            let opens_group = at == 0 || entries[at - 1].group() != this;
            let revealed_start = if opens_group {
                entry_spans.last().map_or(0, |before| before.span.end + 1)
            } else {
                start
            };
            entry_spans.push(EntrySpan {
                revealed_start,
                span: start..cursor,
            });
        }
        assert_eq!(entry_spans.len(), entries.len());
        SheetGeometry {
            width,
            day_start,
            header,
            total_lines: cursor,
            entries: entry_spans,
            headings,
        }
    }

    fn holds_at(&self, width: usize, wall: SystemTime) -> bool {
        self.width == width && self.day_start == crate::local_time::day_start(wall)
    }

    fn entry_at(&self, line: usize) -> Option<usize> {
        let at = self.entries.partition_point(|it| it.span.end <= line);
        self.entries
            .get(at)
            .filter(|it| it.span.contains(&line))
            .map(|_| at)
    }
}

pub struct Sheet<E: Entry> {
    entries: Vec<E>,
    header: Vec<String>,
    at: Option<(E::Key, usize)>,
    top: usize,
    geometry: Option<SheetGeometry>,
}

impl<E: Entry> Default for Sheet<E> {
    fn default() -> Self {
        Sheet {
            entries: Vec::new(),
            header: Vec::new(),
            at: None,
            top: 0,
            geometry: None,
        }
    }
}

impl<E: Entry> Sheet<E> {
    pub fn set_header(&mut self, header: Vec<String>) {
        if self.header != header {
            self.header = header;
            self.geometry = None;
        }
    }

    pub fn reset(&mut self) {
        self.at = None;
        self.top = 0;
    }

    pub fn set(&mut self, entries: Vec<E>) {
        assert!(entries.len() <= E::LIMIT, "a sheet lists a bounded count");
        let was = self.lit_index();
        self.entries = entries;
        self.geometry = None;
        self.at = match &self.at {
            Some((key, _)) => match self.entries.iter().position(|it| it.key() == *key) {
                Some(found) => Some((key.clone(), found)),
                None => was
                    .and_then(|was| self.entries.len().checked_sub(1).map(|last| was.min(last)))
                    .map(|at| (self.entries[at].key(), at)),
            },
            None => None,
        };
        self.assert_invariants();
    }

    #[must_use]
    pub fn entries(&self) -> &[E] {
        &self.entries
    }

    #[must_use]
    pub fn lit(&self) -> Option<&E> {
        self.lit_index().map(|at| &self.entries[at])
    }

    #[must_use]
    pub fn lit_index(&self) -> Option<usize> {
        match &self.at {
            Some((_, at)) => Some(*at),
            None => (!self.entries.is_empty()).then_some(0),
        }
    }

    pub fn light(&mut self, at: usize) {
        assert!(at < self.entries.len(), "only a listed entry lights");
        self.at = Some((self.entries[at].key(), at));
        self.assert_invariants();
    }

    pub fn step(&mut self, by: isize) {
        let Some(at) = self.lit_index() else {
            return;
        };
        let last = self.entries.len() - 1;
        self.light(at.saturating_add_signed(by).min(last));
    }

    pub fn end(&mut self, last: bool) {
        let Some(end) = self.entries.len().checked_sub(1) else {
            return;
        };
        self.light(if last { end } else { 0 });
    }

    #[cfg(test)]
    #[must_use]
    pub fn top(&self) -> usize {
        self.top
    }

    #[must_use]
    pub fn day_start(&self) -> SystemTime {
        self.geometry.as_ref().map_or_else(
            || crate::local_time::day_start(SystemTime::now()),
            |cached| cached.day_start,
        )
    }

    fn geometry_at(&mut self, width: usize) -> &SheetGeometry {
        let now = SystemTime::now();
        let geometry = match self.geometry.take() {
            Some(cached) if cached.holds_at(width, now) => cached,
            Some(_) | None => SheetGeometry::build(&self.header, &self.entries, width, now),
        };
        self.geometry.insert(geometry)
    }

    fn render_in_geometry(
        &self,
        geometry: &SheetGeometry,
        room: usize,
        wall: SystemTime,
    ) -> Viewport {
        assert_eq!(
            geometry.entries.len(),
            self.entries.len(),
            "the geometry spans every listed entry"
        );
        let top = self.top;
        let lit_entry = self.lit();
        let lit = self.lit_index().map(|at| geometry.entries[at].span.clone());
        let end = top.saturating_add(room).min(geometry.total_lines);
        let shown = top.min(end)..end;
        let mut lines = vec![Line::default(); shown.len()];
        for (line, drawn) in geometry.header.iter().enumerate().skip(shown.start) {
            if line >= shown.end {
                break;
            }
            lines[line - shown.start] = drawn.clone();
        }
        let first_heading = geometry
            .headings
            .partition_point(|heading| heading.span.end <= shown.start);
        for HeadingSpan { title, count, span } in &geometry.headings[first_heading..] {
            if span.start >= shown.end {
                break;
            }
            let rendered = heading(title, *count, geometry.width);
            fill_shown(&mut lines, &shown, span, rendered);
        }
        let mut sinces = Vec::new();
        let first_entry = geometry
            .entries
            .partition_point(|it| it.span.end <= shown.start);
        for (entry, EntrySpan { span, .. }) in self.entries[first_entry..]
            .iter()
            .zip(&geometry.entries[first_entry..])
        {
            if span.start >= shown.end {
                break;
            }
            let rendered = related_lines(entry, lit_entry, geometry.width, wall);
            fill_shown(&mut lines, &shown, span, rendered);
            sinces.extend(
                entry
                    .age_at(span.clone())
                    .filter(|(line, _)| shown.contains(line)),
            );
        }
        Viewport {
            top,
            lines,
            lit,
            sinces,
        }
    }

    #[must_use]
    pub fn render_viewport(
        &self,
        width: usize,
        room: usize,
        wall: SystemTime,
        empty: &str,
    ) -> Viewport {
        if self.entries.is_empty() {
            let mut lines = header_lines(&self.header, width);
            lines.extend(empty_lines(empty, width));
            let lines = lines.into_iter().skip(self.top).take(room).collect();
            return Viewport {
                top: self.top,
                lines,
                lit: None,
                sinces: Vec::new(),
            };
        }
        match &self.geometry {
            Some(cached) if cached.holds_at(width, wall) => {
                self.render_in_geometry(cached, room, wall)
            }
            Some(_) | None => {
                let built = SheetGeometry::build(&self.header, &self.entries, width, wall);
                self.render_in_geometry(&built, room, wall)
            }
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn laid(&self, width: usize, wall: SystemTime, empty: &str) -> Laid {
        let mut lines = header_lines(&self.header, width);
        let mut entries = Vec::with_capacity(self.entries.len());
        let mut sinces = Vec::new();
        if self.entries.is_empty() {
            lines.extend(empty_lines(empty, width));
        }
        let counts = group_counts(&self.entries);
        let mut group = None;
        for entry in &self.entries {
            let this = entry.group();
            if group.as_ref() != Some(&this)
                && let Some(title) = E::heading(&this)
            {
                if group.is_some() {
                    lines.push(Line::default());
                }
                let count = count_of(&counts, &this);
                lines.extend(heading(&title, count, width));
                group = Some(this);
            }
            let start = lines.len();
            lines.extend(related_lines(entry, self.lit(), width, wall));
            assert!(lines.len() > start, "an entry takes a line at least");
            let span = start..lines.len();
            sinces.extend(entry.age_at(span.clone()));
            entries.push(span);
        }
        assert_eq!(entries.len(), self.entries.len());
        Laid {
            lines,
            entries,
            sinces,
        }
    }

    pub fn reveal(&mut self, width: usize, room: usize, held: bool) {
        let lit = held.then(|| self.lit_index()).flatten();
        let (total_lines, revealed) = {
            let geometry = self.geometry_at(width);
            (
                geometry.total_lines,
                lit.map(|at| (at, geometry.entries[at].revealed_in(room))),
            )
        };
        if let Some((at, revealed)) = revealed {
            if self.at.is_none() {
                self.light(at);
            }
            if revealed.start < self.top {
                self.top = revealed.start;
            } else if revealed.end > self.top + room {
                self.top = revealed.end.saturating_sub(room).min(revealed.start);
            }
        }
        self.top = self.top.min(total_lines.saturating_sub(room.max(1)));
    }

    pub fn scroll(&mut self, by: isize, width: usize, room: usize, held: bool) {
        let lit = held.then(|| self.lit_index()).flatten();
        let most = self
            .geometry_at(width)
            .total_lines
            .saturating_sub(room.max(1));
        self.top = self.top.saturating_add_signed(by).min(most);
        let Some(at) = lit else {
            return;
        };
        let shown = self.top..self.top + room;
        let follow = {
            let geometry = self.geometry_at(width);
            let current = geometry.entries[at].revealed();
            if shown.start <= current.start && current.end <= shown.end {
                return;
            }
            if current.start < shown.start {
                let below = geometry
                    .entries
                    .partition_point(|it| it.revealed_start < shown.start);
                below.min(geometry.entries.len() - 1)
            } else {
                let above = geometry
                    .entries
                    .partition_point(|it| it.span.end <= shown.end);
                above.saturating_sub(1)
            }
        };
        self.light(follow);
    }

    pub fn pick(&mut self, shown: usize, width: usize) -> Option<&E> {
        let line = self.top + shown;
        let at = self.geometry_at(width).entry_at(line)?;
        self.light(at);
        Some(&self.entries[at])
    }

    fn assert_invariants(&self) {
        if let Some((key, at)) = &self.at {
            assert!(*at < self.entries.len(), "the cursor is on a listed entry");
            assert_eq!(self.entries[*at].key(), *key, "the cursor keeps its entry");
        }
    }
}

fn header_lines(header: &[String], width: usize) -> Vec<Line<'static>> {
    let mute = Style::new().fg(moonlight::MUTE);
    let mut lines: Vec<Line<'static>> = header
        .iter()
        .flat_map(|said| {
            pieced(
                vec![Piece::kept(one_line(said), mute)],
                "",
                Line::raw(" ".repeat(NAME_INDENT)),
                width,
            )
        })
        .collect();
    if !lines.is_empty() {
        lines.push(Line::default());
    }
    lines
}

fn empty_lines(empty: &str, width: usize) -> Vec<Line<'static>> {
    let style = Style::new().fg(moonlight::MUTE);
    pieced(
        vec![Piece::kept(empty.to_owned(), style)],
        "",
        Line::raw(" ".repeat(NAME_INDENT)),
        width,
    )
}

pub(crate) fn one_line(said: &str) -> String {
    let spaced: String = said
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    spaced.trim().to_owned()
}

fn detail_lines(detail: &str, width: usize) -> Vec<Line<'static>> {
    let detail = one_line(detail);
    if detail.is_empty() {
        return Vec::new();
    }
    let mute = Style::new().fg(moonlight::MUTE);
    pieced(
        vec![Piece::kept(detail, mute)],
        DOT,
        Line::raw(" ".repeat(DETAIL_INDENT)),
        width,
    )
}

fn heading(name: &str, count: usize, width: usize) -> Vec<Line<'static>> {
    let style = Style::new()
        .fg(moonlight::MUTE)
        .add_modifier(Modifier::BOLD);
    let counted = format!(" {count}");
    let pieces = vec![
        Piece::kept(name.to_owned(), style),
        Piece::shed(counted, Style::new().fg(moonlight::MUTE)),
    ];
    pieced(pieces, "", Line::raw(" ".repeat(NAME_INDENT)), width)
}

#[derive(Clone)]
pub(crate) struct Piece {
    text: String,
    style: Style,
    kept: bool,
}

impl Piece {
    pub(crate) fn kept(text: String, style: Style) -> Piece {
        Piece {
            text,
            style,
            kept: true,
        }
    }

    pub(crate) fn shed(text: String, style: Style) -> Piece {
        Piece {
            text,
            style,
            kept: false,
        }
    }
}

pub(crate) fn pieced(
    mut pieces: Vec<Piece>,
    between: &str,
    indent: Line<'static>,
    width: usize,
) -> Vec<Line<'static>> {
    let lead = indent.width();
    let total = |pieces: &[Piece]| -> usize {
        let texts: usize = pieces.iter().map(|piece| cells(&piece.text)).sum();
        lead + texts + cells(between) * pieces.len().saturating_sub(1)
    };
    while total(&pieces) > width {
        let Some(shed) = pieces.iter().rposition(|piece| !piece.kept) else {
            break;
        };
        pieces.remove(shed);
    }
    if total(&pieces) <= width {
        let mut spans = indent.spans;
        for (at, piece) in pieces.into_iter().enumerate() {
            if at > 0 && !between.is_empty() {
                spans.push(Span::styled(
                    between.to_owned(),
                    Style::new().fg(moonlight::MUTE),
                ));
            }
            spans.push(Span::styled(piece.text, piece.style));
        }
        return vec![Line::from(spans)];
    }
    let mut lines = Vec::new();
    for piece in pieces {
        for part in wrapped(&piece.text, width.saturating_sub(lead)) {
            let mut line = if lines.is_empty() {
                indent.clone()
            } else {
                Line::raw(" ".repeat(lead))
            };
            line.push_span(Span::styled(part, piece.style));
            lines.push(line);
        }
    }
    lines
}

pub(crate) fn wrapped(text: &str, room: usize) -> Vec<String> {
    let room = room.max(1);
    let mut lines = vec![String::new()];
    let mut taken = 0;
    for word in text.split(' ').filter(|word| !word.is_empty()) {
        let width = cells(word);
        let gap = usize::from(taken > 0);
        if taken + gap + width <= room {
            let line = lines.last_mut().expect("wrapped text keeps a line");
            if gap > 0 {
                line.push(' ');
            }
            line.push_str(word);
            taken += gap + width;
            continue;
        }
        if taken > 0 {
            lines.push(String::new());
            taken = 0;
        }
        for grapheme in word.graphemes(true) {
            let width = cells(grapheme);
            if taken + width > room && taken > 0 {
                lines.push(String::new());
                taken = 0;
            }
            lines
                .last_mut()
                .expect("wrapped text keeps a line")
                .push_str(grapheme);
            taken += width;
        }
    }
    lines
}

pub(crate) fn named_lines(
    glyph: &Span<'static>,
    name: &str,
    style: Style,
    width: usize,
) -> Vec<Line<'static>> {
    let lead = NAME_INDENT + cells(&glyph.content);
    let room = width.saturating_sub(lead);
    wrapped(name, room)
        .into_iter()
        .enumerate()
        .map(|(at, part)| {
            let first = if at == 0 {
                vec![Span::raw(" ".repeat(NAME_INDENT)), glyph.clone()]
            } else {
                vec![Span::raw(" ".repeat(lead))]
            };
            let mut spans = first;
            spans.push(Span::styled(part, style));
            Line::from(spans)
        })
        .collect()
}

pub enum OrchestratorView {
    Found {
        key: ViewKey,
        status: AgentStatus,
        dotted: bool,
    },
    Sleeping(Rest),
    Unfound,
}

pub struct OrchestratorEntry {
    pub on: Machine,
    pub worktree: WorktreePlace,
    pub view: ViewId,
    pub terminal: OrchestratorView,
    pub orchestrator: OrchestratorTerminal,
    pub flows: usize,
}

impl OrchestratorEntry {
    pub fn place(&self) -> Option<Place> {
        match self.terminal {
            OrchestratorView::Found { key, .. } => {
                Some(Place::View(ViewPlace::of(&self.worktree, key)))
            }
            OrchestratorView::Sleeping(_) => Some(Place::Sleeping(SleepingPlace {
                worktree: self.worktree.clone(),
                view: self.view,
            })),
            OrchestratorView::Unfound => None,
        }
    }

    pub fn is_ended(&self) -> bool {
        self.orchestrator.is_ended() && !matches!(self.terminal, OrchestratorView::Sleeping(_))
    }

    pub fn mark(&self) -> LiveMark {
        if self.is_ended() {
            return LiveMark::Ended;
        }
        match &self.terminal {
            OrchestratorView::Found { status, .. } => LiveMark::of_status(status),
            OrchestratorView::Sleeping(Rest::Asleep) => LiveMark::Sleeping,
            OrchestratorView::Sleeping(Rest::Waking) => LiveMark::Busy,
            OrchestratorView::Unfound => LiveMark::Unreported,
        }
    }
}

impl Entry for OrchestratorEntry {
    const LIMIT: usize = (1 + luned::HOSTS_MAX) * PROJECTS_MAX;

    type Key = (Machine, ViewId);
    type Group = ();

    fn key(&self) -> Self::Key {
        (self.on.clone(), self.view)
    }

    fn group(&self) {}

    fn heading((): &()) -> Option<String> {
        None
    }

    fn lines(&self, width: usize, wall: SystemTime) -> Vec<Line<'static>> {
        let project = self.worktree.project.listed().name();
        let mut name = match self.orchestrator.role {
            Role::MainOrchestrator => format!("Main · {project}"),
            Role::ProjectOrchestrator => project.to_string(),
        };
        if let Machine::Remote(host) = &self.on {
            name.push_str(DOT);
            name.push_str(host.as_str());
        }
        if matches!(self.terminal, OrchestratorView::Found { dotted: true, .. }) {
            name.push_str(" •");
        }
        let mark = self.mark();
        let (_, style) = mark.glyph(SpinnerFrame::REST);
        let status = match &self.terminal {
            _ if self.is_ended() => sidebar::ENDED.to_owned(),
            OrchestratorView::Found { status, .. } => match status {
                AgentStatus::Working => "working".to_owned(),
                AgentStatus::Blocked { .. } => "waits on you".to_owned(),
                AgentStatus::Other(word) => Title::from_raw_bytes(word.as_bytes())
                    .map_or_else(|| "unreported".to_owned(), String::from),
                status => sidebar::status_label(status).to_owned(),
            },
            OrchestratorView::Sleeping(Rest::Asleep) => "sleeping".to_owned(),
            OrchestratorView::Sleeping(Rest::Waking) => "waking".to_owned(),
            OrchestratorView::Unfound => "unreported".to_owned(),
        };
        let icon = Span::styled(format!("{} ", icons::ORCHESTRATOR), style);
        let mut lines = named_lines(&icon, &name, Style::new().fg(moonlight::TEXT), width);
        let mute = Style::new().fg(moonlight::MUTE);
        let last_pass = self.orchestrator.status.and_then(|status| status.last_pass);
        let missing = if self.orchestrator.status.is_some() {
            "no pass yet"
        } else {
            "last pass unknown"
        };
        let flows = match self.flows {
            1 => "1 flow".to_owned(),
            n => format!("{n} flows"),
        };
        if let [title] = lines.as_slice() {
            let timestamp = last_pass.map_or_else(
                || missing.to_owned(),
                |at| {
                    let utc = match at.duration_since(SystemTime::UNIX_EPOCH) {
                        Ok(since) => luned::log::utc_clock_secs(since.as_secs()),
                        Err(_) => prost_types::Timestamp::from(at).to_string(),
                    };
                    format!("last pass {utc}")
                },
            );
            let mut row = title.clone();
            for span in [
                Span::styled(status.clone(), style),
                Span::styled(flows.clone(), mute),
                Span::styled(timestamp, mute),
            ] {
                row.push_span(Span::styled(DOT, mute));
                row.push_span(span);
            }
            if row.width() <= width {
                return vec![row];
            }
        }
        lines.extend(pieced(
            vec![Piece::kept(status, style), Piece::kept(flows, mute)],
            DOT,
            Line::raw(" ".repeat(DETAIL_INDENT)),
            width,
        ));
        if let Some(at) = last_pass {
            let age = sidebar::age(at, wall);
            let indent = DETAIL_INDENT.min(width.saturating_sub(age.len()));
            let room = width - indent;
            let label = ["last pass ", "pass "]
                .into_iter()
                .find(|label| label.len() + age.len() <= room)
                .unwrap_or("");
            lines.push(Line::from(vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(format!("{label}{}", sidebar::cut(&age, room)), mute),
            ]));
        } else {
            lines.extend(pieced(
                vec![Piece::kept(missing.to_owned(), mute)],
                "",
                Line::raw(" ".repeat(DETAIL_INDENT)),
                width,
            ));
        }
        lines
    }

    fn age_at(&self, lines: Range<usize>) -> Option<(usize, SystemTime)> {
        let since = self.orchestrator.status?.last_pass?;
        (lines.len() > 1).then(|| (lines.end - 1, since))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FlowGroup {
    NeedsYou,
    Running,
    Landing,
    Waiting,
    Queued,
    Paused,
    Overnight,
    Done,
}

impl FlowGroup {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            FlowGroup::NeedsYou => "Needs you",
            FlowGroup::Running => "Running",
            FlowGroup::Landing => "Landing",
            FlowGroup::Waiting => "Waiting",
            FlowGroup::Queued => "Up next",
            FlowGroup::Paused => "Paused",
            FlowGroup::Overnight => "Overnight queue",
            FlowGroup::Done => "Done today",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowSection {
    group: FlowGroup,
    order_of: Option<String>,
}

impl FlowSection {
    fn shared(group: FlowGroup) -> FlowSection {
        assert_ne!(group, FlowGroup::Queued, "each machine orders its own");
        FlowSection {
            group,
            order_of: None,
        }
    }

    fn title(&self) -> String {
        let name = self.group.name();
        match &self.order_of {
            Some(machine) => format!("{name} on {machine}"),
            None => name.to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LandHoldEdit {
    NothingToLand,
    Fixed,
    Free,
    HeldByHand,
}

impl LandHoldEdit {
    #[must_use]
    pub fn of(flow: &FlowRow) -> LandHoldEdit {
        if !sidebar::lands(flow) {
            LandHoldEdit::NothingToLand
        } else if !flow.land_hold_editable {
            LandHoldEdit::Fixed
        } else if flow.has_land_hold() && flow.land_after.is_none() {
            LandHoldEdit::HeldByHand
        } else {
            LandHoldEdit::Free
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowEntry {
    pub harness: Option<Harness>,
    pub harness_next: Option<FlowHarness>,
    pub on: Machine,
    pub machine: Option<String>,
    pub at: WorktreePlace,
    pub go: Place,
    pub project: String,
    pub name: String,
    pub title: Option<FlowTitle>,
    pub step: String,
    pub stage: String,
    pub badge: String,
    pub detail: Option<String>,
    pub limit_resets_at: Option<SystemTime>,
    pub status: FlowStatus,
    pub landing: bool,
    pub since: Option<SystemTime>,
    pub up_next: Option<NonZeroU32>,
    pub order_of: Option<String>,
    pub start_after: Option<DependencySummary>,
    pub land_after: Option<DependencySummary>,
    pub waited_on_by: usize,
    pub label: Option<FlowLabel>,
    pub land_hold: LandHoldEdit,
    pub folder: Dir,
    pub stage_kind: Option<FlowStageKind>,
    pub reviews: bool,
    pub place: Option<FlowPlace>,
    pub pull_request: Option<PullPage>,
    pub verdict: String,
    pub notes: Vec<String>,
}

impl FlowEntry {
    #[must_use]
    pub fn waits(&self) -> bool {
        self.status.needs_you()
    }

    #[must_use]
    pub fn done_long_ago(&self, wall: SystemTime) -> bool {
        self.standing() == FlowGroup::Done
            && self.since.is_some_and(|since| {
                wall.duration_since(since)
                    .is_ok_and(|done_for| done_for > DONE_FOR)
            })
    }

    pub(crate) fn headline(&self) -> &str {
        self.title.as_ref().map_or(&self.name, FlowTitle::as_str)
    }

    pub(crate) fn told(&self) -> String {
        if self.badge.starts_with(&self.step) {
            self.badge.clone()
        } else {
            format!("{} {}{DOT}{}", self.step, self.stage, self.badge)
        }
    }

    pub(crate) fn doing(&self) -> String {
        if self.verdict.starts_with(&self.step) {
            self.verdict.clone()
        } else {
            format!("{} {}{DOT}{}", self.step, self.stage, self.verdict)
        }
    }

    #[must_use]
    pub fn waits_on(&self, other: WorktreeId) -> bool {
        [&self.start_after, &self.land_after]
            .into_iter()
            .flatten()
            .any(|after| after.worktree == Some(other))
    }

    #[must_use]
    pub fn standing(&self) -> FlowGroup {
        let group = match self.status {
            FlowStatus::Paused { .. } if self.status.needs_you() => FlowGroup::NeedsYou,
            FlowStatus::Paused { .. } if self.status.waits_for_limit() => FlowGroup::Waiting,
            FlowStatus::Paused { .. }
            | FlowStatus::Held {
                notice_dismissed: true,
            } => FlowGroup::Paused,
            FlowStatus::WaitingInteractive
            | FlowStatus::Held {
                notice_dismissed: false,
            }
            | FlowStatus::ConfirmMerge => FlowGroup::NeedsYou,
            FlowStatus::Merged | FlowStatus::PrOpen | FlowStatus::Reviewed => FlowGroup::Done,
            FlowStatus::Queued => FlowGroup::Queued,
            FlowStatus::Running | FlowStatus::StoppingForTakeOver if self.landing => {
                FlowGroup::Landing
            }
            FlowStatus::Running | FlowStatus::StoppingForTakeOver => FlowGroup::Running,
        };
        assert_eq!(group == FlowGroup::NeedsYou, self.waits());
        group
    }

    fn told_indent(&self, name: Style) -> Line<'static> {
        let mut indent = Line::raw(" ");
        if let Some(harness) = self.harness {
            indent.push_span(Span::styled(icons::harness(harness), name));
        }
        indent.extend(sidebar::harness_next_spans(self.harness_next));
        let gap = DETAIL_INDENT.saturating_sub(indent.width()).max(1);
        indent.push_span(Span::raw(" ".repeat(gap)));
        assert!(indent.width() >= DETAIL_INDENT);
        indent
    }

    fn waited_on_lines(&self, width: usize) -> Vec<Line<'static>> {
        match self.waited_on_by {
            0 => Vec::new(),
            1 => detail_lines("1 flow waits on this", width),
            count => detail_lines(&format!("{count} flows wait on this"), width),
        }
    }

    fn numbered_lines(&self, number: NonZeroU32, width: usize) -> Vec<Line<'static>> {
        assert_eq!(self.status, FlowStatus::Queued, "only a queued flow waits");
        let hue = Style::new()
            .fg(moonlight::hue(self.status.hue()))
            .add_modifier(Modifier::BOLD);
        let name = Style::new().fg(moonlight::TEXT);
        let mute = Style::new().fg(moonlight::MUTE);
        let mut lines = named_lines(
            &Span::styled(format!("{number} "), hue),
            self.headline(),
            name,
            width,
        );
        let waits = self.detail.as_deref().map(one_line);
        let waits = waits
            .filter(|waits| !waits.is_empty())
            .unwrap_or_else(|| self.badge.clone());
        let names_project = waits.contains(&self.project);
        let mut pieces = vec![Piece::kept(waits, mute)];
        if let Some(after) = &self.land_after {
            pieces.push(Piece::kept(format!("lands after {}", after.target), mute));
        }
        if !names_project {
            pieces.push(Piece::shed(self.project.clone(), mute));
        }
        lines.extend(pieced(pieces, DOT, self.told_indent(name), width));
        lines.extend(self.waited_on_lines(width));
        lines
    }
}

impl Entry for FlowEntry {
    type Key = (Machine, WorktreeId);
    type Group = FlowSection;

    fn key(&self) -> (Machine, WorktreeId) {
        (self.on.clone(), self.at.worktree)
    }

    fn group(&self) -> FlowSection {
        let group = self.standing();
        FlowSection {
            group,
            order_of: self.order_of.clone().filter(|_| group == FlowGroup::Queued),
        }
    }

    fn heading(group: &FlowSection) -> Option<String> {
        Some(group.title())
    }

    fn lines(&self, width: usize, wall: SystemTime) -> Vec<Line<'static>> {
        if let Some(number) = self.up_next {
            return self.numbered_lines(number, width);
        }
        let (glyph, bold) = indicators::flow_status_glyph(self.status.kind());
        let weight = if bold && self.waits() {
            Modifier::BOLD
        } else {
            Modifier::empty()
        };
        let hue = Style::new()
            .fg(moonlight::hue(self.status.hue()))
            .add_modifier(weight);
        let name = Style::new().fg(moonlight::TEXT);
        let mut lines = named_lines(
            &Span::styled(format!("{glyph} "), hue),
            self.headline(),
            name,
            width,
        );
        let mute = Style::new().fg(moonlight::MUTE);
        let mut pieces = vec![Piece::kept(self.told(), hue)];
        if let Some(since) = self.since {
            pieces.push(Piece::shed(sidebar::age(since, wall), mute));
        }
        pieces.push(Piece::shed(self.project.clone(), mute));
        if let Some(machine) = &self.machine {
            pieces.push(Piece::shed(machine.clone(), mute));
        }
        if self.headline() != self.name {
            pieces.push(Piece::shed(self.name.clone(), mute));
        }
        lines.extend(pieced(pieces, DOT, self.told_indent(name), width));
        let shows_detail = self.status.waits_for_limit()
            || matches!(
                self.status,
                FlowStatus::Queued
                    | FlowStatus::Held {
                        notice_dismissed: false,
                    }
                    | FlowStatus::Paused {
                        notice_dismissed: false,
                        ..
                    }
            );
        if shows_detail
            && let Some(detail) = crate::local_time::flow_reset_detail(
                self.status,
                self.limit_resets_at,
                self.detail.as_deref(),
                wall,
            )
        {
            lines.extend(detail_lines(&detail, width));
        }
        lines.extend(self.waited_on_lines(width));
        lines
    }

    fn age_at(&self, lines: Range<usize>) -> Option<(usize, SystemTime)> {
        let since = self.since.filter(|_| self.up_next.is_none())?;
        Some((lines.start, since))
    }

    fn relation_to(&self, lit: &FlowEntry) -> Option<Relation> {
        if self.on != lit.on || self.at.worktree == lit.at.worktree {
            return None;
        }
        if lit.waits_on(self.at.worktree) {
            return Some(Relation::AwaitedBy);
        }
        self.waits_on(lit.at.worktree).then_some(Relation::WaitsOn)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OvernightOrderState {
    Queued,
    Held(String),
    Starting,
    Left(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OvernightOrderEntry {
    pub on: Machine,
    pub repo: String,
    pub issue: GitHubIssuePage,
    pub night: String,
    pub state: OvernightOrderState,
}

impl OvernightOrderEntry {
    #[must_use]
    pub fn waits(&self) -> bool {
        matches!(self.state, OvernightOrderState::Left(_))
    }

    #[must_use]
    pub fn is_starting(&self) -> bool {
        matches!(self.state, OvernightOrderState::Starting)
    }

    fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let token = indicators::overnight_order_token(&self.state);
        let (label, detail) = match &self.state {
            OvernightOrderState::Queued => ("queued", None),
            OvernightOrderState::Held(why) => ("held", Some(why)),
            OvernightOrderState::Starting => ("starting", None),
            OvernightOrderState::Left(why) => ("needs you", Some(why)),
        };
        let style = token.style();
        let name = format!("{} #{}", self.issue.repository(), self.issue.number().get());
        let mut lines = named_lines(
            &token.glyph_span(),
            &name,
            Style::new().fg(moonlight::TEXT),
            width,
        );
        let mute = Style::new().fg(moonlight::MUTE);
        let mut pieces = vec![
            Piece::kept(label.to_owned(), style),
            Piece::shed(self.night.clone(), mute),
        ];
        if let Some(machine) = self.on.destination() {
            pieces.push(Piece::shed(machine.to_string(), mute));
        }
        lines.extend(pieced(
            pieces,
            DOT,
            Line::raw(" ".repeat(DETAIL_INDENT)),
            width,
        ));
        if let Some(why) = detail {
            lines.extend(detail_lines(why, width));
        }
        lines
    }
}

impl OvernightOrderEntry {
    fn of_api(on: &Machine, order: luned::api::OvernightOrder) -> Result<Self, String> {
        use luned::api::overnight_order::State;
        let state = order
            .state
            .ok_or_else(|| format!("{} has no known state", order.issue_url))?;
        Ok(OvernightOrderEntry {
            on: on.clone(),
            repo: order.repo,
            issue: GitHubIssuePage::parse(&order.issue_url)?,
            night: order.night,
            state: match state {
                State::Queued(()) => OvernightOrderState::Queued,
                State::Held(why) => OvernightOrderState::Held(why),
                State::Starting(()) => OvernightOrderState::Starting,
                State::Left(why) => OvernightOrderState::Left(why),
            },
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OvernightQueueView {
    pub orders: Vec<OvernightOrderEntry>,
    pub limits: Result<luned::api::OvernightQueueLimits, String>,
    pub notices: Vec<String>,
}

impl OvernightQueueView {
    pub fn of_api(
        on: &Machine,
        response: luned::api::ListOvernightQueueResponse,
    ) -> Result<Self, String> {
        use luned::api::list_overnight_queue_response::Admission;
        let admission = response
            .admission
            .ok_or("the overnight queue says no limits")?;
        Ok(OvernightQueueView {
            orders: response
                .orders
                .into_iter()
                .map(|order| OvernightOrderEntry::of_api(on, order))
                .collect::<Result<_, _>>()?,
            limits: match admission {
                Admission::Limits(limits) => Ok(limits),
                Admission::Stopped(why) => Err(why),
            },
            notices: response.notices,
        })
    }

    #[must_use]
    fn status_lines(&self, on: &Machine) -> Vec<String> {
        let mut lines = Vec::new();
        let label = on.destination().map_or_else(
            || "Overnight".to_owned(),
            |dest| format!("Overnight ({dest})"),
        );
        match &self.limits {
            Ok(limits) if !self.orders.is_empty() => lines.push(format!(
                "{label} {}–{} · {} GiB floor (+{} GiB/build) · {}% min",
                limits.from,
                limits.until,
                limits.free_gib,
                limits.per_build_gib,
                limits.min_percent
            )),
            Ok(_) => {}
            Err(why) => lines.push(format!("{label} stopped: {why}")),
        }
        let notice_prefix = on
            .destination()
            .map_or_else(|| "notice".to_owned(), |dest| format!("{dest} notice"));
        lines.extend(
            self.notices
                .iter()
                .map(|notice| format!("{notice_prefix}: {notice}")),
        );
        lines
    }
}

#[must_use]
pub fn overnight_headers(
    queues: &[(Machine, OvernightQueueView)],
    shortcuts: SingleKeyShortcuts,
) -> Vec<String> {
    let mut lines = Vec::new();
    let mut any_orders = false;
    let mut any_waits = false;
    for (on, queue) in queues {
        assert!(
            queue.orders.iter().all(|order| order.on == *on),
            "overnight orders match their queue machine"
        );
        lines.extend(queue.status_lines(on));
        if !queue.orders.is_empty() {
            any_orders = true;
        }
        if queue.orders.iter().any(OvernightOrderEntry::waits) {
            any_waits = true;
        }
    }
    if any_waits {
        assert!(any_orders);
        let clear = match shortcuts {
            SingleKeyShortcuts::Enabled | SingleKeyShortcuts::Alt => crate::menu::single_key_label(
                crate::menu::Label::char(CLEAR_LEFT_ORDERS),
                shortcuts,
            ),
            SingleKeyShortcuts::Disabled => {
                crate::menu::space_keys(crate::actions::Action::ClearOvernightOrders)
            }
        };
        lines.push(format!(
            "Enter open · Space menu · Del remove · {clear} clear orders that need you"
        ));
    } else if any_orders {
        lines.push("Enter open · Space menu · Del remove order".to_owned());
    }
    lines
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlowItemKey {
    Flow(Machine, WorktreeId),
    Overnight(Machine, GitHubIssuePage),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlowItem {
    Flow(Box<FlowEntry>),
    Overnight(OvernightOrderEntry),
}

impl FlowItem {
    #[must_use]
    pub fn waits(&self) -> bool {
        match self {
            FlowItem::Flow(flow) => flow.waits(),
            FlowItem::Overnight(order) => order.waits(),
        }
    }

    #[must_use]
    pub fn on(&self) -> &Machine {
        match self {
            FlowItem::Flow(flow) => &flow.on,
            FlowItem::Overnight(order) => &order.on,
        }
    }

    #[must_use]
    pub fn flow(&self) -> Option<&FlowEntry> {
        match self {
            FlowItem::Flow(flow) => Some(flow),
            FlowItem::Overnight(_) => None,
        }
    }

    #[must_use]
    pub fn overnight(&self) -> Option<&OvernightOrderEntry> {
        match self {
            FlowItem::Flow(_) => None,
            FlowItem::Overnight(order) => Some(order),
        }
    }
}

impl Entry for FlowItem {
    type Key = FlowItemKey;
    type Group = FlowSection;

    fn key(&self) -> FlowItemKey {
        match self {
            FlowItem::Flow(flow) => FlowItemKey::Flow(flow.on.clone(), flow.at.worktree),
            FlowItem::Overnight(order) => {
                FlowItemKey::Overnight(order.on.clone(), order.issue.clone())
            }
        }
    }

    fn group(&self) -> FlowSection {
        match self {
            FlowItem::Flow(flow) => flow.group(),
            FlowItem::Overnight(_) => FlowSection::shared(FlowGroup::Overnight),
        }
    }

    fn heading(group: &FlowSection) -> Option<String> {
        FlowEntry::heading(group)
    }

    fn lines(&self, width: usize, wall: SystemTime) -> Vec<Line<'static>> {
        match self {
            FlowItem::Flow(flow) => flow.lines(width, wall),
            FlowItem::Overnight(order) => order.lines(width),
        }
    }

    fn age_at(&self, lines: Range<usize>) -> Option<(usize, SystemTime)> {
        match self {
            FlowItem::Flow(flow) => flow.age_at(lines),
            FlowItem::Overnight(_) => None,
        }
    }

    fn relation_to(&self, lit: &FlowItem) -> Option<Relation> {
        self.flow()?.relation_to(lit.flow()?)
    }
}

#[must_use]
pub fn sorted_flow_items(
    flows: Vec<FlowEntry>,
    overnight: Vec<OvernightOrderEntry>,
    wall: SystemTime,
) -> Vec<FlowItem> {
    let mut items: Vec<FlowItem> = sorted_flows(flows, wall)
        .into_iter()
        .map(|flow| FlowItem::Flow(Box::new(flow)))
        .collect();
    let done_at = items
        .iter()
        .position(|item| {
            item.flow()
                .is_some_and(|flow| flow.standing() == FlowGroup::Done)
        })
        .unwrap_or(items.len());
    let overnight_items = overnight.into_iter().map(FlowItem::Overnight);
    items.splice(done_at..done_at, overnight_items);
    items.truncate(ENTRIES_MAX);
    items
}

#[must_use]
pub fn sorted_flows(mut flows: Vec<FlowEntry>, wall: SystemTime) -> Vec<FlowEntry> {
    flows.retain(|flow| !flow.done_long_ago(wall));
    flows.sort_by(|a, b| {
        a.standing()
            .cmp(&b.standing())
            .then_with(|| match (a.standing(), a.on.cmp(&b.on)) {
                (FlowGroup::Queued, machines) => machines,
                _ => std::cmp::Ordering::Equal,
            })
            .then_with(|| match (a.up_next, b.up_next) {
                (Some(a), Some(b)) => a.cmp(&b),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| match (a.since, b.since) {
                (Some(a), Some(b)) => a.cmp(&b),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| a.project.cmp(&b.project))
            .then_with(|| a.name.cmp(&b.name))
    });
    flows.truncate(ENTRIES_MAX);
    flows
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReviewGroup {
    NeedsPass,
    Findings,
    ReadyToPost,
    Posted,
    Acked,
    Hidden,
}

impl ReviewGroup {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ReviewGroup::NeedsPass => "Needs another pass",
            ReviewGroup::Findings => ReviewStage::Findings.name(),
            ReviewGroup::ReadyToPost => ReviewStage::ReadyToPost.name(),
            ReviewGroup::Posted => ReviewStage::Posted.name(),
            ReviewGroup::Acked => ReviewStage::Acked.name(),
            ReviewGroup::Hidden => "Hidden",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewWatchInfo {
    pub state: WatchedReviewRowState,
    pub hidden: bool,
}

impl ReviewWatchInfo {
    #[must_use]
    pub fn ready_step(&self) -> Option<CycleStepReady> {
        match &self.state {
            WatchedReviewRowState::Ready { step, .. } => Some(*step),
            WatchedReviewRowState::Quiet
            | WatchedReviewRowState::Debouncing
            | WatchedReviewRowState::Running => None,
        }
    }
}

#[must_use]
pub fn review_headers(
    hidden_count: usize,
    show_hidden: bool,
    shortcuts: SingleKeyShortcuts,
) -> Vec<String> {
    if hidden_count == 0 && !show_hidden {
        return Vec::new();
    }
    let toggle = match shortcuts {
        SingleKeyShortcuts::Enabled | SingleKeyShortcuts::Alt => crate::menu::single_key_label(
            crate::menu::Label::char(TOGGLE_HIDDEN_REVIEWS),
            shortcuts,
        ),
        SingleKeyShortcuts::Disabled => {
            crate::menu::space_keys(crate::actions::Action::ToggleHiddenReviews)
        }
    };
    let line = if show_hidden {
        if hidden_count == 0 {
            format!("showing hidden (none) · {toggle} hide hidden")
        } else {
            format!("showing {hidden_count} hidden · {toggle} hide hidden")
        }
    } else {
        format!("{hidden_count} hidden · {toggle} show hidden")
    };
    vec![line]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewEntry {
    pub saved: Arc<SavedReview>,
    pub worktree: Option<(Machine, WorktreeId)>,
    pub watch: Option<ReviewWatchInfo>,
}

impl ReviewEntry {
    #[must_use]
    pub fn is_hidden(&self) -> bool {
        self.watch.as_ref().is_some_and(|watch| watch.hidden)
    }

    #[must_use]
    pub fn ready_step(&self) -> Option<CycleStepReady> {
        self.watch
            .as_ref()
            .filter(|watch| !watch.hidden)
            .and_then(ReviewWatchInfo::ready_step)
    }

    #[must_use]
    pub fn waits(&self) -> bool {
        if self.is_hidden() {
            return false;
        }
        self.ready_step().is_some() || self.saved.stage.needs_you()
    }

    fn named(&self) -> String {
        let pr = &self.saved.pr;
        format!("{} #{}", pr.repository(), pr.number().get())
    }
}

impl Entry for ReviewEntry {
    type Key = String;
    type Group = ReviewGroup;

    fn key(&self) -> String {
        self.saved.pr.url().to_owned()
    }

    fn group(&self) -> ReviewGroup {
        if self.is_hidden() {
            return ReviewGroup::Hidden;
        }
        if self.ready_step().is_some() {
            return ReviewGroup::NeedsPass;
        }
        match self.saved.stage {
            ReviewStage::Findings => ReviewGroup::Findings,
            ReviewStage::ReadyToPost => ReviewGroup::ReadyToPost,
            ReviewStage::Posted => ReviewGroup::Posted,
            ReviewStage::Acked => ReviewGroup::Acked,
        }
    }

    fn heading(group: &ReviewGroup) -> Option<String> {
        Some(group.name().to_owned())
    }

    fn lines(&self, width: usize, wall: SystemTime) -> Vec<Line<'static>> {
        let group = self.group();
        let token = indicators::review_group_token(group);
        let name_style = match group {
            ReviewGroup::NeedsPass => Style::new()
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
            ReviewGroup::Hidden => Style::new().fg(moonlight::MUTE),
            ReviewGroup::Findings
            | ReviewGroup::ReadyToPost
            | ReviewGroup::Posted
            | ReviewGroup::Acked => Style::new().fg(moonlight::TEXT),
        };
        let glyph = token.glyph_span();
        let mut lines = named_lines(&glyph, &self.named(), name_style, width);
        let mute = Style::new().fg(moonlight::MUTE);
        let counts = self.saved.counts;
        let found = match counts.total {
            1 => "1 finding".to_owned(),
            total => format!("{total} findings"),
        };
        let mut pieces = Vec::new();
        if let Some(step) = self.ready_step() {
            assert_eq!(group, ReviewGroup::NeedsPass);
            pieces.push(Piece::kept(step.sidebar_badge(), token.style()));
            pieces.push(Piece::shed(found, mute));
        } else if self.is_hidden() {
            pieces.push(Piece::kept("hidden".to_owned(), mute));
            pieces.push(Piece::shed(found, mute));
        } else {
            pieces.push(Piece::kept(found, mute));
            if matches!(
                self.watch.as_ref().map(|watch| &watch.state),
                Some(WatchedReviewRowState::Debouncing | WatchedReviewRowState::Running)
            ) {
                pieces.push(Piece::shed("updating".to_owned(), mute));
            }
        }
        if counts.posted > 0 {
            pieces.push(Piece::shed(format!("{} posted", counts.posted), mute));
        }
        if counts.fixed > 0 {
            pieces.push(Piece::shed(format!("{} fixed", counts.fixed), mute));
        }
        pieces.push(Piece::shed(sidebar::age(self.saved.modified, wall), mute));
        if self.saved.mode == ReviewMode::OwnPr {
            pieces.push(Piece::shed("own PR".to_owned(), mute));
        }
        lines.extend(pieced(
            pieces,
            DOT,
            Line::raw(" ".repeat(DETAIL_INDENT)),
            width,
        ));
        lines
    }

    fn age_at(&self, lines: Range<usize>) -> Option<(usize, SystemTime)> {
        Some((lines.start, self.saved.modified))
    }
}

#[must_use]
pub fn sorted_reviews(saved: Vec<SavedReview>) -> Vec<Arc<SavedReview>> {
    let mut entries: Vec<SavedReview> = Vec::with_capacity(saved.len());
    for saved in saved {
        let newer = entries.iter_mut().find(|it| it.pr == saved.pr);
        match newer {
            Some(kept) if kept.modified >= saved.modified => {}
            Some(kept) => *kept = saved,
            None => entries.push(saved),
        }
    }
    entries.sort_by(|a, b| {
        a.stage
            .cmp(&b.stage)
            .then_with(|| b.modified.cmp(&a.modified))
            .then_with(|| a.pr.url().cmp(b.pr.url()))
    });
    entries.truncate(ENTRIES_MAX);
    entries.into_iter().map(Arc::new).collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use lune_domain::flows::{GitOid, PauseReason};
    use lune_protocol::github::GitHubPullPage;
    use luned::flows::review_store::SavedReviewCounts;

    use super::*;

    fn flow(worktree: u64, name: &str, status: FlowStatus, since: u64) -> FlowEntry {
        let at = WorktreePlace {
            project: sidebar::ProjectRow::new("lune", 1),
            worktree: WorktreeId::of(worktree).unwrap(),
        };
        FlowEntry {
            harness: Some(Harness::Pi),
            harness_next: None,
            on: Machine::Local,
            machine: None,
            go: Place::Worktree(at.clone()),
            at,
            project: "lune".to_owned(),
            name: name.to_owned(),
            title: None,
            step: "2/3".to_owned(),
            stage: "review".to_owned(),
            badge: "2/3 review".to_owned(),
            detail: None,
            limit_resets_at: None,
            status,
            landing: false,
            since: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(since)),
            up_next: None,
            order_of: None,
            start_after: None,
            land_after: None,
            waited_on_by: 0,
            folder: Dir::parse(&format!("/w/{name}")).unwrap(),
            stage_kind: None,
            reviews: false,
            place: None,
            label: None,
            land_hold: LandHoldEdit::Free,
            pull_request: None,
            verdict: "2/3 review".to_owned(),
            notes: Vec::new(),
        }
    }

    fn paused() -> FlowStatus {
        FlowStatus::Paused {
            reason: PauseReason::UserPaused,
            taken_over: false,
            notice_dismissed: false,
        }
    }

    #[test]
    fn limit_waits_and_dismissed_pauses_leave_needs_you_and_show_reset_detail() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let mut quota = flow(
            1,
            "quota-wait",
            FlowStatus::Paused {
                reason: PauseReason::AgentQuotaLimited,
                taken_over: false,
                notice_dismissed: false,
            },
            100,
        );
        quota.detail = Some("waiting for agent quota until 18:20 UTC".to_owned());
        quota.limit_resets_at = Some(wall + Duration::from_secs(3600));

        let mut github = flow(
            2,
            "github-wait",
            FlowStatus::Paused {
                reason: PauseReason::GitHubRateLimited,
                taken_over: false,
                notice_dismissed: false,
            },
            110,
        );
        github.detail = Some("waiting for GitHub's rate limit until 19:00 UTC".to_owned());

        let mut dismissed = flow(
            3,
            "dismissed-pause",
            FlowStatus::Paused {
                reason: PauseReason::StepFailed,
                taken_over: false,
                notice_dismissed: true,
            },
            120,
        );
        dismissed.detail = Some("step failed".to_owned());

        let mut actionable = flow(4, "needs-action", paused(), 130);
        actionable.detail = Some("paused by user".to_owned());

        assert_eq!(quota.standing(), FlowGroup::Waiting);
        assert!(!quota.waits());
        assert_eq!(github.standing(), FlowGroup::Waiting);
        assert!(!github.waits());
        assert_eq!(dismissed.standing(), FlowGroup::Paused);
        assert!(!dismissed.waits());
        assert_eq!(actionable.standing(), FlowGroup::NeedsYou);
        assert!(actionable.waits());

        let quota_text = text(&quota.lines(80, wall)).join("\n");
        assert!(
            quota_text.contains("waiting for agent quota until"),
            "{quota_text}"
        );
        let github_text = text(&github.lines(80, wall)).join("\n");
        assert!(
            github_text.contains("waiting for GitHub's rate limit until 19:00 UTC"),
            "{github_text}"
        );
        let actionable_text = text(&actionable.lines(80, wall)).join("\n");
        assert!(
            actionable_text.contains("paused by user"),
            "{actionable_text}"
        );
        let dismissed_text = text(&dismissed.lines(80, wall)).join("\n");
        assert!(!dismissed_text.contains("step failed"), "{dismissed_text}");
    }

    #[test]
    fn a_held_flow_waits_on_you_until_its_notice_is_dismissed() {
        let held = |notice_dismissed: bool| {
            let mut held = flow(1, "issue-9", FlowStatus::Held { notice_dismissed }, 100);
            held.badge = "held".to_owned();
            held.detail = Some("waiting for the deploy".to_owned());
            held
        };
        let shown = held(false);
        assert_eq!(shown.standing(), FlowGroup::NeedsYou);
        assert!(shown.waits());
        let lines = text(&shown.lines(80, SystemTime::UNIX_EPOCH)).join("\n");
        assert!(lines.contains("waiting for the deploy"), "{lines}");

        let dismissed = held(true);
        assert_eq!(dismissed.standing(), FlowGroup::Paused);
        assert!(!dismissed.waits());
        let lines = text(&dismissed.lines(80, SystemTime::UNIX_EPOCH)).join("\n");
        assert!(!lines.contains("waiting for the deploy"), "{lines}");
    }

    fn titled(name: &str, title: &str) -> FlowEntry {
        let mut titled = flow(1, name, FlowStatus::Running, 60);
        titled.title = Some(FlowTitle::folded(title).expect("a title that shows something"));
        titled
    }

    #[test]
    fn a_flow_leads_with_its_title_and_sheds_its_worktree_first() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_mins(42);
        let entry = titled("issue-1602", "Show what each ship flow is doing");
        let wide = text(&entry.lines(60, wall));
        assert_eq!(wide.len(), 2, "{wide:?}");
        assert!(
            wide[0].ends_with("Show what each ship flow is doing"),
            "{wide:?}"
        );
        assert!(
            wide[1].ends_with("2/3 review · 41m · lune · issue-1602"),
            "{wide:?}"
        );

        let narrow = text(&entry.lines(28, wall)).join("\n");
        assert!(narrow.contains("2/3 review · 41m · lune"), "{narrow}");
        assert!(!narrow.contains("issue-1602"), "{narrow}");
    }

    #[test]
    fn a_title_that_is_the_worktree_name_shows_once() {
        let named = titled("issue-1602", "issue-1602");
        let untitled = flow(1, "issue-1602", FlowStatus::Running, 60);
        for entry in [named, untitled] {
            let lines = text(&entry.lines(80, SystemTime::UNIX_EPOCH)).join("\n");
            assert_eq!(lines.matches("issue-1602").count(), 1, "{lines}");
        }
    }

    #[test]
    fn a_title_of_any_text_wraps_whole_within_a_narrow_row() {
        let long = "word ".repeat(200);
        let unbroken = "x".repeat(400);
        for said in [
            "Fix\u{1b}[31m the\r\n\tprompt\u{7}\u{202e}",
            "修复 会话 标题 在 窄 终端 里 的 显示 问题",
            "修复会话标题在窄终端里的显示问题",
            "Ship 🚀 the 👩‍💻 row",
            long.as_str(),
            unbroken.as_str(),
        ] {
            let entry = titled("issue-9", said);
            let title = entry.headline().to_owned();
            assert!(!title.chars().any(char::is_control), "{title:?}");
            for width in [12, 13, 20, 33, 46] {
                let lines = entry.lines(width, SystemTime::UNIX_EPOCH);
                for line in &lines {
                    assert!(line.width() <= width, "{width}: {line:?}");
                }
                let shown: String = text(&lines).concat();
                let squeezed = |text: &str| text.split_whitespace().collect::<String>();
                assert!(
                    squeezed(&shown).contains(&squeezed(&title)),
                    "{width}: {title:?} is whole in {shown:?}"
                );
            }
        }
    }

    fn up_next(worktree: u64, number: u32, title: &str, detail: &str) -> FlowEntry {
        let name = format!("issue-{worktree}");
        let mut entry = flow(worktree, &name, FlowStatus::Queued, 60);
        entry.title = Some(FlowTitle::folded(title).unwrap());
        entry.up_next = NonZeroU32::new(number);
        entry.badge = "queued".to_owned();
        entry.detail = Some(detail.to_owned());
        entry
    }

    fn after(worktree: u64, target: &str) -> DependencySummary {
        DependencySummary {
            target: target.to_owned(),
            worktree: WorktreeId::of(worktree),
            pull: None,
        }
    }

    fn issue_s_list() -> Vec<FlowEntry> {
        let mut running = titled("issue-1602", "Lead ship flow rows with what they are doing");
        running.waited_on_by = 1;
        let mut dependent = up_next(
            2,
            1,
            "Order ship flows and show what waits on what",
            "starts after #1602 lands",
        );
        dependent.start_after = Some(after(1, "#1602"));
        let full = "waits for a lune slot, 4 of 4 running";
        let mut free = up_next(4, 3, "Cache proofs between runs", "starts next in garimpo");
        free.project = "garimpo".to_owned();
        vec![
            free,
            up_next(3, 2, "Split the tests check", full),
            running,
            dependent,
        ]
    }

    fn sheet_of(flows: Vec<FlowEntry>) -> Sheet<FlowItem> {
        let mut sheet = Sheet::default();
        sheet.set(sorted_flow_items(
            flows,
            Vec::new(),
            SystemTime::UNIX_EPOCH + Duration::from_mins(42),
        ));
        sheet
    }

    fn drawn(sheet: &Sheet<FlowItem>, width: usize) -> Vec<String> {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_mins(42);
        let laid = text(&sheet.laid(width, wall, "none").lines);
        let shown = sheet.render_viewport(width, laid.len(), wall, "none");
        assert_eq!(text(&shown.lines), laid, "both ways of drawing agree");
        laid
    }

    #[test]
    fn waiting_flows_are_numbered_and_each_says_what_it_waits_for() {
        let shown = drawn(&sheet_of(issue_s_list()), 60);
        let pi = icons::harness(Harness::Pi);
        let glyph = indicators::flow_status_glyph(FlowStatus::Running.kind()).0;
        assert_eq!(
            shown,
            [
                " Running 1".to_owned(),
                format!(" {glyph} Lead ship flow rows with what they are doing"),
                format!(" {pi} 2/3 review · 41m · lune · issue-1602"),
                "   1 flow waits on this".to_owned(),
                String::new(),
                " Up next 3".to_owned(),
                "↓1 Order ship flows and show what waits on what".to_owned(),
                format!(" {pi} starts after #1602 lands · lune"),
                " 2 Split the tests check".to_owned(),
                format!(" {pi} waits for a lune slot, 4 of 4 running"),
                " 3 Cache proofs between runs".to_owned(),
                format!(" {pi} starts next in garimpo"),
            ]
        );
    }

    #[test]
    fn the_selected_flow_marks_what_it_waits_for_and_what_waits_on_it() {
        let marks = |sheet: &Sheet<FlowItem>| -> Vec<char> {
            let shown = drawn(sheet, 60);
            let firsts = shown.iter().filter_map(|line| line.chars().next());
            firsts.filter(|first| *first != ' ').collect()
        };
        let mut sheet = sheet_of(issue_s_list());
        sheet.light(0);
        assert_eq!(marks(&sheet), ['↓'], "the second flow waits on the first");
        sheet.light(1);
        assert_eq!(marks(&sheet), ['↑'], "the first flow is awaited");
        sheet.light(2);
        assert_eq!(marks(&sheet), Vec::<char>::new());

        let mut elsewhere = issue_s_list();
        for flow in &mut elsewhere {
            if flow.up_next.is_none() {
                flow.on = Machine::Remote("box".parse().unwrap());
            }
        }
        let mut sheet = sheet_of(elsewhere);
        sheet.light(0);
        assert_eq!(
            marks(&sheet),
            Vec::<char>::new(),
            "ids of another machine name other worktrees"
        );
    }

    #[test]
    fn a_narrow_list_keeps_every_title_and_reason_whole() {
        let sheet = sheet_of(issue_s_list());
        for width in [12, 16, 20, 28] {
            let shown = drawn(&sheet, width);
            assert!(shown.iter().all(|line| cells(line) <= width), "{shown:?}");
            let squeezed: String = shown.concat().split_whitespace().collect();
            for said in [
                "Up next",
                "Order ship flows and show what waits on what",
                "starts after #1602 lands",
                "waits for a lune slot, 4 of 4 running",
                "starts next in garimpo",
                "1 flow waits on this",
            ] {
                let said: String = said.split_whitespace().collect();
                assert!(squeezed.contains(&said), "{width}: {said} in {squeezed}");
            }
        }
    }

    #[test]
    fn each_machine_numbers_its_own_list_under_its_name() {
        let on = |machine: Machine, name: &str, mut entry: FlowEntry| {
            entry.machine = machine.destination().map(ToString::to_string);
            entry.on = machine;
            entry.order_of = Some(name.to_owned());
            entry
        };
        let far = || Machine::Remote("box".parse().unwrap());
        let next = "starts next in lune";
        let full = "waits for a lune slot, 1 of 1 running";
        let sheet = sheet_of(vec![
            on(far(), "box", up_next(2, 2, "Far second", full)),
            on(Machine::Local, "mac", up_next(2, 2, "Near second", full)),
            on(far(), "box", up_next(1, 1, "Far first", next)),
            on(Machine::Local, "mac", up_next(1, 1, "Near first", next)),
        ]);
        let shown = drawn(&sheet, 60);
        let titles: Vec<&str> = shown
            .iter()
            .filter(|line| line.starts_with(" U") || line.contains("Near") || line.contains("Far"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            titles,
            [
                " Up next on mac 2",
                " 1 Near first",
                " 2 Near second",
                " Up next on box 2",
                " 1 Far first",
                " 2 Far second",
            ]
        );
    }

    #[test]
    fn a_queued_flow_of_an_older_luned_shows_unnumbered_with_its_reason() {
        let mut old = flow(1, "issue-9", FlowStatus::Queued, 60);
        old.badge = "queued".to_owned();
        old.detail = Some("#1 in the queue: this machine runs 1 flow".to_owned());
        let newer = up_next(2, 1, "Numbered", "starts next in lune");
        let shown = drawn(&sheet_of(vec![old, newer]), 60);
        assert_eq!(shown[0], " Up next 2");
        assert_eq!(shown[1], " 1 Numbered");
        let glyph = indicators::flow_status_glyph(FlowStatus::Queued.kind()).0;
        assert_eq!(shown[3], format!(" {glyph} issue-9"));
        assert!(shown[4].contains("queued · 41m"), "{shown:?}");
        assert!(shown[5].contains("#1 in the queue"), "{shown:?}");
    }

    #[test]
    fn a_waiting_flow_that_also_lands_later_says_both() {
        let mut both = up_next(2, 1, "Stacked", "starts after #7 lands");
        both.start_after = Some(after(7, "#7"));
        both.land_after = Some(after(8, "#8"));
        let shown = text(&both.lines(60, SystemTime::UNIX_EPOCH)).join("\n");
        assert!(
            shown.contains("starts after #7 lands · lands after #8 · lune"),
            "{shown}"
        );
    }

    fn review(number: u64, stage: ReviewStage, modified: u64) -> SavedReview {
        SavedReview {
            pr: GitHubPullPage::parse(&format!("https://github.com/o/r/pull/{number}")).unwrap(),
            head_sha: GitOid::parse("0123456789abcdef0123456789abcdef01234567").unwrap(),
            dir: Path::new("/state/reviews").to_path_buf(),
            mode: ReviewMode::OthersPr,
            summary: None,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(modified),
            counts: SavedReviewCounts {
                total: 3,
                picked: 1,
                fixed: 0,
                posted: 0,
                filed: 0,
            },
            stage,
        }
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn the_strip_names_every_section_when_it_fits_and_sheds_names_before_tabs() {
        let counts = Counts {
            work: 0,
            flows: 2,
            reviews: 0,
            orchestrators: 0,
            inbox: 3,
        };
        let wide = strip(72, Showing::Work, counts, true);
        let shown = wide.line.to_string();
        for section in Section::ALL {
            assert!(shown.contains(section.name()), "{shown}");
        }
        assert!(shown.contains("Flows 2"), "{shown}");
        assert!(shown.contains("Inbox 3"), "{shown}");
        assert_eq!(wide.tabs.len(), Section::ALL.len());

        let narrow = strip(31, Showing::Flows, counts, true);
        let shown = narrow.line.to_string();
        assert!(shown.contains("Flows 2"), "{shown}");
        assert!(!shown.contains("Work"), "{shown}");
        assert!(!shown.contains('…'), "{shown}");
        assert!(cells(&shown) <= 31, "{shown}");
        assert_eq!(narrow.tabs.len(), Section::ALL.len());

        let tiny = strip(6, Showing::Reviews, counts, false);
        let shown = tiny.line.to_string();
        assert!(cells(&shown) <= 6, "{shown}");
        assert!(
            tiny.tabs.iter().any(|(_, it)| *it == Section::Reviews),
            "the shown section's tab stays"
        );
        for pair in tiny.tabs.windows(2) {
            assert!(pair[0].0.end < pair[1].0.start, "tabs do not overlap");
        }
    }

    #[test]
    fn narrow_strip_with_six_tabs_never_overflows_or_drops_active_inbox() {
        let counts = Counts {
            work: 1,
            flows: 2,
            reviews: 3,
            orchestrators: 1,
            inbox: 12,
        };
        for width in 0..=80 {
            let laid = strip(width, Showing::Inbox, counts, true);
            let shown = laid.line.to_string();
            assert!(
                cells(&shown) <= width.max(1),
                "width={width} rendered {shown:?} ({} cells)",
                cells(&shown)
            );
            if width >= 5 {
                assert!(
                    laid.tabs.iter().any(|(_, it)| *it == Section::Inbox),
                    "width={width} kept active Inbox tab in {shown:?}"
                );
            }
            for pair in laid.tabs.windows(2) {
                assert!(pair[0].0.end < pair[1].0.start, "tabs do not overlap");
            }
        }
    }

    #[test]
    fn a_tab_spans_the_columns_it_is_drawn_in() {
        let laid = strip(72, Showing::Reviews, Counts::default(), true);
        let shown = laid.line.to_string();
        for (span, section) in &laid.tabs {
            let drawn: String = shown.chars().skip(span.start).take(span.len()).collect();
            assert!(drawn.contains(section.name()), "{drawn:?} for {section:?}");
        }
    }

    #[test]
    fn flows_group_by_what_they_wait_on_and_done_ones_leave_after_a_day() {
        let day = DONE_FOR.as_secs();
        let mut landing = flow(4, "lands", FlowStatus::Running, 50);
        landing.landing = true;
        let flows = vec![
            flow(1, "runs", FlowStatus::Running, 100),
            flow(2, "merged-long-ago", FlowStatus::Merged, 10),
            flow(3, "merged-now", FlowStatus::Merged, day + 5),
            landing,
            flow(5, "paused-late", paused(), 300),
            flow(6, "paused-early", paused(), 200),
            flow(7, "queued-late", FlowStatus::Queued, 70),
            flow(8, "queued-early", FlowStatus::Queued, 60),
        ];
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(day + 20);
        let sorted = sorted_flows(flows, wall);
        let names: Vec<&str> = sorted.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "paused-early",
                "paused-late",
                "runs",
                "lands",
                "queued-early",
                "queued-late",
                "merged-now"
            ]
        );
        let mut sheet = Sheet::default();
        sheet.set(sorted);
        let laid = sheet.laid(32, wall, "no flows");
        let shown = text(&laid.lines).join("\n");
        for heading in [
            "Needs you 2",
            "Running 1",
            "Landing 1",
            "Up next 2",
            "Done today 1",
        ] {
            assert!(shown.contains(heading), "{shown}");
        }
        assert!(shown.contains("2/3 review"), "{shown}");
        assert!(!shown.contains('…'), "{shown}");
    }

    #[test]
    fn a_long_name_wraps_whole_and_details_shed_before_the_step() {
        let mut long = flow(1, "a-worktree-with-a-very-long-name-indeed", paused(), 0);
        long.badge = "paused".to_owned();
        long.machine = Some("far-away-machine".to_owned());
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(90);
        let lines = text(&long.lines(20, wall));
        let joined: String = lines.iter().map(|line| line.trim()).collect();
        assert!(
            joined.contains("a-worktree-with-a-very-long-name-indeed"),
            "{lines:?}"
        );
        assert!(lines.iter().all(|line| cells(line) <= 20), "{lines:?}");
        assert!(!lines.iter().any(|line| line.contains('…')), "{lines:?}");
        assert!(
            lines.iter().any(|line| line.contains("2/3 review")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("far-away-machine")),
            "{lines:?}"
        );
        assert_eq!(
            wrapped("1/3 implement · step failed", 26),
            ["1/3 implement · step", "failed"],
            "a long step wraps between words"
        );
        assert_eq!(wrapped("abcdef", 4), ["abcd", "ef"]);
        let wide = text(&long.lines(80, wall)).join("\n");
        assert!(
            wide.contains("2/3 review · paused · 1m · lune · far-away-machine"),
            "{wide}"
        );
    }

    #[test]
    fn the_cursor_keeps_its_entry_as_the_list_changes() {
        let mut sheet = Sheet::default();
        sheet.set(vec![
            flow(1, "one", FlowStatus::Running, 1),
            flow(2, "two", FlowStatus::Running, 2),
            flow(3, "three", FlowStatus::Running, 3),
        ]);
        assert_eq!(sheet.lit().map(|it| it.name.as_str()), Some("one"));
        sheet.step(1);
        assert_eq!(sheet.lit().map(|it| it.name.as_str()), Some("two"));
        sheet.set(vec![
            flow(10, "zero", FlowStatus::Running, 0),
            flow(1, "one", FlowStatus::Running, 1),
            flow(2, "two", FlowStatus::Running, 2),
        ]);
        assert_eq!(sheet.lit().map(|it| it.name.as_str()), Some("two"));
        sheet.set(vec![
            flow(10, "zero", FlowStatus::Running, 0),
            flow(1, "one", FlowStatus::Running, 1),
        ]);
        assert_eq!(sheet.lit().map(|it| it.name.as_str()), Some("one"));
        sheet.end(false);
        assert_eq!(sheet.lit().map(|it| it.name.as_str()), Some("zero"));
        sheet.step(-5);
        assert_eq!(sheet.lit().map(|it| it.name.as_str()), Some("zero"));
        sheet.set(Vec::new());
        assert!(sheet.lit().is_none());
    }

    #[test]
    fn reveal_scrolls_the_lit_entry_into_room() {
        let mut sheet = Sheet::default();
        let flows = (1..=10)
            .map(|at| flow(at, &format!("flow-{at}"), FlowStatus::Running, at))
            .collect();
        sheet.set(flows);
        sheet.end(true);
        sheet.reveal(32, 6, true);
        let laid = sheet.laid(32, SystemTime::UNIX_EPOCH, "");
        let lit = &laid.entries[9];
        assert!(lit.start >= sheet.top() && lit.end <= sheet.top() + 6);
        assert_eq!(sheet.geometry_at(32).entry_at(lit.start), Some(9));
        sheet.end(false);
        sheet.reveal(32, 6, true);
        assert_eq!(sheet.top(), 0);
        sheet.scroll(100, 32, 6, false);
        assert_eq!(sheet.top(), laid.lines.len() - 6);
        sheet.reveal(32, 6, false);
        assert_eq!(
            sheet.top(),
            laid.lines.len() - 6,
            "a cursor the keys are not on stays where the wheel left it"
        );
        sheet.reveal(32, 60, false);
        assert_eq!(sheet.top(), 0, "the sheet never scrolls past its end");
    }

    #[test]
    fn a_held_wheel_moves_the_cursor_on_with_no_room_for_a_whole_entry() {
        let mut sheet = Sheet::default();
        let flows = (1..=10)
            .map(|at| flow(at, &format!("flow-{at}"), FlowStatus::Running, at))
            .collect();
        sheet.set(flows);
        sheet.reveal(32, 1, true);
        assert_eq!(sheet.lit_index(), Some(0));
        for (by, end) in [(3, 9), (-3, 0)] {
            let mut lit = sheet.lit_index();
            for _ in 0..10 {
                sheet.scroll(by, 32, 1, true);
                sheet.reveal(32, 1, true);
                let now = sheet.lit_index();
                assert!(now == Some(end) || now != lit, "each wheel step moves on");
                lit = now;
            }
            assert_eq!(lit, Some(end), "the wheel by {by} reaches the far entry");
        }
    }

    #[test]
    fn reviews_list_each_pull_request_once_grouped_by_what_is_next() {
        let saved = vec![
            review(7, ReviewStage::Posted, 50),
            review(8, ReviewStage::Findings, 40),
            review(7, ReviewStage::ReadyToPost, 60),
            review(9, ReviewStage::Acked, 70),
            review(10, ReviewStage::Findings, 80),
        ];
        let entries: Vec<_> = sorted_reviews(saved)
            .into_iter()
            .map(|saved| ReviewEntry {
                saved,
                worktree: None,
                watch: None,
            })
            .collect();
        let listed: Vec<(u64, ReviewStage)> = entries
            .iter()
            .map(|it| (u64::from(it.saved.pr.number().get().get()), it.saved.stage))
            .collect();
        assert_eq!(
            listed,
            [
                (10, ReviewStage::Findings),
                (8, ReviewStage::Findings),
                (7, ReviewStage::ReadyToPost),
                (9, ReviewStage::Acked),
            ]
        );
        assert_eq!(entries.iter().filter(|it| it.waits()).count(), 3);
        let mut sheet = Sheet::default();
        sheet.set(entries);
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(3600);
        let shown = text(&sheet.laid(32, wall, "").lines).join("\n");
        for heading in ["Findings to act on 2", "Ready to post 1", "ACKed 1"] {
            assert!(shown.contains(heading), "{shown}");
        }
        assert!(shown.contains("o/r #10"), "{shown}");
        assert!(shown.contains("3 findings"), "{shown}");
    }

    #[test]
    fn review_entries_group_needs_pass_first_and_hidden_last_and_format_headers() {
        let sha = GitOid::parse(&"a".repeat(40)).unwrap();
        let ready = ReviewEntry {
            saved: Arc::new(review(11, ReviewStage::Posted, 50)),
            worktree: None,
            watch: Some(ReviewWatchInfo {
                state: WatchedReviewRowState::Ready {
                    head_sha: sha,
                    step: CycleStepReady::reply(2, 0).unwrap(),
                },
                hidden: false,
            }),
        };
        let hidden = ReviewEntry {
            saved: Arc::new(review(12, ReviewStage::Findings, 90)),
            worktree: None,
            watch: Some(ReviewWatchInfo {
                state: WatchedReviewRowState::Quiet,
                hidden: true,
            }),
        };
        assert_eq!(ready.group(), ReviewGroup::NeedsPass);
        assert!(ready.waits());
        assert_eq!(hidden.group(), ReviewGroup::Hidden);
        assert!(!hidden.waits());
        assert!(ReviewGroup::NeedsPass < ReviewGroup::Findings);
        assert!(ReviewGroup::Acked < ReviewGroup::Hidden);

        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(3600);
        let mut sheet = Sheet::default();
        sheet.set(vec![ready, hidden]);
        let shown = text(&sheet.laid(40, wall, "").lines).join("\n");
        assert!(shown.contains("Needs another pass 1"), "{shown}");
        assert!(shown.contains("2 replies"), "{shown}");
        assert!(shown.contains("Hidden 1"), "{shown}");
        assert!(shown.contains("hidden"), "{shown}");

        assert_eq!(
            review_headers(0, false, SingleKeyShortcuts::Enabled),
            Vec::<String>::new()
        );
        assert_eq!(
            review_headers(2, false, SingleKeyShortcuts::Enabled),
            vec!["2 hidden · H show hidden"]
        );
        assert_eq!(
            review_headers(2, false, SingleKeyShortcuts::Alt),
            vec!["2 hidden · Alt H show hidden"]
        );
        assert_eq!(
            review_headers(2, false, SingleKeyShortcuts::Disabled),
            vec!["2 hidden · Space r v show hidden"]
        );
        assert_eq!(
            review_headers(1, true, SingleKeyShortcuts::Enabled),
            vec!["showing 1 hidden · H hide hidden"]
        );
    }

    #[test]
    fn the_section_kept_comes_back_and_a_bad_file_says_so() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join(FILE);
        let (mut kept, unread) = Kept::within(file.clone());
        assert_eq!((kept.showing(), unread), (Showing::Work, None));
        for showing in Showing::ALL {
            kept.keep(showing).unwrap();
            let (again, unread) = Kept::within(file.clone());
            assert_eq!((again.showing(), unread), (showing, None));
        }
        fs::write(&file, "dashboard\n").unwrap();
        let (bad, unread) = Kept::within(file);
        assert_eq!(bad.showing(), Showing::Work);
        assert!(unread.is_some_and(|why| why.contains("names no section")));
    }

    #[test]
    fn keys_switch_to_one_section_each_and_next_cycles_the_shown_ones() {
        for section in Section::ALL {
            assert_eq!(Section::keyed(section.key()), Some(section));
        }
        assert_eq!(Section::keyed('7'), None);
        assert_eq!(Showing::Work.next(), Showing::Flows);
        assert_eq!(Showing::Reviews.next(), Showing::Orchestrators);
        assert_eq!(Showing::Orchestrators.next(), Showing::Inbox);
        assert_eq!(Showing::Inbox.next(), Showing::Work);
        assert_eq!(Showing::Work.before(), Showing::Inbox);
        assert_eq!(Section::Dashboard.showing(), None);
    }

    #[test]
    fn queued_flow_entry_renders_detail_and_non_queued_omits_it() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(3600);
        let mut queued = flow(1, "queued-wt", FlowStatus::Queued, 3540);
        queued.detail = Some("#1 in the queue: machine limit reached".to_owned());
        let queued_text = text(&queued.lines(48, wall)).join("\n");
        assert!(
            queued_text.contains("#1 in the queue: machine limit reached"),
            "{queued_text}"
        );

        let mut running = flow(2, "running-wt", FlowStatus::Running, 3540);
        running.detail = Some("should not render".to_owned());
        let running_text = text(&running.lines(48, wall)).join("\n");
        assert!(
            !running_text.contains("should not render"),
            "{running_text}"
        );

        let mut blank = flow(3, "blank-wt", FlowStatus::Queued, 3540);
        blank.detail = Some("  \n\t ".to_owned());
        let blank_lines = blank.lines(48, wall);
        let mut absent = flow(4, "absent-wt", FlowStatus::Queued, 3540);
        absent.detail = None;
        assert_eq!(blank_lines.len(), absent.lines(48, wall).len());

        let mut control = flow(5, "ctrl-wt", FlowStatus::Queued, 3540);
        control.detail = Some("#1\x1b[31m\nin queue".to_owned());
        let control_text = text(&control.lines(48, wall)).join("\n");
        assert!(!control_text.contains('\x1b'), "{control_text}");
        assert!(control_text.contains("#1"), "{control_text}");
    }

    fn overnight_response() -> luned::api::ListOvernightQueueResponse {
        use luned::api::list_overnight_queue_response::Admission;
        use luned::api::overnight_order::State;
        let order = |number: u32, state| luned::api::OvernightOrder {
            repo: "/tmp/repo".to_owned(),
            issue_url: format!("https://github.com/o/r/issues/{number}"),
            night: "2026-06-01".to_owned(),
            state: Some(state),
        };
        luned::api::ListOvernightQueueResponse {
            orders: vec![
                order(11, State::Held("low\ndisk".to_owned())),
                order(12, State::Left("night ended".to_owned())),
            ],
            admission: Some(Admission::Limits(luned::api::OvernightQueueLimits {
                from: "22:00".to_owned(),
                until: "07:00".to_owned(),
                free_gib: 10,
                per_build_gib: 20,
                min_percent: 25,
            })),
            notices: vec!["brief_at\ninvalid".to_owned()],
        }
    }

    fn overnight_sheet(view: &OvernightQueueView, flows: Vec<FlowEntry>) -> Sheet<FlowItem> {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(3600);
        let mut sheet = Sheet::default();
        sheet.set_header(overnight_headers(
            &[(Machine::Local, view.clone())],
            SingleKeyShortcuts::Enabled,
        ));
        sheet.set(sorted_flow_items(flows, view.orders.clone(), wall));
        sheet
    }

    #[test]
    fn the_flows_sheet_draws_the_overnight_limits_notices_and_orders() {
        let view = OvernightQueueView::of_api(&Machine::Local, overnight_response()).unwrap();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(3600);
        let sheet = overnight_sheet(&view, vec![flow(1, "active-wt", FlowStatus::Running, 3540)]);
        let rendered = text(&sheet.render_viewport(72, 40, wall, "").lines).join("\n");
        for said in [
            "10 GiB floor (+20 GiB/build)",
            "notice: brief_at invalid",
            "Overnight queue 2",
            "o/r #11",
            "low disk",
            "o/r #12",
            "Enter open · Space menu · Del remove",
            "P clear orders that need you",
        ] {
            assert!(rendered.contains(said), "{said} in {rendered}");
        }
    }

    #[test]
    fn an_empty_overnight_queue_only_says_what_is_wrong() {
        use luned::api::list_overnight_queue_response::Admission;
        let mut response = overnight_response();
        response.orders.clear();
        response.notices.clear();
        let quiet = OvernightQueueView::of_api(&Machine::Local, response.clone()).unwrap();
        assert_eq!(
            overnight_headers(&[(Machine::Local, quiet)], SingleKeyShortcuts::Enabled),
            Vec::<String>::new()
        );

        response.admission = Some(Admission::Stopped("bad settings".to_owned()));
        let stopped = OvernightQueueView::of_api(&Machine::Local, response.clone()).unwrap();
        let sheet = overnight_sheet(&stopped, Vec::new());
        let shown = sheet.render_viewport(64, 40, SystemTime::UNIX_EPOCH, "no flow runs");
        assert_eq!(
            text(&shown.lines),
            [" Overnight stopped: bad settings", "", " no flow runs"]
        );

        response.admission = None;
        assert!(OvernightQueueView::of_api(&Machine::Local, response).is_err());
        let mut unknown = overnight_response();
        unknown.orders[0].state = None;
        assert!(OvernightQueueView::of_api(&Machine::Local, unknown).is_err());
    }

    #[test]
    fn overnight_queue_header_adapts_clear_hint_to_single_key_shortcuts_mode() {
        let view = OvernightQueueView::of_api(&Machine::Local, overnight_response()).unwrap();
        let queues = [(Machine::Local, view)];
        assert_eq!(
            overnight_headers(&queues, SingleKeyShortcuts::Enabled)
                .last()
                .map(String::as_str),
            Some("Enter open · Space menu · Del remove · P clear orders that need you")
        );
        assert_eq!(
            overnight_headers(&queues, SingleKeyShortcuts::Alt)
                .last()
                .map(String::as_str),
            Some("Enter open · Space menu · Del remove · Alt P clear orders that need you")
        );
        assert_eq!(
            overnight_headers(&queues, SingleKeyShortcuts::Disabled)
                .last()
                .map(String::as_str),
            Some("Enter open · Space menu · Del remove · Space s P clear orders that need you")
        );
    }

    #[test]
    fn a_header_scrolls_with_its_sheet_and_comes_back_with_the_first_entry() {
        let view = OvernightQueueView::of_api(&Machine::Local, overnight_response()).unwrap();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(3600);
        let mut sheet = overnight_sheet(&view, Vec::new());
        let header = sheet.geometry_at(72).header.len();
        assert_eq!(header, 4);
        assert!(sheet.pick(0, 72).is_none(), "the header picks no order");
        sheet.end(true);
        sheet.reveal(72, 8, true);
        assert!(sheet.top() > 0);
        sheet.end(false);
        sheet.reveal(72, 8, true);
        assert_eq!(sheet.top(), 0);
        for room in 1..8 {
            sheet.reveal(72, room, true);
            let shown = sheet.render_viewport(72, room, wall, "");
            let lit = shown.lit.unwrap();
            assert!(
                lit.start < shown.top + room,
                "room={room} top={}",
                shown.top
            );
            assert!(lit.end > shown.top, "room={room} top={}", shown.top);
        }
    }

    #[test]
    fn overnight_headers_label_remote_machines_and_combine_hints() {
        let local = OvernightQueueView::of_api(&Machine::Local, overnight_response()).unwrap();
        let remote_machine = Machine::Remote("box".parse().unwrap());
        let remote = OvernightQueueView::of_api(&remote_machine, overnight_response()).unwrap();
        let headers = overnight_headers(
            &[(Machine::Local, local), (remote_machine, remote)],
            SingleKeyShortcuts::Enabled,
        );
        assert!(
            headers
                .iter()
                .any(|line| line.starts_with("Overnight 22:00"))
        );
        assert!(
            headers
                .iter()
                .any(|line| line.starts_with("Overnight (box) 22:00"))
        );
        assert!(
            headers
                .iter()
                .any(|line| line == "box notice: brief_at\ninvalid")
        );
        assert_eq!(
            headers.last().map(String::as_str),
            Some("Enter open · Space menu · Del remove · P clear orders that need you")
        );
    }

    fn orchestrator(id: u64, name: &str, last_pass: Option<u64>) -> OrchestratorEntry {
        let worktree = WorktreePlace {
            project: sidebar::ProjectRow::new(name, id),
            worktree: WorktreeId::of(id).unwrap(),
        };
        OrchestratorEntry {
            on: Machine::Local,
            worktree,
            view: ViewId::of(id).unwrap(),
            terminal: OrchestratorView::Found {
                key: ViewKey::terminal(u32::try_from(id).unwrap()),
                status: AgentStatus::Working,
                dotted: id.is_multiple_of(2),
            },
            orchestrator: OrchestratorTerminal {
                role: if id == 1 {
                    Role::MainOrchestrator
                } else {
                    Role::ProjectOrchestrator
                },
                status: Some(lune_domain::rows::OrchestratorStatus {
                    pacing: false,
                    last_pass: last_pass
                        .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
                    state: None,
                }),
            },
            flows: usize::try_from(id % 5).unwrap(),
        }
    }

    fn assert_viewport_matches_laid<E: Entry>(
        sheet: &mut Sheet<E>,
        widths: &[usize],
        rooms: &[usize],
        wall: SystemTime,
        empty: &str,
    ) {
        for &width in widths {
            for &room in rooms {
                let laid = sheet.laid(width, wall, empty);
                let cold = sheet.render_viewport(width, room, wall, empty);
                let expected_lines: Vec<Line<'static>> = laid
                    .lines
                    .iter()
                    .skip(sheet.top())
                    .take(room)
                    .cloned()
                    .collect();
                let shown = sheet.top()..sheet.top() + room;
                let expected_sinces: Vec<(usize, SystemTime)> = laid
                    .sinces
                    .iter()
                    .copied()
                    .filter(|(line, _)| shown.contains(line))
                    .collect();
                let expected_lit = sheet.lit_index().map(|at| laid.entries[at].clone());
                assert_eq!(cold.lines, expected_lines, "cold width={width} room={room}");
                assert_eq!(
                    cold.sinces, expected_sinces,
                    "cold sinces width={width} room={room}"
                );
                assert_eq!(cold.lit, expected_lit, "cold lit width={width} room={room}");

                sheet.reveal(width, room, false);
                let laid = sheet.laid(width, wall, empty);
                let max_top = laid.lines.len().saturating_sub(room.max(1));
                let mut offsets = vec![0, max_top / 2, max_top];
                offsets.sort_unstable();
                offsets.dedup();
                for target in offsets {
                    let delta =
                        isize::try_from(target).unwrap() - isize::try_from(sheet.top()).unwrap();
                    sheet.scroll(delta, width, room, false);
                    let warm = sheet.render_viewport(width, room, wall, empty);
                    let expected_lines: Vec<Line<'static>> = laid
                        .lines
                        .iter()
                        .skip(sheet.top())
                        .take(room)
                        .cloned()
                        .collect();
                    let shown = sheet.top()..sheet.top() + room;
                    let expected_sinces: Vec<(usize, SystemTime)> = laid
                        .sinces
                        .iter()
                        .copied()
                        .filter(|(line, _)| shown.contains(line))
                        .collect();
                    let expected_lit = sheet.lit_index().map(|at| laid.entries[at].clone());
                    assert_eq!(
                        warm.lines,
                        expected_lines,
                        "warm width={width} room={room} top={}",
                        sheet.top()
                    );
                    assert_eq!(
                        warm.sinces,
                        expected_sinces,
                        "warm sinces width={width} room={room} top={}",
                        sheet.top()
                    );
                    assert_eq!(
                        warm.lit,
                        expected_lit,
                        "warm lit width={width} room={room} top={}",
                        sheet.top()
                    );
                }
            }
        }
    }

    #[test]
    fn render_viewport_matches_laid_across_sheets_widths_and_scroll_offsets() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(7200);

        let mut empty_flows = Sheet::<FlowEntry>::default();
        assert_viewport_matches_laid(&mut empty_flows, &[8, 24, 60], &[0, 1, 5], wall, "no flows");

        let mut queued = flow(
            4,
            "a-very-long-queued-worktree-name-that-wraps-across-lines",
            FlowStatus::Queued,
            300,
        );
        queued.detail = Some("#1 in queue waiting on capacity".to_owned());
        let mut landing = flow(3, "landing-flow-name", FlowStatus::Running, 200);
        landing.landing = true;
        let mut flows = Sheet::default();
        flows.set(sorted_flows(
            vec![
                flow(1, "paused-worktree-with-long-name", paused(), 100),
                flow(2, "running-worktree", FlowStatus::Running, 150),
                landing,
                queued,
                flow(5, "done-today", FlowStatus::Merged, 7100),
            ],
            wall,
        ));
        flows.light(2);
        assert_viewport_matches_laid(&mut flows, &[12, 22, 48], &[0, 1, 4, 12], wall, "no flows");

        let view = OvernightQueueView::of_api(&Machine::Local, overnight_response()).unwrap();
        let mut overnight = overnight_sheet(
            &view,
            vec![
                flow(1, "running-worktree", FlowStatus::Running, 150),
                flow(2, "done-today", FlowStatus::Merged, 7100),
            ],
        );
        assert_viewport_matches_laid(
            &mut overnight,
            &[12, 22, 64],
            &[0, 1, 4, 12, 40],
            wall,
            "no flows",
        );

        let mut reviews = Sheet::default();
        reviews.set(
            sorted_reviews(vec![
                review(101, ReviewStage::Findings, 6000),
                review(102, ReviewStage::Findings, 6100),
                review(103, ReviewStage::ReadyToPost, 6200),
                review(104, ReviewStage::Posted, 6300),
                review(105, ReviewStage::Acked, 6400),
            ])
            .into_iter()
            .map(|saved| ReviewEntry {
                saved,
                worktree: None,
                watch: None,
            })
            .collect(),
        );
        reviews.light(3);
        assert_viewport_matches_laid(
            &mut reviews,
            &[10, 20, 44],
            &[0, 2, 5, 16],
            wall,
            "no reviews",
        );

        let mut orchestrators = Sheet::default();
        orchestrators.set(vec![
            orchestrator(1, "alpha-workspace-with-long-name", Some(7000)),
            orchestrator(2, "beta-workspace", Some(6500)),
            orchestrator(3, "gamma-workspace", None),
            orchestrator(4, "delta-workspace", Some(7150)),
        ]);
        orchestrators.light(1);
        assert_viewport_matches_laid(
            &mut orchestrators,
            &[14, 30, 96],
            &[0, 1, 3, 10],
            wall,
            "no orchestrators",
        );
    }

    struct CountingEntry {
        id: usize,
        group: u8,
        height: usize,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Entry for CountingEntry {
        type Key = usize;
        type Group = u8;

        fn key(&self) -> usize {
            self.id
        }

        fn group(&self) -> u8 {
            self.group
        }

        fn heading(group: &u8) -> Option<String> {
            let name = match group {
                0 => "First",
                _ => "Second",
            };
            Some(name.to_owned())
        }

        fn lines(&self, _width: usize, _wall: SystemTime) -> Vec<Line<'static>> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (0..self.height)
                .map(|line| Line::raw(format!("entry-{}-{line}", self.id)))
                .collect()
        }

        fn age_at(&self, lines: Range<usize>) -> Option<(usize, SystemTime)> {
            Some((
                lines.start,
                SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(self.id).unwrap()),
            ))
        }
    }

    #[test]
    fn sheet_reuses_cached_geometry_until_entries_or_width_change() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = || calls.load(std::sync::atomic::Ordering::Relaxed);
        let make = |n: usize| -> Vec<CountingEntry> {
            (0..n)
                .map(|id| CountingEntry {
                    id,
                    group: u8::from(id >= n / 2),
                    height: 2,
                    calls: Arc::clone(&calls),
                })
                .collect()
        };

        let mut sheet = Sheet::default();
        sheet.set(make(40));
        assert_eq!(count(), 0, "set invalidates without eagerly laying out");

        sheet.reveal(32, 6, true);
        assert_eq!(count(), 40, "first reveal builds geometry once");

        sheet.reveal(32, 6, true);
        sheet.scroll(6, 32, 6, true);
        sheet.scroll(-3, 32, 6, true);
        assert!(sheet.geometry_at(32).entry_at(2).is_some());
        assert!(sheet.pick(1, 32).is_some());
        assert_eq!(
            count(),
            40,
            "reveal, scroll, entry_at, and pick reuse cached geometry with zero Entry::lines calls"
        );

        let before_viewport = count();
        let viewport = sheet.render_viewport(32, 6, sheet.day_start(), "");
        assert_eq!(viewport.lines.len(), 6);
        let formatted = count() - before_viewport;
        assert!(
            formatted <= 4,
            "render_viewport formats only visible entries, got {formatted}"
        );

        let before_resize = count();
        sheet.reveal(48, 6, true);
        assert_eq!(
            count() - before_resize,
            40,
            "changing width rebuilds geometry once"
        );

        let before_reset = count();
        sheet.set(make(12));
        assert_eq!(count(), before_reset, "set invalidates without rebuilding");
        sheet.reveal(48, 6, true);
        assert_eq!(
            count() - before_reset,
            12,
            "next reveal rebuilds geometry for updated entries"
        );
    }

    #[test]
    fn overnight_order_and_review_group_rows_match_shared_indicators_and_recolour() {
        use lune_protocol::moonlight::{ColorScheme, Contrast};
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::Color;

        let make_order = |state: OvernightOrderState| OvernightOrderEntry {
            on: Machine::Local,
            repo: "/w/lune".to_owned(),
            issue: GitHubIssuePage::parse("https://github.com/o/r/issues/42").unwrap(),
            night: "tonight".to_owned(),
            state,
        };

        let cases = [
            (
                OvernightOrderState::Queued,
                format!("{} ", indicators::FLOW_QUEUED_GLYPH),
                moonlight::MUTE,
                false,
            ),
            (
                OvernightOrderState::Held("paused".to_owned()),
                format!("{} ", indicators::FLOW_PAUSED_GLYPH),
                moonlight::YELLOW,
                false,
            ),
            (
                OvernightOrderState::Starting,
                format!("{} ", indicators::IDLE_GLYPH),
                moonlight::ACCENT,
                true,
            ),
            (
                OvernightOrderState::Left("needs input".to_owned()),
                format!("{} ", indicators::FLOW_PAUSED_GLYPH),
                moonlight::YELLOW,
                true,
            ),
        ];

        let mut all_lines = Vec::new();
        for (state, expected_glyph, expected_fg, expected_bold) in cases {
            let entry = make_order(state);
            let lines = entry.lines(60);
            let glyph = &lines[0].spans[1];
            assert_eq!(glyph.content.as_ref(), expected_glyph);
            assert_eq!(glyph.style.fg, Some(expected_fg));
            assert_eq!(
                glyph.style.add_modifier.contains(Modifier::BOLD),
                expected_bold
            );
            all_lines.push(lines[0].clone());
        }

        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(3600);
        let sha = GitOid::parse(&"a".repeat(40)).unwrap();
        let review_cases = [
            (
                ReviewEntry {
                    saved: Arc::new(review(1, ReviewStage::Posted, 10)),
                    worktree: None,
                    watch: Some(ReviewWatchInfo {
                        state: WatchedReviewRowState::Ready {
                            head_sha: sha,
                            step: CycleStepReady::reply(1, 0).unwrap(),
                        },
                        hidden: false,
                    }),
                },
                format!("{} ", indicators::WAITING_GLYPH),
                moonlight::YELLOW,
                true,
            ),
            (
                ReviewEntry {
                    saved: Arc::new(review(2, ReviewStage::Findings, 20)),
                    worktree: None,
                    watch: None,
                },
                format!("{} ", indicators::IDLE_GLYPH),
                moonlight::YELLOW,
                true,
            ),
            (
                ReviewEntry {
                    saved: Arc::new(review(3, ReviewStage::ReadyToPost, 30)),
                    worktree: None,
                    watch: None,
                },
                format!("{} ", indicators::FLOW_CONFIRM_MERGE_GLYPH),
                moonlight::ACCENT,
                true,
            ),
            (
                ReviewEntry {
                    saved: Arc::new(review(4, ReviewStage::Posted, 40)),
                    worktree: None,
                    watch: None,
                },
                format!("{} ", indicators::DONE_GLYPH),
                moonlight::GREEN,
                false,
            ),
            (
                ReviewEntry {
                    saved: Arc::new(review(5, ReviewStage::Acked, 50)),
                    worktree: None,
                    watch: None,
                },
                format!("{} ", indicators::DONE_GLYPH),
                moonlight::GREEN,
                false,
            ),
            (
                ReviewEntry {
                    saved: Arc::new(review(6, ReviewStage::Findings, 60)),
                    worktree: None,
                    watch: Some(ReviewWatchInfo {
                        state: WatchedReviewRowState::Quiet,
                        hidden: true,
                    }),
                },
                format!("{} ", indicators::ENDED_GLYPH),
                moonlight::MUTE,
                false,
            ),
        ];

        for (entry, expected_glyph, expected_fg, expected_bold) in review_cases {
            let lines = entry.lines(60, wall);
            let glyph = &lines[0].spans[1];
            assert_eq!(glyph.content.as_ref(), expected_glyph);
            assert_eq!(glyph.style.fg, Some(expected_fg));
            assert_eq!(
                glyph.style.add_modifier.contains(Modifier::BOLD),
                expected_bold
            );
            all_lines.push(lines[0].clone());
        }

        let height = u16::try_from(all_lines.len()).unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 60, height));
        for (row, line) in all_lines.iter().enumerate() {
            buffer.set_line(0, u16::try_from(row).unwrap(), line, 60);
        }

        let mut light = buffer.clone();
        moonlight::Look::Moonlight(ColorScheme::Light, Contrast::Standard).recolour(&mut light);
        for y in 0..height {
            let dark_fg = buffer.cell((1, y)).unwrap().fg;
            let light_fg = light.cell((1, y)).unwrap().fg;
            assert_ne!(light_fg, dark_fg, "light theme recolours row {y}");
        }

        let mut colourless = buffer;
        moonlight::Look::Colourless.recolour(&mut colourless);
        for y in 0..height {
            for x in 0..60 {
                let cell = colourless.cell((x, y)).unwrap();
                assert_eq!(cell.fg, Color::Reset, "colourless resets ({x}, {y}) fg");
                assert_eq!(cell.bg, Color::Reset, "colourless resets ({x}, {y}) bg");
            }
        }
    }

    #[test]
    fn rate_limited_flow_sheet_renders_across_same_day_widths_and_midnight_rollover() {
        let today_start = crate::local_time::day_start(SystemTime::now());
        let same_day_wall = today_start + Duration::from_hours(12);
        let reset_at = today_start + Duration::from_mins(14 * 60 + 30);
        let next_day_wall = today_start + Duration::from_hours(26);
        assert_eq!(crate::local_time::day_start(same_day_wall), today_start);
        assert_ne!(crate::local_time::day_start(next_day_wall), today_start);

        for reason in [
            PauseReason::AgentQuotaLimited,
            PauseReason::GitHubRateLimited,
        ] {
            let mut limited = flow(
                1,
                "fix-rate-limit",
                FlowStatus::Paused {
                    reason,
                    taken_over: false,
                    notice_dismissed: false,
                },
                100,
            );
            limited.limit_resets_at = Some(reset_at);

            let mut boundary_widths = Vec::new();
            for width in 20..=60 {
                if limited.lines(width, same_day_wall).len()
                    != limited.lines(width, next_day_wall).len()
                {
                    boundary_widths.push(width);
                }
            }
            assert!(
                !boundary_widths.is_empty(),
                "expected at least one width where omitting the weekday changes wrapping"
            );

            let mut sheet = Sheet::default();
            sheet.set(vec![limited]);

            for width in [30, 38, 54].into_iter().chain(boundary_widths) {
                sheet.reveal(width, 20, true);
                let same_day = sheet.render_viewport(width, 20, same_day_wall, "");
                let laid_same_day = sheet.laid(width, same_day_wall, "");
                assert_eq!(
                    same_day.lines, laid_same_day.lines,
                    "same-day viewport mismatch at width={width}"
                );

                let next_day = sheet.render_viewport(width, 20, next_day_wall, "");
                let laid_next_day = sheet.laid(width, next_day_wall, "");
                assert_eq!(
                    next_day.lines, laid_next_day.lines,
                    "next-day rollover viewport mismatch at width={width}"
                );
            }
        }
    }
}
