use std::num::{NonZeroU64, NonZeroUsize};
use std::ops::Range;
use std::time::{Duration, SystemTime};

use lune_domain::flows::{FlowBadgeKind, FlowLabel, ReviewSkills, StepAt};
use lune_protocol::forwards::Port;
use lune_protocol::git::Changed;
use lune_protocol::github::{IssueNumber, IssueState, NameWithOwner, Others, PullNumber};
use lune_protocol::linear::LinearIssuePage;
use lune_protocol::telemetry::{
    AgentTelemetry, ContextWindow, TelemetryText, UsageWindow, UsedPermille,
};
use luned::forwards::ForwardHealth;
use luned::hardware::Use;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr;

use crate::actions;
use crate::agents;
use crate::cadence::Cadence;
use crate::hands_free;
use crate::icons;
use crate::indicators::{self, PullRequestState};
use crate::menu;
use crate::moonlight;
use crate::notices::{Level, Notices};
use crate::pull::{Link, PageLink};
use crate::sidebar::{self, ACCENT, ERROR, LiveMark, SpinnerFrame};
use crate::spots::Spots;
use crate::subscriptions::Subscription;
use crate::update;

pub const ROWS: u16 = 1;

const MOON: &str = "☾";
const AWAY: &str = "☾ AWAY";
const ZOOM_LABEL: &str = "ZOOM";
const ZOOM_HINT_LABEL: &str = "ZOOM (Ctrl+w z)";
const OTHER_SIZE_LABEL: &str = "OTHER SIZE";
const OTHER_SIZE_CLICK_HINT_LABEL: &str = "OTHER SIZE (click or Ctrl+w =)";
const OTHER_SIZE_TYPING_HINT_LABEL: &str = "OTHER SIZE (click or type to take)";
const PILL_LEFT: &str = "\u{e0b6}";
const PILL_RIGHT: &str = "\u{e0b4}";
const NEW_DOT: &str = "•";
const SEP: &str = " › ";
const DOT_SEP: &str = " · ";
const RULE: &str = "─";

const WARN_PERMILLE: u16 = 500;
const HIGH_PERMILLE: u16 = 800;

const MIN_RULE_GAP: usize = 3;
const VIEW_LABEL_SOFT_MIN: usize = 12;
const NOTICE_RESERVE_MAX: usize = 14;
const ALERT_NOTICE_RESERVE_MAX: usize = 24;

const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 3600;
const MINUTES_PER_HOUR: u64 = 60;
const MINUTES_PER_DAY: u64 = 24 * MINUTES_PER_HOUR;
const HOURS_PER_DAY: u64 = 24;

const _: () = assert!(ROWS == 1);
const _: () = assert!(WARN_PERMILLE < HIGH_PERMILLE);
const _: () = assert!(HIGH_PERMILLE <= 1000);
const _: () = assert!(MIN_RULE_GAP >= 3);
const _: () = assert!(VIEW_LABEL_SOFT_MIN >= 4);
const _: () = assert!(NOTICE_RESERVE_MAX >= 8);
const _: () = assert!(ALERT_NOTICE_RESERVE_MAX > NOTICE_RESERVE_MAX);
const _: () = assert!(ZOOM_LABEL.len() < ZOOM_HINT_LABEL.len());
const _: () = assert!(OTHER_SIZE_LABEL.len() < OTHER_SIZE_CLICK_HINT_LABEL.len());
const _: () = assert!(OTHER_SIZE_LABEL.len() < OTHER_SIZE_TYPING_HINT_LABEL.len());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForeignSize {
    CanTake { can_type: bool },
    InTerminal,
}

impl ForeignSize {
    #[must_use]
    pub const fn can_take(self) -> bool {
        matches!(self, ForeignSize::CanTake { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BarSpot {
    Link(PageLink),
    TakeSize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CollapsedTallies {
    pub waiting: usize,
    pub unread: usize,
    pub busy: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectInfo {
    pub name: String,
    pub colour: Color,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestInfo {
    pub number: PullNumber,
    pub link: Option<Link>,
    pub state: PullRequestState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueSource {
    GitHub {
        number: IssueNumber,
        repository: Option<NameWithOwner>,
        state: IssueState,
    },
    Linear(LinearIssuePage),
}

impl IssueSource {
    #[must_use]
    pub fn link(&self) -> Option<PageLink> {
        match self {
            IssueSource::GitHub {
                number, repository, ..
            } => repository
                .as_ref()
                .map(|repository| PageLink::GitHub(Link::issue(repository.clone(), *number))),
            IssueSource::Linear(page) => Some(PageLink::Linear(page.clone())),
        }
    }

    #[must_use]
    pub fn span(&self) -> Span<'static> {
        match self {
            IssueSource::GitHub { number, state, .. } => {
                indicators::github_issue_span(*number, *state)
            }
            IssueSource::Linear(page) => indicators::linear_issue_span(page.key().to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueInfo {
    pub source: IssueSource,
    pub others: Others,
}

impl IssueInfo {
    #[must_use]
    pub fn link(&self) -> Option<PageLink> {
        self.source.link()
    }

    #[must_use]
    pub fn span(&self) -> Span<'static> {
        self.source.span()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub name: String,
    pub branch: Option<String>,
    pub git_status: String,
    pub changed: Option<Changed>,
    pub pull_request: Option<PullRequestInfo>,
    pub issue: Option<IssueInfo>,
    pub missing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewMarked {
    pub mark: LiveMark,
    pub since: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewInfo {
    pub marked: Option<ViewMarked>,
    pub icon: Option<&'static str>,
    pub label: String,
    pub harness: Option<agents::Harness>,
    pub telemetry: Option<AgentTelemetry>,
}

impl ViewInfo {
    #[must_use]
    pub fn plain(label: String) -> Self {
        Self {
            marked: None,
            icon: None,
            label,
            harness: None,
            telemetry: None,
        }
    }

    #[must_use]
    pub fn labeled(icon: Option<&'static str>, label: String) -> Self {
        Self {
            marked: None,
            icon,
            label,
            harness: None,
            telemetry: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowInfo {
    pub step: StepAt,
    pub stage_label: FlowLabel,
    pub stage_skills: Option<ReviewSkills>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Normal,
    Insert,
    Locked,
    Visual,
}

impl Mode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Locked => "LOCKED",
            Mode::Visual => "VISUAL",
        }
    }

    #[must_use]
    const fn colour(self) -> Color {
        match self {
            Mode::Normal => moonlight::BLUE,
            Mode::Insert => moonlight::GREEN,
            Mode::Locked => moonlight::PEACH,
            Mode::Visual => moonlight::MAUVE,
        }
    }

    fn pill(self) -> [Span<'static>; 3] {
        let colour = self.colour();
        let cap = Style::new().fg(colour);
        let inside = Style::new()
            .fg(moonlight::INK)
            .bg(colour)
            .add_modifier(Modifier::BOLD);
        [
            Span::styled(PILL_LEFT, cap),
            Span::styled(self.label(), inside),
            Span::styled(PILL_RIGHT, cap),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarFocus {
    Sidebar,
    View { mode: Mode, collapsed: bool },
}

impl Default for BarFocus {
    fn default() -> Self {
        Self::View {
            mode: Mode::Normal,
            collapsed: false,
        }
    }
}

impl BarFocus {
    #[must_use]
    pub const fn mode(self) -> Mode {
        match self {
            Self::Sidebar => Mode::Normal,
            Self::View { mode, .. } => mode,
        }
    }

    #[must_use]
    pub const fn sidebar_focused(self) -> bool {
        matches!(self, Self::Sidebar)
    }

    #[must_use]
    pub const fn sidebar_collapsed(self) -> bool {
        matches!(
            self,
            Self::View {
                collapsed: true,
                ..
            }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardBadge {
    pub port: Port,
    pub health: ForwardHealth,
}

impl ForwardBadge {
    #[must_use]
    pub const fn new(port: Port, health: ForwardHealth) -> Self {
        Self { port, health }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeInfo {
    level: Level,
    text: String,
    more: usize,
}

impl NoticeInfo {
    pub fn newest(notices: &Notices) -> Option<Self> {
        let mut active = notices.toasts();
        let newest = active.next()?;
        let text = newest.text().replace(char::is_control, " ");
        assert!(text.len() <= crate::notices::TEXT_MAX);
        assert!(active.len() < crate::notices::TOASTS_MAX);
        Some(Self {
            level: newest.level(),
            text,
            more: active.len(),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub focus: BarFocus,
    pub away: bool,
    pub zoomed: bool,
    pub foreign_size: Option<ForeignSize>,
    pub tallies: CollapsedTallies,
    pub machine: Option<String>,
    pub hardware: Option<Use>,
    pub forwards: Vec<ForwardBadge>,
    pub update: Option<update::Mark>,
    pub talk: Option<hands_free::Mark>,
    pub notice: Option<NoticeInfo>,
    pub project: Option<ProjectInfo>,
    pub worktree: Option<WorktreeInfo>,
    pub view: Option<ViewInfo>,
    pub taken_over_flow: Option<FlowInfo>,
    pub subscriptions: Vec<Subscription>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum FitTier {
    Full,
    NoResets,
    NoHardware,
    NoUsage,
    NoModel,
    NoBranch,
    NoGitDetails,
    NoProject,
    NoWorktree,
    NoView,
    NoContext,
    Minimal,
}

impl FitTier {
    const DETAILED: [Self; 6] = [
        Self::Full,
        Self::NoResets,
        Self::NoHardware,
        Self::NoUsage,
        Self::NoModel,
        Self::NoBranch,
    ];

    const DEGRADED: [Self; 6] = [
        Self::NoGitDetails,
        Self::NoProject,
        Self::NoWorktree,
        Self::NoView,
        Self::NoContext,
        Self::Minimal,
    ];

    const fn show_lock_hint(self) -> bool {
        (self as u8) <= (Self::NoContext as u8)
    }

    const fn show_zoom_hint(self) -> bool {
        (self as u8) <= (Self::NoContext as u8)
    }

    const fn show_size_hint(self) -> bool {
        (self as u8) <= (Self::NoContext as u8)
    }

    const fn show_tallies(self) -> bool {
        (self as u8) <= (Self::NoView as u8)
    }

    const fn show_model(self) -> bool {
        (self as u8) <= (Self::NoUsage as u8)
    }

    const fn show_effort(self) -> bool {
        (self as u8) <= (Self::NoHardware as u8)
    }

    const fn show_project(self) -> bool {
        (self as u8) <= (Self::NoGitDetails as u8)
    }

    const fn show_worktree(self) -> bool {
        (self as u8) <= (Self::NoProject as u8)
    }

    const fn show_branch(self) -> bool {
        (self as u8) <= (Self::NoModel as u8)
    }

    const fn show_git_status(self) -> bool {
        (self as u8) <= (Self::NoBranch as u8)
    }

    const fn show_changed(self) -> bool {
        (self as u8) <= (Self::NoModel as u8)
    }

    const fn show_pr(self) -> bool {
        (self as u8) <= (Self::NoBranch as u8)
    }

    const fn show_pr_marks(self) -> bool {
        (self as u8) <= (Self::NoModel as u8)
    }

    const fn show_issue(self) -> bool {
        (self as u8) <= (Self::NoBranch as u8)
    }

    const fn show_view(self) -> bool {
        (self as u8) <= (Self::NoWorktree as u8)
    }

    const fn show_flow(self) -> bool {
        (self as u8) <= (Self::NoWorktree as u8)
    }

    const fn show_flow_skill(self) -> bool {
        (self as u8) <= (Self::NoBranch as u8)
    }

    const fn show_context(self) -> bool {
        (self as u8) <= (Self::NoView as u8)
    }

    const fn show_usage(self) -> bool {
        (self as u8) <= (Self::NoHardware as u8)
    }

    const fn show_resets(self) -> bool {
        matches!(self, Self::Full)
    }

    const fn show_more_subscriptions(self) -> bool {
        (self as u8) <= (Self::NoResets as u8)
    }

    const fn show_hardware(self) -> bool {
        (self as u8) <= (Self::NoResets as u8)
    }

    const fn show_forwards(self) -> bool {
        (self as u8) <= (Self::NoProject as u8)
    }

    const fn show_update(self) -> bool {
        (self as u8) <= (Self::NoContext as u8)
    }

    const fn show_talk_word(self) -> bool {
        (self as u8) <= (Self::NoContext as u8)
    }
}

#[derive(Clone, Copy)]
enum FitPolicy {
    Tier(FitTier),
    CutLabel { tier: FitTier, room: usize },
}

impl FitPolicy {
    const fn tier(self) -> FitTier {
        match self {
            Self::Tier(tier) | Self::CutLabel { tier, .. } => tier,
        }
    }
}

const _: () = {
    assert!((FitTier::Minimal as usize) + 1 == FitTier::DETAILED.len() + FitTier::DEGRADED.len());
    let mut expected = 0u8;
    let mut index = 0;
    while index < FitTier::DETAILED.len() {
        let tier = FitTier::DETAILED[index];
        assert!(tier as u8 == expected);
        expected += 1;
        assert!(tier.show_lock_hint());
        assert!(tier.show_zoom_hint());
        assert!(tier.show_size_hint());
        assert!(tier.show_update());
        assert!(tier.show_view());
        assert!(tier.show_pr());
        assert!(tier.show_issue());
        assert!(tier.show_flow());
        assert!(tier.show_flow_skill());
        if tier.show_effort() {
            assert!(tier.show_model());
        }
        index += 1;
    }
    let mut index = 0;
    while index < FitTier::DEGRADED.len() {
        let tier = FitTier::DEGRADED[index];
        assert!(tier as u8 == expected);
        expected += 1;
        assert!(!tier.show_usage());
        assert!(!tier.show_model());
        assert!(!tier.show_effort());
        if tier.show_context() {
            assert!(tier.show_lock_hint());
        }
        if tier.show_flow_skill() {
            assert!(tier.show_flow());
        }
        if tier.show_pr_marks() {
            assert!(tier.show_pr());
        }
        if tier.show_pr() {
            assert!(tier.show_worktree());
        }
        if tier.show_issue() {
            assert!(tier.show_worktree());
        }
        index += 1;
    }
    assert!(!FitTier::NoUsage.show_usage());
    assert!(FitTier::NoUsage.show_model());
    assert!(FitTier::NoUsage.show_view());
    assert!(FitTier::NoUsage.show_worktree());
    assert!(!FitTier::NoModel.show_model());
    assert!(FitTier::NoModel.show_branch());
    assert!(FitTier::NoModel.show_changed());
    assert!(FitTier::NoModel.show_git_status());
    assert!(FitTier::NoModel.show_project());
    assert!(FitTier::NoModel.show_worktree());
    assert!(FitTier::NoModel.show_view());
    assert!(!FitTier::NoWorktree.show_worktree());
    assert!(!FitTier::NoWorktree.show_forwards());
    assert!(FitTier::NoWorktree.show_view());
    assert!(FitTier::NoWorktree.show_update());
    assert!(FitTier::NoContext.show_lock_hint());
    assert!(FitTier::NoContext.show_zoom_hint());
    assert!(FitTier::NoContext.show_size_hint());
    assert!(FitTier::NoContext.show_update());
    assert!(FitTier::NoContext.show_talk_word());
    assert!(!FitTier::NoContext.show_context());
    assert!(!FitTier::Minimal.show_lock_hint());
    assert!(!FitTier::Minimal.show_zoom_hint());
    assert!(!FitTier::Minimal.show_size_hint());
    assert!(!FitTier::Minimal.show_update());
    assert!(!FitTier::Minimal.show_talk_word());
    assert!(!FitTier::Minimal.show_issue());
    assert!(!FitTier::Minimal.show_view());
};

struct LinkSpot {
    start: usize,
    width: NonZeroUsize,
    link: PageLink,
}

impl LinkSpot {
    fn new(start: usize, width: NonZeroUsize, link: PageLink) -> Self {
        Self { start, width, link }
    }

    fn shift(self, offset: usize) -> Self {
        Self {
            start: self.start + offset,
            ..self
        }
    }

    fn end(&self) -> usize {
        self.start + self.width.get()
    }

    fn columns(&self) -> Range<usize> {
        self.start..self.end()
    }
}

#[derive(Default)]
struct WorktreeLinks {
    pull_request: Option<LinkSpot>,
    issue: Option<LinkSpot>,
}

impl WorktreeLinks {
    fn shift(self, offset: usize) -> Self {
        Self {
            pull_request: self.pull_request.map(|spot| spot.shift(offset)),
            issue: self.issue.map(|spot| spot.shift(offset)),
        }
    }
}

impl IntoIterator for WorktreeLinks {
    type Item = LinkSpot;
    type IntoIter = std::iter::Flatten<std::array::IntoIter<Option<LinkSpot>, 2>>;

    fn into_iter(self) -> Self::IntoIter {
        [self.pull_request, self.issue].into_iter().flatten()
    }
}

struct WorktreeRendered {
    spans: Vec<Span<'static>>,
    link_spots: WorktreeLinks,
}

struct ViewRendered {
    spans: Vec<Span<'static>>,
    age_since: Option<SystemTime>,
}

struct LunetaRendered {
    spans: Vec<Span<'static>>,
    take_size: Option<Range<usize>>,
}

struct Built {
    left: Vec<Span<'static>>,
    left_width: usize,
    right: Vec<Span<'static>>,
    right_width: usize,
    take_size_spot: Option<Range<usize>>,
    link_spots: WorktreeLinks,
    cadence: Cadence,
}

impl Built {
    fn notice_gap(&self) -> usize {
        if self.right_width > 0 {
            SEP.width()
        } else {
            usize::from(self.left_width > 0)
        }
    }

    fn needed_width(&self) -> usize {
        if self.left_width > 0 && self.right_width > 0 {
            self.left_width + 1 + self.right_width
        } else {
            self.left_width + self.right_width
        }
    }
}

#[cfg(test)]
pub(crate) fn mode_shown(label: &str) -> String {
    format!("{MOON} {PILL_LEFT}{label}{PILL_RIGHT}")
}

pub fn draw(
    buffer: &mut Buffer,
    area: Rect,
    snapshot: &Snapshot,
    spinner_frame: SpinnerFrame,
    wall: SystemTime,
) -> (Spots<BarSpot>, Cadence) {
    assert_eq!(
        buffer.area.intersection(area),
        area,
        "status bar paints inside the frame buffer"
    );
    if area.is_empty() {
        return (Spots::default(), Cadence::default());
    }
    buffer.set_style(area, Style::reset().fg(moonlight::TEXT));
    let width = usize::from(area.width);
    let pad = usize::from(width >= 4);
    let inner = width - 2 * pad;
    if inner == 0 {
        return (Spots::default(), Cadence::default());
    }

    let built = fit(snapshot, inner, spinner_frame, wall);
    if built.needed_width() > inner {
        let (minimal, style, clickable_take_size) =
            match (snapshot.away, snapshot.zoomed, snapshot.foreign_size) {
                (true, ..) if width >= AWAY.width() => (AWAY, luneta_style(snapshot), false),
                (true, ..) if width >= "AWAY".width() => ("AWAY", luneta_style(snapshot), false),
                (true, ..) => ("!", luneta_style(snapshot), false),
                (false, true, _) if width >= ZOOM_LABEL.width() => {
                    (ZOOM_LABEL, zoom_style(), false)
                }
                (false, false, Some(foreign)) if width >= OTHER_SIZE_LABEL.width() => {
                    (OTHER_SIZE_LABEL, foreign_size_style(), foreign.can_take())
                }
                (false, ..) => (MOON, luneta_style(snapshot), false),
            };
        assert!(
            minimal.width() <= width,
            "minimal status bar fallback fits within area width"
        );
        let pad = pad.min(width - minimal.width());
        buffer.set_stringn(
            area.x + u16::try_from(pad).unwrap_or(0),
            area.y,
            minimal,
            width - pad,
            style,
        );
        let mut spots = Spots::default();
        if clickable_take_size {
            spots.add(0, pad..(pad + minimal.width()), BarSpot::TakeSize);
        }
        return (spots.placed(area), Cadence::default());
    }

    let mut spans: Vec<Span<'static>> =
        Vec::with_capacity(built.left.len() + built.right.len() + 5);
    if pad > 0 {
        spans.push(Span::raw(" "));
    }
    spans.extend(built.left);
    let gap = inner.saturating_sub(built.left_width + built.right_width);
    if built.left_width > 0 && built.right_width > 0 {
        if gap >= MIN_RULE_GAP {
            spans.push(Span::raw(" "));
            spans.push(Span::styled(
                RULE.repeat(gap - 2),
                Style::new().fg(moonlight::RULE),
            ));
            spans.push(Span::raw(" "));
        } else if gap > 0 {
            spans.push(Span::raw(" ".repeat(gap)));
        }
    } else if built.right_width > 0 && gap > 0 {
        spans.push(Span::raw(" ".repeat(gap)));
    }
    spans.extend(built.right);
    if pad > 0 && built.right_width > 0 {
        spans.push(Span::raw(" "));
    }

    let line = Line::from(spans);
    assert!(
        line.width() <= width,
        "status bar line width {} exceeds area width {width}",
        line.width()
    );
    buffer.set_line(area.x, area.y, &line, area.width);

    let mut spots = Spots::default();
    if let Some(columns) = built.take_size_spot {
        assert!(
            columns.end + pad <= width,
            "status bar take-size spot stays within the painted row"
        );
        spots.add(
            0,
            (columns.start + pad)..(columns.end + pad),
            BarSpot::TakeSize,
        );
    }
    for spot in built.link_spots {
        let columns = spot.columns();
        assert!(
            columns.end + pad <= width,
            "status bar link spot stays within the painted row"
        );
        spots.add(
            0,
            (columns.start + pad)..(columns.end + pad),
            BarSpot::Link(spot.link),
        );
    }
    (spots.placed(area), built.cadence)
}

#[derive(Clone, Copy, Default)]
struct NoticeWidth {
    reserved: usize,
    remaining: usize,
}

const fn notice_reserve_max(level: Level) -> usize {
    match level {
        Level::Info => NOTICE_RESERVE_MAX,
        Level::Warn | Level::Error => ALERT_NOTICE_RESERVE_MAX,
    }
}

fn fit(snapshot: &Snapshot, inner: usize, spinner_frame: SpinnerFrame, wall: SystemTime) -> Built {
    let Some(notice) = &snapshot.notice else {
        return fit_segments(snapshot, inner, spinner_frame, wall, NoticeWidth::default());
    };
    let more = if notice.more > 0 {
        format!(" +{} more", notice.more)
    } else {
        String::new()
    };
    let level_width = notice.level.name().width();
    let full_width = level_width + 1 + cells(&notice.text) + more.width();
    let reserve_max = notice_reserve_max(notice.level);
    let reserved = full_width.min((inner / 2).min(reserve_max).max(level_width));
    let width = NoticeWidth {
        reserved,
        remaining: full_width - reserved,
    };
    let mut built = fit_segments(snapshot, inner, spinner_frame, wall, width);
    let room = inner.saturating_sub(built.needed_width() + built.notice_gap());
    if room >= level_width {
        let mut right = build_notice(notice, more, room);
        push_segment(&mut right, built.right);
        built.right_width = spans_width(&right);
        built.right = right;
        assert!(built.needed_width() <= inner);
    }
    built
}

fn fit_segments(
    snapshot: &Snapshot,
    inner: usize,
    spinner_frame: SpinnerFrame,
    wall: SystemTime,
    notice: NoticeWidth,
) -> Built {
    assert!(notice.reserved <= ALERT_NOTICE_RESERVE_MAX);
    let needed_width = |built: &Built| {
        let extra = if notice.reserved == 0 {
            0
        } else {
            built.notice_gap() + notice.reserved
        };
        built.needed_width() + extra
    };
    let (minimal, tiers) = FitTier::DEGRADED.split_last().expect("a minimal bar tier");
    assert_eq!(*minimal, FitTier::Minimal);
    let label_width =
        std::cell::LazyCell::new(|| snapshot.view.as_ref().map(|view| cells(&view.label)));
    let mut first_truncated = None;
    for tier in FitTier::DETAILED.into_iter().chain(tiers.iter().copied()) {
        let built = build(snapshot, FitPolicy::Tier(tier), spinner_frame, wall);
        let needed = needed_width(&built);
        if needed <= inner {
            if notice.remaining <= inner - needed {
                return built;
            }
            if !tier.show_model() {
                return first_truncated.unwrap_or(built);
            }
            first_truncated.get_or_insert(built);
            continue;
        }
        if tier < FitTier::NoBranch || !tier.show_view() {
            continue;
        }
        let overflow = needed - inner;
        if let Some(room) = label_width.and_then(|width| width.checked_sub(overflow))
            && room >= VIEW_LABEL_SOFT_MIN
        {
            let cut = FitPolicy::CutLabel { tier, room };
            let built = build(snapshot, cut, spinner_frame, wall);
            if needed_width(&built) <= inner {
                return built;
            }
        }
    }
    build(snapshot, FitPolicy::Tier(*minimal), spinner_frame, wall)
}

fn build(
    snapshot: &Snapshot,
    policy: FitPolicy,
    spinner_frame: SpinnerFrame,
    wall: SystemTime,
) -> Built {
    let mut left: Vec<Span<'static>> = Vec::new();
    let mut link_spots = WorktreeLinks::default();
    let mut cadence = Cadence::default();

    let luneta = build_luneta(snapshot, policy);
    let take_size_spot = luneta.take_size;
    push_segment(&mut left, luneta.spans);
    if let Some(columns) = &take_size_spot {
        assert!(columns.end <= spans_width(&left));
    }
    if let Some(model_effort) = build_model_effort(snapshot, policy) {
        push_segment(&mut left, model_effort);
    }
    if let Some(project) = build_project(snapshot, policy) {
        push_segment(&mut left, project);
    }
    if let Some(worktree) = build_worktree(snapshot, policy) {
        let worktree_width = spans_width(&worktree.spans);
        let base_col = spans_width(&left) + if left.is_empty() { 0 } else { SEP.width() };
        push_segment(&mut left, worktree.spans);
        let left_after = spans_width(&left);
        assert_eq!(
            base_col + worktree_width,
            left_after,
            "worktree link base column matches pushed segment offset"
        );
        link_spots = worktree.link_spots.shift(base_col);
        for spot in [&link_spots.pull_request, &link_spots.issue]
            .into_iter()
            .flatten()
        {
            assert!(spot.end() <= left_after);
        }
    }
    if let Some(view) = build_view(snapshot, policy, spinner_frame, wall) {
        if let Some(since) = view.age_since {
            cadence.age(since, wall);
        }
        push_segment(&mut left, view.spans);
    }
    if let Some(flow) = build_taken_over_flow(snapshot, policy) {
        push_segment(&mut left, flow);
    }

    let mut right: Vec<Span<'static>> = Vec::new();
    if let Some(talk) = build_talk(snapshot, policy) {
        push_segment(&mut right, talk);
    }
    if let Some(update) = build_update(snapshot, policy) {
        push_segment(&mut right, update);
    }
    if let Some(forwards) = build_forwards(snapshot, policy) {
        push_segment(&mut right, forwards);
    }
    if let Some(hardware) = build_hardware(snapshot, policy) {
        push_segment(&mut right, hardware);
    }
    if let Some(context) = build_context(snapshot, policy) {
        push_segment(&mut right, context);
    }
    for usage in build_usage(snapshot, policy, wall, &mut cadence) {
        push_segment(&mut right, usage);
    }

    let left_width = spans_width(&left);
    let right_width = spans_width(&right);
    Built {
        left,
        left_width,
        right,
        right_width,
        take_size_spot,
        link_spots,
        cadence,
    }
}

fn push_segment(target: &mut Vec<Span<'static>>, segment: Vec<Span<'static>>) {
    if segment.is_empty() {
        return;
    }
    if !target.is_empty() {
        target.push(Span::styled(SEP, Style::new().fg(moonlight::MUTE)));
    }
    target.extend(segment);
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

fn luneta_style(snapshot: &Snapshot) -> Style {
    if snapshot.away {
        Style::new().fg(ERROR).add_modifier(Modifier::BOLD)
    } else if snapshot.focus.sidebar_focused() {
        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(ACCENT)
    }
}

fn zoom_style() -> Style {
    Style::new()
        .fg(moonlight::INK)
        .bg(moonlight::YELLOW)
        .add_modifier(Modifier::BOLD)
}

fn zoom_pill(hint: bool) -> [Span<'static>; 3] {
    let cap = Style::new().fg(moonlight::YELLOW);
    let label = if hint { ZOOM_HINT_LABEL } else { ZOOM_LABEL };
    [
        Span::styled(PILL_LEFT, cap),
        Span::styled(label, zoom_style()),
        Span::styled(PILL_RIGHT, cap),
    ]
}

fn foreign_size_style() -> Style {
    Style::new()
        .fg(moonlight::INK)
        .bg(moonlight::CYAN)
        .add_modifier(Modifier::BOLD)
}

fn foreign_size_pill(foreign: ForeignSize, hint: bool) -> [Span<'static>; 3] {
    let cap = Style::new().fg(moonlight::CYAN);
    let label = match (foreign, hint) {
        (ForeignSize::CanTake { can_type: true }, true) => OTHER_SIZE_TYPING_HINT_LABEL,
        (ForeignSize::CanTake { can_type: false }, true) => OTHER_SIZE_CLICK_HINT_LABEL,
        (ForeignSize::CanTake { .. }, false) | (ForeignSize::InTerminal, _) => OTHER_SIZE_LABEL,
    };
    [
        Span::styled(PILL_LEFT, cap),
        Span::styled(label, foreign_size_style()),
        Span::styled(PILL_RIGHT, cap),
    ]
}

fn build_luneta(snapshot: &Snapshot, policy: FitPolicy) -> LunetaRendered {
    let mode = snapshot.focus.mode();
    let label = if snapshot.away { AWAY } else { MOON };
    let mut spans = vec![Span::styled(label, luneta_style(snapshot)), Span::raw(" ")];
    spans.extend(mode.pill());
    if mode == Mode::Locked && policy.tier().show_lock_hint() {
        let key = menu::Label::Key(actions::LOCK.0, actions::LOCK.1);
        spans.push(Span::styled(
            format!(" ({key})"),
            Style::new().fg(moonlight::MUTE),
        ));
    }
    if snapshot.zoomed {
        spans.push(Span::raw(" "));
        spans.extend(zoom_pill(policy.tier().show_zoom_hint()));
    }
    let mut take_size = None;
    if let Some(foreign) = snapshot.foreign_size {
        spans.push(Span::raw(" "));
        let start = spans_width(&spans);
        let pill = foreign_size_pill(foreign, policy.tier().show_size_hint());
        let width = spans_width(&pill);
        spans.extend(pill);
        if foreign.can_take() {
            take_size = Some(start..(start + width));
        }
    }
    if !policy.tier().show_tallies() || !snapshot.focus.sidebar_collapsed() {
        return LunetaRendered { spans, take_size };
    }
    let CollapsedTallies {
        waiting,
        unread,
        busy,
    } = snapshot.tallies;
    if waiting > 0 {
        let (glyph, style) = LiveMark::Waiting.glyph(SpinnerFrame::REST);
        spans.push(Span::raw(" "));
        spans.push(Span::styled(format!("{glyph}{waiting}"), style));
    }
    if unread > 0 {
        let style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        spans.push(Span::raw(" "));
        spans.push(Span::styled(format!("{NEW_DOT}{unread}"), style));
    }
    if busy > 0 {
        let (glyph, style) = LiveMark::Busy.glyph(SpinnerFrame::REST);
        spans.push(Span::raw(" "));
        spans.push(Span::styled(format!("{glyph}{busy}"), style));
    }
    LunetaRendered { spans, take_size }
}

fn build_model_effort(snapshot: &Snapshot, policy: FitPolicy) -> Option<Vec<Span<'static>>> {
    if !policy.tier().show_model() {
        return None;
    }
    let view = snapshot.view.as_ref()?;
    let telemetry = view.telemetry.as_ref()?;
    let model = telemetry.model().map(TelemetryText::as_str);
    let effort = policy
        .tier()
        .show_effort()
        .then(|| telemetry.effort().map(TelemetryText::as_str))
        .flatten();
    if model.is_none() && effort.is_none() {
        return None;
    }
    let mut spans = Vec::new();
    if let Some(harness) = view.harness {
        spans.push(Span::styled(
            icons::harness(harness),
            Style::new().fg(moonlight::CYAN),
        ));
        spans.push(Span::raw(" "));
    }
    if let Some(model) = model {
        spans.push(Span::styled(
            model.to_owned(),
            Style::new().fg(moonlight::CYAN),
        ));
    }
    if let Some(effort) = effort {
        if model.is_some() {
            spans.push(Span::styled(DOT_SEP, Style::new().fg(moonlight::MUTE)));
        }
        spans.push(Span::styled(effort.to_owned(), effort_style(effort)));
    }
    Some(spans)
}

fn effort_style(effort: &str) -> Style {
    match effort.to_ascii_lowercase().as_str() {
        "off" | "none" | "minimal" => Style::new().fg(moonlight::MUTE),
        "low" => Style::new().fg(moonlight::GREEN),
        "medium" | "med" => Style::new().fg(moonlight::YELLOW),
        "high" => Style::new().fg(moonlight::BLUE),
        "xhigh" | "max" => Style::new()
            .fg(moonlight::MAUVE)
            .add_modifier(Modifier::BOLD),
        _ => Style::new().fg(moonlight::TEXT),
    }
}

fn build_project(snapshot: &Snapshot, policy: FitPolicy) -> Option<Vec<Span<'static>>> {
    if !policy.tier().show_project() {
        return None;
    }
    let project = snapshot.project.as_ref()?;
    let mut spans = vec![
        Span::styled(icons::PROJECT, Style::new().fg(project.colour)),
        Span::raw(" "),
    ];
    if let Some(machine) = &snapshot.machine {
        let host = whole(machine);
        spans.push(Span::styled(
            format!("{host}:"),
            Style::new().fg(moonlight::MUTE),
        ));
    }
    spans.push(Span::styled(
        whole(&project.name),
        Style::new()
            .fg(moonlight::TEXT)
            .add_modifier(Modifier::BOLD),
    ));
    Some(spans)
}

fn build_worktree(snapshot: &Snapshot, policy: FitPolicy) -> Option<WorktreeRendered> {
    if !policy.tier().show_worktree() {
        return None;
    }
    let worktree = snapshot.worktree.as_ref()?;
    let mut spans = vec![
        Span::styled(icons::WORKTREE, Style::new().fg(moonlight::MUTE)),
        Span::raw(" "),
        Span::styled(whole(&worktree.name), Style::new().fg(moonlight::TEXT)),
    ];
    if policy.tier().show_branch()
        && let Some(branch) = &worktree.branch
    {
        let branch = whole(branch);
        spans.push(Span::styled(
            format!(" ({branch})"),
            Style::new().fg(moonlight::MUTE),
        ));
    }
    if worktree.missing {
        spans.push(Span::styled(" missing", Style::new().fg(ERROR)));
    }
    if policy.tier().show_git_status() && !worktree.git_status.is_empty() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            worktree.git_status.clone(),
            Style::new().fg(moonlight::PEACH),
        ));
    }
    if policy.tier().show_changed()
        && let Some(changed) = worktree.changed
    {
        push_changed(&mut spans, changed);
    }
    let mut link_spots = WorktreeLinks::default();
    if policy.tier().show_pr()
        && let Some(pr) = &worktree.pull_request
    {
        spans.push(Span::raw(" "));
        let start = spans_width(&spans);
        spans.extend(pr.state.badge(pr.number));
        let end = spans_width(&spans);
        let width =
            NonZeroUsize::new(end - start).expect("a pull request number has positive width");
        if let Some(link) = &pr.link {
            link_spots.pull_request = Some(LinkSpot::new(start, width, link.clone().into()));
        }
        if policy.tier().show_pr_marks() {
            spans.extend(pr.state.marks());
        }
    }
    if policy.tier().show_issue()
        && let Some(issue) = &worktree.issue
    {
        spans.push(Span::raw(" "));
        let start = spans_width(&spans);
        spans.push(issue.span());
        let end = spans_width(&spans);
        let width = NonZeroUsize::new(end - start).expect("an issue label has positive width");
        if let Some(link) = issue.link() {
            link_spots.issue = Some(LinkSpot::new(start, width, link));
        }
        let others = issue.others.get();
        if others > 0 {
            spans.push(Span::styled(
                format!("+{others}"),
                Style::new().fg(moonlight::MUTE),
            ));
        }
    }
    if let (Some(pr), Some(issue)) = (&link_spots.pull_request, &link_spots.issue) {
        assert!(
            pr.end() < issue.start,
            "worktree link spots are strictly ordered and separated"
        );
    }
    Some(WorktreeRendered { spans, link_spots })
}

fn push_changed(spans: &mut Vec<Span<'static>>, changed: Changed) {
    let (added, deleted) = (changed.added(), changed.deleted());
    if added > 0 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            format!("+{added}"),
            Style::new().fg(moonlight::GREEN),
        ));
    }
    if deleted > 0 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            format!("-{deleted}"),
            Style::new().fg(moonlight::RED),
        ));
    }
}

fn build_taken_over_flow(snapshot: &Snapshot, policy: FitPolicy) -> Option<Vec<Span<'static>>> {
    if !policy.tier().show_flow() {
        return None;
    }
    let flow = snapshot.taken_over_flow.as_ref()?;
    let style = Style::new()
        .fg(moonlight::hue(FlowBadgeKind::Paused.hue()))
        .add_modifier(Modifier::BOLD);
    let mut spans = Vec::with_capacity(3);
    spans.push(Span::styled(
        format!("⏸ {} {}", flow.step, flow.stage_label),
        style,
    ));
    if policy.tier().show_flow_skill()
        && let Some(skills) = flow.stage_skills.as_ref()
    {
        spans.push(Span::styled(DOT_SEP, Style::new().fg(moonlight::MUTE)));
        let text = if skills.is_single() {
            format!("skill {}", skills.primary())
        } else {
            format!("skills {}", skills.comma_separated())
        };
        spans.push(Span::styled(text, style));
    }
    Some(spans)
}

fn build_view(
    snapshot: &Snapshot,
    policy: FitPolicy,
    spinner_frame: SpinnerFrame,
    wall: SystemTime,
) -> Option<ViewRendered> {
    if !policy.tier().show_view() {
        return None;
    }
    let view = snapshot.view.as_ref()?;
    let mark = view.marked.map(|marked| marked.mark);
    let label_style = match mark {
        Some(LiveMark::Waiting) => Style::new()
            .fg(sidebar::WAITING)
            .add_modifier(Modifier::BOLD),
        Some(
            LiveMark::Idle
            | LiveMark::Sleeping
            | LiveMark::Ended
            | LiveMark::Busy
            | LiveMark::Error
            | LiveMark::Shell
            | LiveMark::Other(_)
            | LiveMark::Unreported,
        ) => Style::new().fg(moonlight::TEXT),
        None => Style::new().fg(moonlight::MUTE),
    };
    let mut spans = Vec::new();
    if let Some(mark) = mark {
        let (glyph, style) = mark.glyph(spinner_frame);
        spans.push(Span::styled(glyph, style));
    }
    if let Some(icon) = view.icon {
        if !spans.is_empty() {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(icon, label_style));
    }
    let shown = match policy {
        FitPolicy::CutLabel { room, .. } => {
            assert!(room >= VIEW_LABEL_SOFT_MIN);
            cut(&view.label, room)
        }
        FitPolicy::Tier(_) => whole(&view.label),
    };
    if !shown.is_empty() {
        if !spans.is_empty() {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(shown, label_style));
    }
    let age_since = view.marked.as_ref().and_then(|marked| marked.since);
    if let Some(since) = age_since {
        let age = sidebar::age(since, wall);
        assert!(age.width() > 0, "a formatted age has positive width");
        assert!(
            !spans.is_empty(),
            "a marked view with an age has a mark glyph before it"
        );
        spans.push(Span::raw(" "));
        spans.push(Span::styled(age, Style::new().fg(moonlight::MUTE)));
    }
    if spans.is_empty() {
        return None;
    }
    Some(ViewRendered { spans, age_since })
}

fn build_notice(notice: &NoticeInfo, more: String, room: usize) -> Vec<Span<'static>> {
    let level = notice.level.name();
    assert!(room >= level.width());
    let style = Style::new()
        .fg(notice.level.colour())
        .add_modifier(Modifier::BOLD);
    let mut spans = vec![Span::styled(level, style)];
    let available = room - level.width();
    let count_width = more.width();
    let show_count = !more.is_empty() && available >= count_width + 2;
    let body_room = available.saturating_sub(1 + if show_count { count_width } else { 0 });
    let body = cut(&notice.text, body_room);
    if !body.is_empty() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(body, Style::new().fg(moonlight::TEXT)));
    }
    if show_count {
        spans.push(Span::styled(more, Style::new().fg(moonlight::MUTE)));
    }
    assert!(spans_width(&spans) <= room);
    spans
}

fn build_talk(snapshot: &Snapshot, policy: FitPolicy) -> Option<Vec<Span<'static>>> {
    let mark = snapshot.talk?;
    let shown = if policy.tier().show_talk_word() {
        format!("{} {}", mark.icon(), mark.word())
    } else {
        mark.icon().to_owned()
    };
    Some(vec![Span::styled(
        shown,
        Style::new().fg(moonlight::ACCENT),
    )])
}

fn build_update(snapshot: &Snapshot, policy: FitPolicy) -> Option<Vec<Span<'static>>> {
    let update::Mark {
        count,
        incompatible,
    } = snapshot.update?;
    if !policy.tier().show_update() || count == 0 {
        return None;
    }
    Some(vec![indicators::update_badge_span(count, incompatible)])
}

fn build_forwards(snapshot: &Snapshot, policy: FitPolicy) -> Option<Vec<Span<'static>>> {
    if !policy.tier().show_forwards() || snapshot.forwards.is_empty() {
        return None;
    }
    let worst = snapshot
        .forwards
        .iter()
        .find(|forward| matches!(forward.health, ForwardHealth::Error(_)))
        .or_else(|| {
            snapshot
                .forwards
                .iter()
                .find(|forward| matches!(forward.health, ForwardHealth::Disconnected(_)))
        })
        .map_or(&ForwardHealth::Healthy, |forward| &forward.health);
    let glyph = indicators::forward_health_glyph(worst);
    let label = match snapshot.forwards.as_slice() {
        [only] => format!("{glyph} :{}", only.port),
        many => format!("{glyph} {}", many.len()),
    };
    let colour = match worst {
        ForwardHealth::Error(_) => ERROR,
        ForwardHealth::Disconnected(_) => sidebar::WAITING,
        ForwardHealth::Healthy => ACCENT,
    };
    Some(vec![Span::styled(
        label,
        Style::new().fg(colour).add_modifier(Modifier::BOLD),
    )])
}

fn build_hardware(snapshot: &Snapshot, policy: FitPolicy) -> Option<Vec<Span<'static>>> {
    const SPANS_PER_GAUGE: usize = 3;
    if !policy.tier().show_hardware() {
        return None;
    }
    let Use { cpu, memory, disk } = snapshot.hardware?;
    let with_disk;
    let without_disk;
    let gauges: &[(&str, UsedPermille)] = if let Some(disk) = disk {
        with_disk = [
            (icons::CPU, cpu),
            (icons::MEMORY, memory),
            (icons::DISK, disk),
        ];
        &with_disk
    } else {
        without_disk = [(icons::CPU, cpu), (icons::MEMORY, memory)];
        &without_disk
    };
    let span_count = gauges.len() * SPANS_PER_GAUGE + (gauges.len() - 1);
    let mut spans = Vec::with_capacity(span_count);
    for (index, &(label, used)) in gauges.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(DOT_SEP, Style::new().fg(moonlight::MUTE)));
        }
        spans.push(Span::styled(label, Style::new().fg(moonlight::MUTE)));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            format_percent(used, false),
            pressure_style(used),
        ));
    }
    assert_eq!(spans.len(), span_count);
    Some(spans)
}

fn build_context(snapshot: &Snapshot, policy: FitPolicy) -> Option<Vec<Span<'static>>> {
    if !policy.tier().show_context() {
        return None;
    }
    let context = snapshot.view.as_ref()?.telemetry.as_ref()?.context()?;
    Some(vec![Span::styled(
        format_context(&context),
        pressure_style(context.used_permille),
    )])
}

fn build_usage(
    snapshot: &Snapshot,
    policy: FitPolicy,
    wall: SystemTime,
    cadence: &mut Cadence,
) -> Vec<Vec<Span<'static>>> {
    let tier = policy.tier();
    if !tier.show_usage() {
        return Vec::new();
    }
    let mut segments = Vec::with_capacity(1 + snapshot.subscriptions.len());
    if let Some(usage) = snapshot
        .view
        .as_ref()
        .and_then(|view| view.telemetry.as_ref())
        .and_then(AgentTelemetry::usage)
    {
        let own = if usage.has_windows() {
            render_windows(None, usage.running(wall), tier.show_resets(), wall, cadence)
        } else {
            usage.session_cost_micro_usd().map(|micro_usd| {
                vec![Span::styled(
                    format_cost(micro_usd),
                    Style::new().fg(moonlight::PEACH),
                )]
            })
        };
        segments.extend(own);
    }
    for subscription in &snapshot.subscriptions {
        if !segments.is_empty() && !tier.show_more_subscriptions() {
            break;
        }
        segments.extend(render_windows(
            Some(subscription.harness()),
            subscription.windows().iter(),
            tier.show_resets(),
            wall,
            cadence,
        ));
    }
    assert!(segments.len() <= 1 + snapshot.subscriptions.len());
    segments
}

fn render_windows<'a>(
    harness: Option<agents::Harness>,
    windows: impl Iterator<Item = &'a UsageWindow>,
    show_resets: bool,
    wall: SystemTime,
    cadence: &mut Cadence,
) -> Option<Vec<Span<'static>>> {
    let running: Vec<&UsageWindow> = windows
        .filter(|window| window.resets_at.is_none_or(|at| at > wall))
        .collect();
    if running.is_empty() {
        return None;
    }
    let mut spans = Vec::new();
    if let Some(harness) = harness {
        spans.push(Span::styled(
            icons::harness(harness),
            Style::new().fg(moonlight::MUTE),
        ));
        spans.push(Span::raw(" "));
    }
    for (index, window) in running.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(DOT_SEP, Style::new().fg(moonlight::MUTE)));
        }
        spans.push(Span::styled(
            window.label.as_str().to_owned(),
            Style::new().fg(moonlight::MUTE),
        ));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            format_percent(window.used_permille, false),
            pressure_style(window.used_permille),
        ));
        let Some(resets_at) = window.resets_at else {
            continue;
        };
        assert!(resets_at > wall);
        match format_countdown(resets_at, wall).filter(|_| show_resets) {
            Some((countdown, next_tick)) => {
                cadence.clock_at(next_tick, wall);
                spans.push(Span::raw(" "));
                spans.push(Span::styled(countdown, Style::new().fg(moonlight::MUTE)));
            }
            None => cadence.clock_at(resets_at, wall),
        }
    }
    Some(spans)
}

#[must_use]
pub(crate) fn pressure_style(used: UsedPermille) -> Style {
    let permille = used.get();
    if permille >= HIGH_PERMILLE {
        Style::new().fg(moonlight::RED).add_modifier(Modifier::BOLD)
    } else if permille >= WARN_PERMILLE {
        Style::new().fg(moonlight::YELLOW)
    } else {
        Style::new().fg(moonlight::GREEN)
    }
}

#[must_use]
pub(crate) fn format_percent(used: UsedPermille, decimal_below_ten: bool) -> String {
    let permille = used.get();
    if decimal_below_ten && permille < 100 && !permille.is_multiple_of(10) {
        format!("{}.{}%", permille / 10, permille % 10)
    } else {
        format!("{}%", (permille + 5) / 10)
    }
}

#[must_use]
fn format_tokens(tokens: NonZeroU64) -> String {
    let count = tokens.get();
    if count >= 1_000_000 {
        let tenths = count / 100_000 + u64::from(count % 100_000 >= 50_000);
        let whole = tenths / 10;
        let frac = tenths % 10;
        if frac == 0 {
            format!("{whole}M")
        } else {
            format!("{whole}.{frac}M")
        }
    } else if count >= 1_000 {
        let thousands = (count + 500) / 1_000;
        format!("{thousands}k")
    } else {
        count.to_string()
    }
}

#[must_use]
fn format_context(context: &ContextWindow) -> String {
    let percent = format_percent(context.used_permille, true);
    match context.window_tokens {
        Some(window) => format!("{percent}/{}", format_tokens(window)),
        None => percent,
    }
}

#[must_use]
pub(crate) fn format_cost(micro_usd: u64) -> String {
    if micro_usd == 0 {
        return "$0.00".to_owned();
    }
    if micro_usd < 10_000 {
        let millis = micro_usd.saturating_add(500) / 1_000;
        return format!("$0.{millis:03}");
    }
    let cents = micro_usd.saturating_add(5_000) / 10_000;
    format!("${}.{:02}", cents / 100, cents % 100)
}

#[must_use]
pub(crate) fn format_countdown(
    resets_at: SystemTime,
    wall: SystemTime,
) -> Option<(String, SystemTime)> {
    let remaining = resets_at.duration_since(wall).ok()?;
    if remaining.is_zero() {
        return None;
    }
    let rounded_secs = remaining
        .as_secs()
        .saturating_add(u64::from(remaining.subsec_nanos() > 0));
    let total_mins = rounded_secs.div_ceil(SECONDS_PER_MINUTE);
    assert!(total_mins >= 1, "positive remaining time rounds to >= 1m");

    let (text, next_remaining_secs) = if total_mins == 1 {
        ("1m".to_owned(), 0)
    } else if total_mins < MINUTES_PER_HOUR {
        (
            format!("{total_mins}m"),
            (total_mins - 1) * SECONDS_PER_MINUTE,
        )
    } else if total_mins < MINUTES_PER_DAY {
        let hours = total_mins / MINUTES_PER_HOUR;
        let mins = total_mins % MINUTES_PER_HOUR;
        let text = if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h{mins}m")
        };
        (text, (total_mins - 1) * SECONDS_PER_MINUTE)
    } else if total_mins == MINUTES_PER_DAY {
        ("1d".to_owned(), (MINUTES_PER_DAY - 1) * SECONDS_PER_MINUTE)
    } else {
        let total_hours = total_mins.div_ceil(MINUTES_PER_HOUR);
        assert!(total_hours > HOURS_PER_DAY);
        let days = total_hours / HOURS_PER_DAY;
        let hours = total_hours % HOURS_PER_DAY;
        let text = if hours == 0 {
            format!("{days}d")
        } else {
            format!("{days}d{hours}h")
        };
        (text, (total_hours - 1) * SECONDS_PER_HOUR)
    };

    let next_tick = resets_at
        .checked_sub(Duration::from_secs(next_remaining_secs))
        .expect("next countdown tick lies between wall and resets_at");
    assert!(
        next_tick > wall,
        "next countdown tick lands strictly after wall time"
    );
    Some((text, next_tick))
}

#[must_use]
fn cells(text: &str) -> usize {
    text.graphemes(true)
        .filter(|grapheme| !grapheme.chars().any(char::is_control))
        .map(UnicodeWidthStr::width)
        .sum()
}

#[must_use]
fn whole(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .collect()
}

#[must_use]
fn cut(text: &str, room: usize) -> String {
    if room == 0 {
        return String::new();
    }
    if cells(text) <= room {
        return whole(text);
    }
    let keep = room.saturating_sub(1);
    let mut out = String::new();
    let mut width = 0;
    for grapheme in text.graphemes(true) {
        if grapheme.chars().any(char::is_control) {
            continue;
        }
        let grapheme_width = grapheme.width();
        if width + grapheme_width > keep {
            break;
        }
        out.push_str(grapheme);
        width += grapheme_width;
    }
    out.push('…');
    assert!(cells(&out) <= room, "cut string fits its room");
    out
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use crate::indicators::PullChecks;
    use lune_protocol::github::Verdict;
    use lune_protocol::telemetry::AgentUsage;

    use super::*;
    use crate::clock::Moment;

    fn text(value: &str) -> TelemetryText {
        TelemetryText::parse(value).unwrap()
    }

    fn row_text(buffer: &Buffer, area: Rect) -> String {
        (area.left()..area.right())
            .map(|x| buffer[(x, area.y)].symbol())
            .collect()
    }

    fn full_snapshot(wall: SystemTime) -> Snapshot {
        let usage = AgentUsage::new(
            vec![
                UsageWindow {
                    label: text("5h"),
                    used_permille: UsedPermille::try_new(350).unwrap(),
                    resets_at: Some(wall + Duration::from_mins(130)),
                },
                UsageWindow {
                    label: text("7d"),
                    used_permille: UsedPermille::try_new(820).unwrap(),
                    resets_at: Some(wall + Duration::from_hours(52)),
                },
            ],
            Some(260_000),
        )
        .unwrap();
        let telemetry = AgentTelemetry::new(
            Some(text("Opus 4.7")),
            Some(text("high")),
            Some(ContextWindow {
                used_permille: UsedPermille::try_new(19).unwrap(),
                window_tokens: NonZeroU64::new(1_000_000),
                used_tokens: Some(19_000),
            }),
            Some(usage),
        )
        .unwrap();
        Snapshot {
            focus: BarFocus::View {
                mode: Mode::Insert,
                collapsed: false,
            },
            away: false,
            zoomed: false,
            foreign_size: None,
            tallies: CollapsedTallies::default(),
            machine: None,
            hardware: None,
            forwards: Vec::new(),
            update: None,
            talk: None,
            notice: None,
            project: Some(ProjectInfo {
                name: "lune".to_owned(),
                colour: moonlight::BLUE,
            }),
            worktree: Some(WorktreeInfo {
                name: "statusbar".to_owned(),
                branch: None,
                git_status: "!⇡".to_owned(),
                changed: Some(Changed::new(12, 3).unwrap()),
                pull_request: Some(PullRequestInfo {
                    number: PullNumber::of(334).unwrap(),
                    link: Link::parse("https://github.com/lorenzolfm/lune/pull/334"),
                    state: PullRequestState::Open(PullChecks {
                        verdict: Some(Verdict::Passing),
                        conflicting: false,
                        stale: false,
                    }),
                }),
                issue: Some(IssueInfo {
                    source: IssueSource::GitHub {
                        number: IssueNumber::of(1018).unwrap(),
                        repository: Some(NameWithOwner::parse("lorenzolfm", "lune").unwrap()),
                        state: IssueState::Open,
                    },
                    others: Others::NONE,
                }),
                missing: false,
            }),
            view: Some(ViewInfo {
                marked: Some(ViewMarked {
                    mark: LiveMark::Busy,
                    since: Some(wall - Duration::from_mins(3)),
                }),
                icon: icons::of("claude"),
                label: "Implement status bar".to_owned(),
                harness: Some(agents::Harness::ClaudeCode),
                telemetry: Some(telemetry),
            }),
            taken_over_flow: None,
            subscriptions: Vec::new(),
        }
    }

    #[test]
    fn full_status_bar_renders_all_segments_rule_colors_and_link_spots() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let snapshot = full_snapshot(wall);
        let area = Rect::new(0, 0, 148, 1);
        let mut buffer = Buffer::empty(area);

        let (spots, cadence) = draw(&mut buffer, area, &snapshot, SpinnerFrame::F2, wall);
        let rendered = row_text(&buffer, area);
        assert!(
            rendered.contains(&format!("☾ {PILL_LEFT}INSERT{PILL_RIGHT} › ")),
            "{rendered}"
        );
        assert!(rendered.contains("Opus 4.7 · high"), "{rendered}");
        assert!(
            rendered.contains(&format!(
                " › {} lune › {} statusbar !⇡ +12 -3 {}334✓ #1018 › ",
                icons::PROJECT,
                icons::WORKTREE,
                icons::PULL_REQUEST
            )),
            "{rendered}"
        );
        assert!(rendered.contains("⠹ "), "{rendered}");
        assert!(rendered.contains("Implement status bar 3m"), "{rendered}");
        assert!(rendered.contains("───"), "{rendered}");
        moonlight::assert_buffer_contrast(&buffer, "status bar");
        assert!(
            rendered.contains("1.9%/1M › 5h 35% 2h10m · 7d 82% 2d4h"),
            "{rendered}"
        );

        let pr_start = rendered
            .find(&format!("{}334", icons::PULL_REQUEST))
            .expect("PR label is rendered");
        let pr_col = u16::try_from(rendered[..pr_start].width()).unwrap();
        assert_eq!(
            spots.at(ratatui::layout::Position::new(pr_col, 0)),
            Link::parse("https://github.com/lorenzolfm/lune/pull/334")
                .map(|link| BarSpot::Link(PageLink::GitHub(link)))
                .as_ref()
        );
        let issue_start = rendered.find("#1018").expect("issue label is rendered");
        let issue_col = u16::try_from(rendered[..issue_start].width()).unwrap();
        assert_eq!(
            spots.at(ratatui::layout::Position::new(issue_col, 0)),
            Link::parse("https://github.com/lorenzolfm/lune/issues/1018")
                .map(|link| BarSpot::Link(PageLink::GitHub(link)))
                .as_ref()
        );
        assert!(
            !cadence.spinning(),
            "status bar never forces spinner wakeups"
        );

        let drawn = Moment {
            steady: std::time::Instant::now(),
            system: wall,
        };
        assert_eq!(cadence.wait(drawn, drawn), Some(Duration::from_mins(1)));
    }

    #[test]
    fn narrow_widths_degrade_gracefully_and_never_overflow() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let snapshot = full_snapshot(wall);
        for width in 0..=160u16 {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            let (_, cadence) = draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            assert!(!cadence.spinning());
            if width >= 4 {
                let rendered = row_text(&buffer, area);
                assert!(rendered.contains(MOON), "width={width}: {rendered:?}");
            }
        }
    }

    #[test]
    fn long_names_show_whole_and_details_go_before_the_view_label_is_cut() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mut snapshot = full_snapshot(wall);
        let worktree = "fix-the-status-line-for-every-harness-we-run";
        let label = "Debug and fix the status line telemetry for Claude Code and Codex";
        snapshot.worktree.as_mut().unwrap().name = worktree.to_owned();
        snapshot.worktree.as_mut().unwrap().branch = Some("a-branch-of-another-name".to_owned());
        snapshot.view.as_mut().unwrap().label = label.to_owned();
        let drawn = |width: u16| {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            row_text(&buffer, area)
        };

        let roomy = drawn(260);
        assert!(roomy.contains(worktree), "{roomy}");
        assert!(roomy.contains("(a-branch-of-another-name)"), "{roomy}");
        assert!(roomy.contains(label), "{roomy}");
        assert!(roomy.contains("7d 82% 2d4h"), "{roomy}");
        assert!(!roomy.contains('…'), "{roomy}");

        let compact = drawn(96);
        assert!(compact.contains(worktree), "{compact}");
        assert!(compact.contains("Debug and f"), "{compact}");
        assert!(compact.contains('…'), "{compact}");

        let narrow = drawn(60);
        assert!(!narrow.contains(worktree), "{narrow}");
        assert!(narrow.contains("Debug and f"), "{narrow}");
        assert!(narrow.contains('…'), "{narrow}");

        let mut whole_label_widths = 0;
        let mut cut_label_widths = 0;
        for width in (0..260u16).rev() {
            let row = drawn(width);
            let named = row.contains("fix-the");
            assert_eq!(named, row.contains(worktree), "width={width}: {row}");
            if row.contains(label) {
                whole_label_widths += 1;
                if row.contains("#1018") {
                    assert_eq!(cut_label_widths, 0, "width={width}: {row}");
                }
                continue;
            }
            if row.contains('…') {
                cut_label_widths += 1;
                assert!(row.contains("Debug and f"), "width={width}: {row}");
                assert!(!row.contains("2d4h"), "width={width}: {row}");
                assert!(!row.contains("a-branch"), "width={width}: {row}");
                continue;
            }
            assert!(!row.contains("Debug"), "width={width}: {row}");
        }
        assert!(whole_label_widths > 0);
        assert!(cut_label_widths > 0);
    }

    fn in_use(cpu: u16, memory: u16, disk: Option<u16>) -> Use {
        Use {
            cpu: UsedPermille::try_new(cpu).unwrap(),
            memory: UsedPermille::try_new(memory).unwrap(),
            disk: disk.map(|value| UsedPermille::try_new(value).unwrap()),
        }
    }

    #[test]
    fn the_machine_s_hardware_in_use_shows_with_the_other_gauges() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mut snapshot = full_snapshot(wall);
        snapshot.machine = Some("vps".to_owned());
        snapshot.hardware = Some(in_use(123, 870, Some(554)));
        let area = Rect::new(0, 0, 200, 1);
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
        let row = row_text(&buffer, area);
        assert!(
            row.contains(&format!(" › {} vps:lune › ", icons::PROJECT)),
            "{row}"
        );
        assert!(
            row.contains(&format!(
                "─ {} 12% · {} 87% · {} 55% › 1.9%/1M › 5h 35% 2h10m",
                icons::CPU,
                icons::MEMORY,
                icons::DISK
            )),
            "{row}"
        );
        let style_at = |text: &str| {
            let at = row.find(text).unwrap();
            let column = u16::try_from(row[..at].width()).unwrap();
            buffer[(column, 0)].style()
        };
        assert_eq!(style_at("12%").fg, Some(moonlight::GREEN));
        assert_eq!(style_at("87%").fg, Some(moonlight::RED));
        assert_eq!(style_at("55%").fg, Some(moonlight::YELLOW));
        assert_eq!(style_at(icons::CPU).fg, Some(moonlight::MUTE));
        assert_eq!(style_at(icons::DISK).fg, Some(moonlight::MUTE));

        snapshot.hardware = Some(in_use(123, 870, None));
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
        let row = row_text(&buffer, area);
        assert!(
            row.contains(&format!(
                "─ {} 12% · {} 87% › 1.9%/1M › 5h 35% 2h10m",
                icons::CPU,
                icons::MEMORY
            )),
            "{row}"
        );
        assert!(!row.contains(icons::DISK), "{row}");

        snapshot.hardware = None;
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
        let row = row_text(&buffer, area);
        assert!(!row.contains(icons::CPU), "{row}");
        assert!(!row.contains(icons::DISK), "{row}");
        assert!(row.contains("─ 1.9%/1M"), "{row}");
    }

    #[test]
    fn the_hardware_in_use_goes_before_the_branch_and_before_a_label_is_cut() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mut snapshot = full_snapshot(wall);
        snapshot.hardware = Some(in_use(500, 250, Some(750)));
        snapshot.worktree.as_mut().unwrap().branch = Some("a-branch".to_owned());
        let label = "Debug and fix the status line telemetry for Claude Code and Codex";
        snapshot.view.as_mut().unwrap().label = label.to_owned();
        let mut branch_alone = 0;
        let mut both = 0;
        for width in 0..260u16 {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            let row = row_text(&buffer, area);
            let shown = row.contains(&format!(
                "{} 50% · {} 25% · {} 75%",
                icons::CPU,
                icons::MEMORY,
                icons::DISK
            ));
            assert_eq!(shown, row.contains(icons::CPU), "width={width}: {row}");
            assert_eq!(shown, row.contains(icons::DISK), "width={width}: {row}");
            if !shown {
                branch_alone += usize::from(row.contains("(a-branch)"));
                continue;
            }
            both += 1;
            assert!(row.contains("(a-branch)"), "width={width}: {row}");
            assert!(row.contains(label), "width={width}: {row}");
        }
        assert!(both > 0);
        assert!(branch_alone > 0);
    }

    #[test]
    fn a_window_that_has_reset_is_not_shown_and_the_bar_wakes_when_one_resets() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mut snapshot = full_snapshot(wall);
        let window = |label: &str, resets_at: Option<SystemTime>| UsageWindow {
            label: text(label),
            used_permille: UsedPermille::try_new(350).unwrap(),
            resets_at,
        };
        let told = |windows: Vec<UsageWindow>| {
            AgentTelemetry::new(
                Some(text("gpt-6.2-sol")),
                None,
                None,
                AgentUsage::new(windows, None),
            )
        };
        let reset = window("5h", Some(wall));
        let running = window("7d", Some(wall + Duration::from_hours(52)));
        snapshot.view.as_mut().unwrap().telemetry = told(vec![reset.clone(), running]);
        let drawn = |snapshot: &Snapshot, width: u16| {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            let (_, cadence) = draw(&mut buffer, area, snapshot, SpinnerFrame::REST, wall);
            (row_text(&buffer, area), cadence)
        };
        let (row, _) = drawn(&snapshot, 160);
        assert!(row.contains("─ 7d 35% 2d4h"), "{row}");
        assert!(!row.contains("5h"), "{row}");

        snapshot.view.as_mut().unwrap().telemetry = told(vec![reset]);
        snapshot.view.as_mut().unwrap().marked = Some(ViewMarked {
            mark: LiveMark::Busy,
            since: None,
        });
        let (row, cadence) = drawn(&snapshot, 160);
        assert!(!row.contains("5h"), "{row}");
        assert_eq!(cadence, Cadence::default());

        let soon = window("5h", Some(wall + Duration::from_mins(90)));
        snapshot.view.as_mut().unwrap().telemetry = told(vec![soon]);
        let no_resets_width = build(
            &snapshot,
            FitPolicy::Tier(FitTier::NoResets),
            SpinnerFrame::REST,
            wall,
        )
        .needed_width();
        let (row, cadence) = drawn(&snapshot, u16::try_from(no_resets_width + 2).unwrap());
        assert!(row.contains("5h 35%"), "{row}");
        assert!(!row.contains("1h30m"), "{row}");
        let now = Moment {
            steady: std::time::Instant::now(),
            system: wall,
        };
        assert_eq!(cadence.wait(now, now), Some(Duration::from_mins(90)));
    }

    #[test]
    fn collapsed_sidebar_shows_static_tallies_and_shell_shows_a_subscription_s_usage() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let fallback = AgentUsage::new(
            vec![UsageWindow {
                label: text("5h"),
                used_permille: UsedPermille::try_new(620).unwrap(),
                resets_at: Some(wall + Duration::from_mins(90)),
            }],
            None,
        )
        .unwrap();
        let snapshot = Snapshot {
            focus: BarFocus::View {
                mode: Mode::Insert,
                collapsed: true,
            },
            away: false,
            zoomed: false,
            foreign_size: None,
            tallies: CollapsedTallies {
                waiting: 2,
                unread: 1,
                busy: 3,
            },
            machine: Some("vps".to_owned()),
            hardware: None,
            forwards: Vec::new(),
            update: None,
            talk: None,
            notice: None,
            project: Some(ProjectInfo {
                name: "lune".to_owned(),
                colour: moonlight::MAUVE,
            }),
            worktree: Some(WorktreeInfo {
                name: "main".to_owned(),
                branch: Some("feat".to_owned()),
                git_status: String::new(),
                changed: None,
                pull_request: None,
                issue: None,
                missing: false,
            }),
            view: Some(ViewInfo {
                marked: None,
                icon: icons::of("zsh"),
                label: "lune/main".to_owned(),
                harness: None,
                telemetry: None,
            }),
            taken_over_flow: None,
            subscriptions: Vec::from_iter(Subscription::of_agents(
                agents::Harness::ClaudeCode,
                [&fallback],
                wall,
            )),
        };
        let area = Rect::new(0, 0, 120, 1);
        let mut buffer = Buffer::empty(area);
        let (_, cadence) = draw(&mut buffer, area, &snapshot, SpinnerFrame::F5, wall);
        let rendered = row_text(&buffer, area);
        assert!(
            rendered.contains(&format!(
                "☾ {PILL_LEFT}INSERT{PILL_RIGHT} ◈2 •1 ⠋3 › {} vps:lune › {} main (feat)",
                icons::PROJECT,
                icons::WORKTREE
            )),
            "{rendered}"
        );
        assert!(rendered.contains("5h 62% 1h30m"), "{rendered}");
        assert!(
            rendered.contains(icons::harness(agents::Harness::ClaudeCode)),
            "{rendered}"
        );
        assert!(!cadence.spinning());
    }

    #[test]
    fn every_subscription_in_use_shows_after_the_agent_s_own_and_sheds_first() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mut snapshot = full_snapshot(wall);
        let codex = AgentUsage::new(
            vec![
                UsageWindow {
                    label: text("5h"),
                    used_permille: UsedPermille::try_new(120).unwrap(),
                    resets_at: Some(wall + Duration::from_mins(200)),
                },
                UsageWindow {
                    label: text("7d"),
                    used_permille: UsedPermille::try_new(40).unwrap(),
                    resets_at: Some(wall + Duration::from_hours(120)),
                },
            ],
            None,
        )
        .unwrap();
        let agy = AgentUsage::new(
            vec![UsageWindow {
                label: text("5h"),
                used_permille: UsedPermille::try_new(900).unwrap(),
                resets_at: None,
            }],
            None,
        )
        .unwrap();
        snapshot.subscriptions = [
            (agents::Harness::Antigravity, &agy),
            (agents::Harness::Codex, &codex),
        ]
        .into_iter()
        .filter_map(|(harness, usage)| Subscription::of_agents(harness, [usage], wall))
        .collect();
        let drawn = |snapshot: &Snapshot, width: u16| {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            let (_, cadence) = draw(&mut buffer, area, snapshot, SpinnerFrame::REST, wall);
            (row_text(&buffer, area), cadence)
        };
        let agy_icon = icons::harness(agents::Harness::Antigravity);
        let codex_icon = icons::harness(agents::Harness::Codex);

        let (row, cadence) = drawn(&snapshot, 220);
        assert!(
            row.contains(&format!(
                "5h 35% 2h10m · 7d 82% 2d4h › {agy_icon} 5h 90% › {codex_icon} 5h 12% 3h20m · 7d 4% 5d"
            )),
            "{row}"
        );
        let now = Moment {
            steady: std::time::Instant::now(),
            system: wall,
        };
        assert_eq!(cadence.wait(now, now), Some(Duration::from_mins(1)));

        let full = |snapshot: &Snapshot| {
            let full = build(
                snapshot,
                FitPolicy::Tier(FitTier::Full),
                SpinnerFrame::REST,
                wall,
            );
            u16::try_from(full.needed_width()).unwrap()
        };
        let (row, _) = drawn(&snapshot, full(&snapshot) + 1);
        assert!(
            row.contains(&format!(
                "7d 82% › {agy_icon} 5h 90% › {codex_icon} 5h 12% · 7d 4%"
            )),
            "the countdowns go first: {row}"
        );

        let right_at = |snapshot: &Snapshot, tier| -> String {
            let built = build(snapshot, FitPolicy::Tier(tier), SpinnerFrame::REST, wall);
            built
                .right
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        };
        let right = right_at(&snapshot, FitTier::NoHardware);
        assert!(right.ends_with("1.9%/1M › 5h 35% · 7d 82%"), "{right}");

        snapshot.view.as_mut().unwrap().telemetry = None;
        let right = right_at(&snapshot, FitTier::NoHardware);
        assert_eq!(
            right,
            format!("{agy_icon} 5h 90%"),
            "a bar with room for one shows only the first"
        );
        assert_eq!(right_at(&snapshot, FitTier::NoUsage), "");
    }

    #[test]
    fn pi_session_cost_renders_cleanly_when_no_windows_exist() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let usage = AgentUsage::new(Vec::new(), Some(260_000)).unwrap();
        let telemetry = AgentTelemetry::new(
            Some(text("Opus 4.7")),
            Some(text("medium")),
            None,
            Some(usage),
        )
        .unwrap();
        let snapshot = Snapshot {
            view: Some(ViewInfo {
                marked: Some(ViewMarked {
                    mark: LiveMark::Idle,
                    since: None,
                }),
                icon: icons::of("pi"),
                label: "task".to_owned(),
                harness: Some(agents::Harness::Pi),
                telemetry: Some(telemetry),
            }),
            ..Snapshot::default()
        };
        let area = Rect::new(0, 0, 80, 1);
        let mut buffer = Buffer::empty(area);
        let (_, cadence) = draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
        let rendered = row_text(&buffer, area);
        assert!(rendered.contains("$0.26"), "{rendered}");
        assert_eq!(cadence, Cadence::default());
        assert_eq!(format_cost(0), "$0.00");
        assert_eq!(format_cost(4_200), "$0.004");
        assert_eq!(format_cost(12_345_000), "$12.35");
    }

    #[test]
    fn format_tokens_handles_u64_max_without_overflow() {
        assert_eq!(format_tokens(NonZeroU64::new(1_000_000).unwrap()), "1M");
        assert_eq!(format_tokens(NonZeroU64::new(1_049_999).unwrap()), "1M");
        assert_eq!(format_tokens(NonZeroU64::new(1_050_000).unwrap()), "1.1M");
        assert_eq!(
            format_tokens(NonZeroU64::new(u64::MAX - 50_000).unwrap()),
            "18446744073709.5M"
        );
        assert_eq!(
            format_tokens(NonZeroU64::new(u64::MAX).unwrap()),
            "18446744073709.6M"
        );
    }

    #[test]
    fn countdown_formatting_and_next_tick_agree_at_every_boundary() {
        let base = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        assert_eq!(format_countdown(base, base), None);
        assert_eq!(format_countdown(base - Duration::from_secs(5), base), None);

        let cases = [
            (Duration::from_millis(500), "1m"),
            (Duration::from_mins(1), "1m"),
            (Duration::from_secs(61), "2m"),
            (Duration::from_mins(59), "59m"),
            (Duration::from_hours(1), "1h"),
            (Duration::from_mins(135), "2h15m"),
            (Duration::from_hours(24), "1d"),
            (Duration::from_secs(24 * 3600 + 1), "1d1h"),
            (Duration::from_hours(48), "2d"),
            (Duration::from_hours(52), "2d4h"),
        ];
        for (offset, expected) in cases {
            let resets_at = base + offset;
            let (shown, next_tick) = format_countdown(resets_at, base).unwrap();
            assert_eq!(shown, expected, "offset={offset:?}");
            assert!(next_tick > base, "offset={offset:?}");
            let after = format_countdown(resets_at, next_tick).map(|(text, _)| text);
            assert_ne!(
                after.as_deref(),
                Some(shown.as_str()),
                "display must change at next_tick for offset={offset:?}"
            );
        }
    }

    #[test]
    fn taken_over_flow_shows_step_and_skill_and_degrades_without_overflow() {
        use lune_domain::flows::SkillName;

        let label = |text: &str| FlowLabel::parse("label", text).unwrap();
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mut snapshot = full_snapshot(wall);
        snapshot.taken_over_flow = Some(FlowInfo {
            step: StepAt::of(3, 5).unwrap(),
            stage_label: label("illegal-states"),
            stage_skills: Some(ReviewSkills::single(
                SkillName::parse("make-illegal-states-unrepresentable").unwrap(),
            )),
        });
        let wide = Rect::new(0, 0, 220, 1);
        let mut buffer = Buffer::empty(wide);
        draw(&mut buffer, wide, &snapshot, SpinnerFrame::REST, wall);
        let rendered = row_text(&buffer, wide);
        assert!(
            rendered.contains("⏸ 3/5 illegal-states · skill make-illegal-states-unrepresentable"),
            "{rendered}"
        );

        let multi_skill = Snapshot {
            taken_over_flow: Some(FlowInfo {
                step: StepAt::of(2, 3).unwrap(),
                stage_label: label("review"),
                stage_skills: Some(
                    ReviewSkills::parse(
                        SkillName::parse("thermo-nuclear-review").unwrap(),
                        vec![SkillName::parse("tigerstyle").unwrap()],
                    )
                    .unwrap(),
                ),
            }),
            ..full_snapshot(wall)
        };
        let mut buffer = Buffer::empty(wide);
        draw(&mut buffer, wide, &multi_skill, SpinnerFrame::REST, wall);
        let rendered = row_text(&buffer, wide);
        assert!(
            rendered.contains("⏸ 2/3 review · skills thermo-nuclear-review, tigerstyle"),
            "{rendered}"
        );

        let no_skill = Snapshot {
            taken_over_flow: Some(FlowInfo {
                step: StepAt::of(1, 5).unwrap(),
                stage_label: label("implement"),
                stage_skills: None,
            }),
            ..full_snapshot(wall)
        };
        let mut buffer = Buffer::empty(wide);
        draw(&mut buffer, wide, &no_skill, SpinnerFrame::REST, wall);
        let rendered = row_text(&buffer, wide);
        assert!(rendered.contains("⏸ 1/5 implement"), "{rendered}");
        assert!(!rendered.contains("skill "), "{rendered}");

        for width in [1, 2, 10, 30, 50, 70, 90, 120, 160] {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
        }
    }

    #[test]
    fn worktree_issue_renders_with_colour_others_spot_and_drops_whole() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mut snapshot = full_snapshot(wall);
        let issue_link =
            PageLink::GitHub(Link::parse("https://github.com/lorenzolfm/lune/issues/42").unwrap());
        snapshot.worktree.as_mut().unwrap().issue = Some(IssueInfo {
            source: IssueSource::GitHub {
                number: IssueNumber::of(42).unwrap(),
                repository: Some(NameWithOwner::parse("lorenzolfm", "lune").unwrap()),
                state: IssueState::Closed,
            },
            others: Others::new(2).unwrap(),
        });
        let area = Rect::new(0, 0, 160, 1);
        let mut buffer = Buffer::empty(area);
        let (spots, _) = draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
        let rendered = row_text(&buffer, area);
        assert!(
            rendered.contains(&format!("{}334✓ #42✓+2", icons::PULL_REQUEST)),
            "{rendered}"
        );

        let issue_at = rendered.find("#42✓").unwrap();
        let issue_col = u16::try_from(rendered[..issue_at].width()).unwrap();
        assert_eq!(buffer[(issue_col, 0)].style().fg, Some(moonlight::MAUVE));
        assert_eq!(
            spots.at(ratatui::layout::Position::new(issue_col, 0)),
            Some(&BarSpot::Link(issue_link.clone()))
        );
        let plus_at = rendered.find("+2").unwrap();
        let plus_col = u16::try_from(rendered[..plus_at].width()).unwrap();
        assert_eq!(buffer[(plus_col, 0)].style().fg, Some(moonlight::MUTE));
        assert_eq!(
            spots.at(ratatui::layout::Position::new(plus_col, 0)),
            None,
            "+others suffix is not part of the issue link spot"
        );

        let mut shown_widths = 0;
        let mut dropped_widths = 0;
        for width in 0..=160u16 {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            let (spots, _) = draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            let row = row_text(&buffer, area);
            let has_issue = row.contains("#42✓+2");
            assert_eq!(has_issue, row.contains("#42✓"), "width={width}: {row}");
            assert_eq!(has_issue, row.contains('#'), "width={width}: {row}");
            if has_issue {
                shown_widths += 1;
                let col = u16::try_from(row[..row.find("#42✓").unwrap()].width()).unwrap();
                assert_eq!(
                    spots.at(ratatui::layout::Position::new(col, 0)),
                    Some(&BarSpot::Link(issue_link.clone())),
                    "width={width}: {row}"
                );
            } else {
                dropped_widths += 1;
                for x in 0..width {
                    assert_ne!(
                        spots.at(ratatui::layout::Position::new(x, 0)),
                        Some(&BarSpot::Link(issue_link.clone())),
                        "dropped issue leaves no phantom spot at width={width}"
                    );
                }
            }
        }
        assert!(shown_widths > 0);
        assert!(dropped_widths > 0);

        let linear_page = LinearIssuePage::parse("https://linear.app/acme/issue/ENG-123").unwrap();
        let linear_link = PageLink::Linear(linear_page.clone());
        snapshot.worktree.as_mut().unwrap().issue = Some(IssueInfo {
            source: IssueSource::Linear(linear_page),
            others: Others::new(1).unwrap(),
        });
        let area = Rect::new(0, 0, 160, 1);
        let mut buffer = Buffer::empty(area);
        let (spots, _) = draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
        let rendered = row_text(&buffer, area);
        assert!(
            rendered.contains(&format!("{}334✓ ENG-123+1", icons::PULL_REQUEST)),
            "{rendered}"
        );
        let linear_at = rendered.find("ENG-123").unwrap();
        let linear_col = u16::try_from(rendered[..linear_at].width()).unwrap();
        assert_eq!(
            buffer[(linear_col, 0)].style().fg,
            Some(indicators::LINEAR_ISSUE_COLOUR)
        );
        assert_eq!(
            spots.at(ratatui::layout::Position::new(linear_col, 0)),
            Some(&BarSpot::Link(linear_link))
        );
    }

    #[test]
    fn agent_state_age_renders_for_each_state_wakes_on_next_tick_and_drops_with_view() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let drawn = Moment {
            steady: std::time::Instant::now(),
            system: wall,
        };
        let cases = [
            (
                LiveMark::Busy,
                Duration::from_secs(45),
                "⠹",
                "45s",
                Duration::from_secs(1),
            ),
            (
                LiveMark::Waiting,
                Duration::from_mins(3),
                "◈",
                "3m",
                Duration::from_mins(1),
            ),
            (
                LiveMark::Idle,
                Duration::from_hours(2),
                "●",
                "2h",
                Duration::from_hours(1),
            ),
        ];
        for (mark, ago, expected_glyph, expected_age, expected_wait) in cases {
            let snapshot = Snapshot {
                project: Some(ProjectInfo {
                    name: "lune".to_owned(),
                    colour: moonlight::BLUE,
                }),
                worktree: Some(WorktreeInfo {
                    name: "issue-1018".to_owned(),
                    branch: Some("feat-statusbar".to_owned()),
                    git_status: "!⇡".to_owned(),
                    changed: Some(Changed::new(10, 2).unwrap()),
                    pull_request: None,
                    issue: None,
                    missing: false,
                }),
                view: Some(ViewInfo {
                    marked: Some(ViewMarked {
                        mark,
                        since: Some(wall - ago),
                    }),
                    icon: icons::of("claude"),
                    label: "Status bar work".to_owned(),
                    harness: Some(agents::Harness::ClaudeCode),
                    telemetry: None,
                }),
                ..Snapshot::default()
            };
            let area = Rect::new(0, 0, 120, 1);
            let mut buffer = Buffer::empty(area);
            let (_, cadence) = draw(&mut buffer, area, &snapshot, SpinnerFrame::F2, wall);
            let row = row_text(&buffer, area);
            assert!(row.contains(expected_glyph), "{mark:?}: {row}");
            assert!(
                row.contains(&format!("Status bar work {expected_age}")),
                "{mark:?}: {row}"
            );
            let age_at = row.rfind(expected_age).unwrap();
            let age_col = u16::try_from(row[..age_at].width()).unwrap();
            assert_eq!(buffer[(age_col, 0)].style().fg, Some(moonlight::MUTE));
            assert!(!cadence.spinning());
            assert_eq!(cadence.wait(drawn, drawn), Some(expected_wait));

            let narrow = Rect::new(0, 0, 25, 1);
            let mut narrow_buffer = Buffer::empty(narrow);
            let (_, narrow_cadence) = draw(
                &mut narrow_buffer,
                narrow,
                &snapshot,
                SpinnerFrame::F2,
                wall,
            );
            let narrow_row = row_text(&narrow_buffer, narrow);
            assert!(!narrow_row.contains("Status bar"), "{narrow_row}");
            assert!(!narrow_row.contains(expected_age), "{narrow_row}");
            assert_eq!(
                narrow_cadence,
                Cadence::default(),
                "hidden view age must not schedule wakeups"
            );
        }
    }

    #[test]
    fn marked_view_with_empty_label_spaces_age_cleanly_and_leaves_no_trailing_space() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let area = Rect::new(0, 0, 80, 1);

        let with_age = Snapshot {
            view: Some(ViewInfo {
                marked: Some(ViewMarked {
                    mark: LiveMark::Busy,
                    since: Some(wall - Duration::from_mins(3)),
                }),
                icon: None,
                label: String::new(),
                harness: None,
                telemetry: None,
            }),
            taken_over_flow: Some(FlowInfo {
                step: StepAt::of(1, 2).unwrap(),
                stage_label: FlowLabel::parse("label", "review").unwrap(),
                stage_skills: None,
            }),
            ..Snapshot::default()
        };
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &with_age, SpinnerFrame::F2, wall);
        let row = row_text(&buffer, area);
        assert!(
            row.contains(&format!(
                "☾ {PILL_LEFT}NORMAL{PILL_RIGHT} › ⠹ 3m › ⏸ 1/2 review"
            )),
            "{row}"
        );

        let without_age = Snapshot {
            view: Some(ViewInfo {
                marked: Some(ViewMarked {
                    mark: LiveMark::Busy,
                    since: None,
                }),
                icon: None,
                label: String::new(),
                harness: None,
                telemetry: None,
            }),
            ..with_age
        };
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &without_age, SpinnerFrame::F2, wall);
        let row = row_text(&buffer, area);
        assert!(
            row.contains(&format!(
                "☾ {PILL_LEFT}NORMAL{PILL_RIGHT} › ⠹ › ⏸ 1/2 review"
            )),
            "{row}"
        );
    }

    #[test]
    fn mode_marker_renders_normal_insert_locked_and_visual_with_distinct_colors() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let area = Rect::new(0, 0, 40, 1);
        for (mode, label, colour) in [
            (Mode::Normal, "NORMAL", moonlight::BLUE),
            (Mode::Insert, "INSERT", moonlight::GREEN),
            (Mode::Locked, "LOCKED", moonlight::PEACH),
            (Mode::Visual, "VISUAL", moonlight::MAUVE),
        ] {
            let snapshot = Snapshot {
                focus: BarFocus::View {
                    mode,
                    collapsed: false,
                },
                ..Snapshot::default()
            };
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            let rendered = row_text(&buffer, area);
            assert!(
                rendered.contains(&format!("☾ {PILL_LEFT}{label}{PILL_RIGHT}")),
                "{mode:?}: {rendered}"
            );
            let start = rendered.find(label).expect("mode label rendered");
            let col = u16::try_from(rendered[..start].width()).unwrap();
            let pill = buffer[(col, 0)].style();
            assert_eq!(pill.bg, Some(colour), "{mode:?}");
            assert_eq!(pill.fg, Some(moonlight::INK), "{mode:?}");
        }
    }

    #[test]
    fn locked_mode_shows_unlock_key_hint_and_drops_it_only_at_minimal_width() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mut snapshot = full_snapshot(wall);
        snapshot.focus = BarFocus::View {
            mode: Mode::Locked,
            collapsed: false,
        };
        let hint = format!("({})", menu::Label::Key(actions::LOCK.0, actions::LOCK.1));
        let bare_locked = mode_shown("LOCKED");
        let full_locked = format!("{bare_locked} {hint}");

        let wide = Rect::new(0, 0, 160, 1);
        let mut buffer = Buffer::empty(wide);
        draw(&mut buffer, wide, &snapshot, SpinnerFrame::REST, wall);
        let rendered = row_text(&buffer, wide);
        assert!(rendered.contains(&full_locked), "{rendered}");
        let hint_start = rendered.find(&hint).expect("unlock hint rendered");
        let hint_col = u16::try_from(rendered[..hint_start].width()).unwrap();
        assert_eq!(buffer[(hint_col, 0)].style().fg, Some(moonlight::MUTE));

        for width in 0..=160u16 {
            let area = Rect::new(0, 0, width, 1);
            let mut buf = Buffer::empty(area);
            draw(&mut buf, area, &snapshot, SpinnerFrame::REST, wall);
            let row = row_text(&buf, area);
            let inner = usize::from(width) - 2 * usize::from(width >= 4);
            if inner >= full_locked.width() {
                assert!(row.contains(&full_locked), "width={width}: {row}");
            } else if inner >= bare_locked.width() {
                assert!(row.contains(&bare_locked), "width={width}: {row}");
                assert!(!row.contains(&hint), "width={width}: {row}");
            } else if inner >= MOON.width() {
                assert!(row.contains(MOON), "width={width}: {row}");
                assert!(!row.contains("LOCKED"), "width={width}: {row}");
            }
        }

        for mode in [Mode::Normal, Mode::Insert, Mode::Visual] {
            let mut other = snapshot.clone();
            other.focus = BarFocus::View {
                mode,
                collapsed: false,
            };
            let mut buf = Buffer::empty(wide);
            draw(&mut buf, wide, &other, SpinnerFrame::REST, wall);
            let row = row_text(&buf, wide);
            assert!(!row.contains(&hint), "{mode:?}: {row}");
        }
    }

    #[test]
    fn hands_free_talk_shows_what_it_does_on_the_bar() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let area = Rect::new(0, 0, 80, 1);
        for mark in [
            hands_free::Mark::Listening,
            hands_free::Mark::Thinking,
            hands_free::Mark::Speaking,
        ] {
            let snapshot = Snapshot {
                talk: Some(mark),
                ..Snapshot::default()
            };
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            let row = row_text(&buffer, area);
            let shown = format!("{} {}", mark.icon(), mark.word());
            assert!(row.contains(&shown), "{row}");
        }
        let mut buffer = Buffer::empty(area);
        draw(
            &mut buffer,
            area,
            &Snapshot::default(),
            SpinnerFrame::REST,
            wall,
        );
        assert!(!row_text(&buffer, area).contains("listening"));
    }

    #[test]
    fn a_narrow_bar_sheds_the_hands_free_word_before_its_mark() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mark = hands_free::Mark::Listening;
        let snapshot = Snapshot {
            talk: Some(mark),
            ..Snapshot::default()
        };
        let rows: Vec<String> = (1..=40)
            .map(|width| {
                let area = Rect::new(0, 0, width, 1);
                let mut buffer = Buffer::empty(area);
                draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
                row_text(&buffer, area)
            })
            .collect();
        assert!(
            rows.iter()
                .any(|row| row.contains(mark.icon()) && !row.contains(mark.word())),
            "{rows:#?}"
        );
        assert!(
            rows.iter().any(|row| row.contains(mark.word())),
            "{rows:#?}"
        );
        for row in &rows {
            assert!(
                !row.contains("listenin") || row.contains(mark.word()),
                "{row}"
            );
        }
    }

    #[test]
    fn build_talk_keeps_its_word_on_narrow_tiers_above_minimal() {
        let mark = hands_free::Mark::Listening;
        let snapshot = Snapshot {
            talk: Some(mark),
            ..Snapshot::default()
        };
        let expected = format!("{} {}", mark.icon(), mark.word());
        for tier in [
            FitTier::NoUsage,
            FitTier::NoModel,
            FitTier::NoWorktree,
            FitTier::NoView,
            FitTier::NoContext,
        ] {
            let spans = build_talk(&snapshot, FitPolicy::Tier(tier)).expect("talk shown");
            let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
            assert_eq!(text, expected, "{tier:?}");
        }
        let minimal = build_talk(&snapshot, FitPolicy::Tier(FitTier::Minimal)).expect("talk shown");
        let text: String = minimal.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, mark.icon());
    }

    #[test]
    fn an_older_build_shows_an_update_mark_red_once_one_is_refused() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let area = Rect::new(0, 0, 80, 1);
        let marked = |incompatible| Snapshot {
            update: Some(update::Mark {
                count: 2,
                incompatible,
            }),
            ..Snapshot::default()
        };
        for (incompatible, expected, colour) in [
            (false, "⇡ update 2", moonlight::YELLOW),
            (true, "✕ update 2", moonlight::RED),
        ] {
            let mut buffer = Buffer::empty(area);
            draw(
                &mut buffer,
                area,
                &marked(incompatible),
                SpinnerFrame::REST,
                wall,
            );
            let row = row_text(&buffer, area);
            let start = row.find(expected).unwrap_or_else(|| panic!("{row}"));
            let col = u16::try_from(row[..start].width()).unwrap();
            assert_eq!(buffer[(col, 0)].style().fg, Some(colour), "{row}");
            assert!(buffer[(col, 0)].modifier.contains(Modifier::BOLD), "{row}");
            moonlight::Look::Colourless.recolour(&mut buffer);
            assert!(row_text(&buffer, area).contains(expected), "{row}");
        }
        let mut buffer = Buffer::empty(area);
        draw(
            &mut buffer,
            area,
            &Snapshot::default(),
            SpinnerFrame::REST,
            wall,
        );
        assert!(!row_text(&buffer, area).contains('⇡'));
        assert!(!row_text(&buffer, area).contains('✕'));
    }

    #[test]
    fn active_forwards_render_single_port_or_count_badge() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let area = Rect::new(0, 0, 80, 1);

        let one = Snapshot {
            machine: Some("vps".to_owned()),
            forwards: vec![ForwardBadge::new(
                Port::new(3000).unwrap(),
                ForwardHealth::Healthy,
            )],
            ..Snapshot::default()
        };
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &one, SpinnerFrame::REST, wall);
        let row = row_text(&buffer, area);
        assert!(row.contains("⇄ :3000"), "{row}");

        let many = Snapshot {
            machine: Some("vps".to_owned()),
            forwards: vec![
                ForwardBadge::new(Port::new(3000).unwrap(), ForwardHealth::Healthy),
                ForwardBadge::new(Port::new(5173).unwrap(), ForwardHealth::Healthy),
            ],
            ..Snapshot::default()
        };
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &many, SpinnerFrame::REST, wall);
        let row = row_text(&buffer, area);
        assert!(row.contains("⇄ 2"), "{row}");

        let disconnected = Snapshot {
            machine: Some("vps".to_owned()),
            forwards: vec![ForwardBadge::new(
                Port::new(3000).unwrap(),
                ForwardHealth::Disconnected(None),
            )],
            ..Snapshot::default()
        };
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &disconnected, SpinnerFrame::REST, wall);
        let row = row_text(&buffer, area);
        let start = row.find("⚠ :3000").expect("disconnected badge rendered");
        let col = u16::try_from(row[..start].width()).unwrap();
        assert_eq!(buffer[(col, 0)].style().fg, Some(sidebar::WAITING), "{row}");
        moonlight::Look::Colourless.recolour(&mut buffer);
        assert!(row_text(&buffer, area).contains("⚠ :3000"));

        let errored = Snapshot {
            machine: Some("vps".to_owned()),
            forwards: vec![
                ForwardBadge::new(Port::new(3000).unwrap(), ForwardHealth::Disconnected(None)),
                ForwardBadge::new(Port::new(5173).unwrap(), ForwardHealth::Error(None)),
            ],
            ..Snapshot::default()
        };
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &errored, SpinnerFrame::REST, wall);
        let row = row_text(&buffer, area);
        let start = row.find("✕ 2").expect("errored badge rendered");
        let col = u16::try_from(row[..start].width()).unwrap();
        assert_eq!(buffer[(col, 0)].style().fg, Some(ERROR), "{row}");
        moonlight::Look::Colourless.recolour(&mut buffer);
        assert!(row_text(&buffer, area).contains("✕ 2"));
    }

    #[test]
    fn daemon_away_renders_non_color_away_cue_in_normal_and_narrow_widths() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mut snapshot = Snapshot {
            away: true,
            ..Snapshot::default()
        };

        let wide = Rect::new(0, 0, 60, 1);
        let mut buffer = Buffer::empty(wide);
        draw(&mut buffer, wide, &snapshot, SpinnerFrame::REST, wall);
        let row = row_text(&buffer, wide);
        assert!(row.contains("☾ AWAY "), "{row}");

        for width in 1..=10 {
            let narrow = Rect::new(0, 0, width, 1);
            let mut narrow_buf = Buffer::empty(narrow);
            draw(&mut narrow_buf, narrow, &snapshot, SpinnerFrame::REST, wall);
            let row = row_text(&narrow_buf, narrow);
            let expected = match width {
                1..=3 => "!",
                4..=5 => "AWAY",
                _ => "☾ AWAY",
            };
            assert!(row.contains(expected), "width={width}: {row}");
        }

        snapshot.away = false;
        let mut connected = Buffer::empty(wide);
        draw(&mut connected, wide, &snapshot, SpinnerFrame::REST, wall);
        assert!(!row_text(&connected, wide).contains("AWAY"));
    }

    #[test]
    fn pull_request_states_and_stale_marks_render_distinct_non_color_indicators() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let area = Rect::new(0, 0, 160, 1);
        let pr_link =
            PageLink::GitHub(Link::parse("https://github.com/lorenzolfm/lune/pull/334").unwrap());

        let checks = PullChecks {
            verdict: None,
            conflicting: false,
            stale: false,
        };
        for (state, expected_badge) in [
            (
                PullRequestState::Open(checks),
                format!("{}334", icons::PULL_REQUEST),
            ),
            (
                PullRequestState::Draft(checks),
                format!("{}◌334", icons::PULL_REQUEST),
            ),
            (
                PullRequestState::Merged,
                format!("{}✓334", icons::PULL_REQUEST),
            ),
            (
                PullRequestState::Closed,
                format!("{}×334", icons::PULL_REQUEST),
            ),
        ] {
            let mut snapshot = full_snapshot(wall);
            let pr = snapshot
                .worktree
                .as_mut()
                .unwrap()
                .pull_request
                .as_mut()
                .unwrap();
            pr.state = state;

            let mut buffer = Buffer::empty(area);
            let (spots, _) = draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            let row = row_text(&buffer, area);
            assert!(row.contains(&format!(" {expected_badge} ")), "{row}");
            let start = row.find(&expected_badge).unwrap();
            let first = row[..start].width();
            for col in first..first + expected_badge.width() {
                assert_eq!(
                    spots.at(ratatui::layout::Position::new(
                        u16::try_from(col).unwrap(),
                        0
                    )),
                    Some(&BarSpot::Link(pr_link.clone())),
                    "PR link covers badge for {state:?}"
                );
            }
        }

        let mut snapshot = full_snapshot(wall);
        let pr = snapshot
            .worktree
            .as_mut()
            .unwrap()
            .pull_request
            .as_mut()
            .unwrap();
        pr.state = PullRequestState::Open(PullChecks {
            verdict: Some(Verdict::Failing),
            conflicting: true,
            stale: true,
        });

        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
        let row = row_text(&buffer, area);
        let expected = format!("{}334✗~≠~", icons::PULL_REQUEST);
        assert!(row.contains(&expected), "{row}");

        for mark in ["✗", "≠"] {
            let idx = row.find(mark).unwrap();
            let col = u16::try_from(row[..idx].width()).unwrap();
            let style = buffer[(col, 0)].style();
            assert_eq!(style.fg, Some(moonlight::MUTE));
            assert!(!style.add_modifier.contains(Modifier::DIM));
            assert!(style.add_modifier.contains(Modifier::ITALIC));
        }
    }

    #[test]
    fn notice_renders_with_severity_colour_and_more_count() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let area = Rect::new(0, 0, 100, 1);
        for (level, text, more, expected) in [
            (
                Level::Error,
                "width: denied",
                2,
                "error width: denied +2 more",
            ),
            (
                Level::Warn,
                "folds: unread",
                1,
                "warn folds: unread +1 more",
            ),
            (
                Level::Info,
                "nothing needs you",
                0,
                "info nothing needs you",
            ),
        ] {
            let snapshot = Snapshot {
                notice: Some(NoticeInfo {
                    level,
                    text: text.to_owned(),
                    more,
                }),
                ..Snapshot::default()
            };
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            let row = row_text(&buffer, area);
            assert!(row.contains(expected), "{level:?}: {row}");
            let idx = row.find(level.name()).unwrap();
            let col = u16::try_from(row[..idx].width()).unwrap();
            assert_eq!(buffer[(col, 0)].fg, level.colour());
            assert!(buffer[(col, 0)].modifier.contains(Modifier::BOLD));
            if more == 0 {
                assert!(!row.contains("more"), "{row}");
            }
        }
    }

    #[test]
    fn a_notice_never_displaces_the_mode_or_splits_a_wide_character() {
        let now = Moment::now();
        let mut notices = Notices::new(now);
        let message = lune_protocol::said::Said::new("one\n二三四五".to_owned()).unwrap();
        notices.push(Level::Error, message);
        let snapshot = Snapshot {
            focus: BarFocus::View {
                mode: Mode::Locked,
                collapsed: false,
            },
            notice: NoticeInfo::newest(&notices),
            ..Snapshot::default()
        };
        let locked = mode_shown("LOCKED");
        for width in u16::try_from(locked.width() + 2).unwrap()..=60 {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, now.system);
            let row = row_text(&buffer, area);
            assert!(row.contains(&locked), "{width}: {row}");
        }
        let text = |inner| {
            let bar = fit(&snapshot, inner, SpinnerFrame::REST, now.system);
            assert!(bar.needed_width() <= inner);
            Line::from(bar.right).to_string()
        };
        assert_eq!(text(60), "error one 二三四五");
        let before_wide = locked.width() + 1 + "error one ".width();
        assert_eq!(text(before_wide + 2), "error one …");
        assert_eq!(text(before_wide + 3), "error one 二…");
    }

    #[test]
    fn long_notice_truncates_inside_bar_without_overflow_at_narrow_widths() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let long = "luned could not read all of lune's configuration file because it is very long";
        let mut snapshot = full_snapshot(wall);
        snapshot.notice = Some(NoticeInfo {
            level: Level::Warn,
            text: long.to_owned(),
            more: 3,
        });
        for width in [80, 48, 32, 24, 16] {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            let row = row_text(&buffer, area);
            assert!(row.contains("warn") || width < 18, "width={width}: {row}");
            if width >= 32 {
                assert!(row.contains('…'), "width={width} truncates: {row}");
                assert!(row.contains("+3 more"), "width={width} keeps count: {row}");
            }
        }
    }

    #[test]
    fn zoomed_status_bar_shows_hint_and_shortens_on_narrow_widths() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let unzoomed = Snapshot::default();
        let unzoomed_area = Rect::new(0, 0, 80, 1);
        let mut unzoomed_buf = Buffer::empty(unzoomed_area);
        draw(
            &mut unzoomed_buf,
            unzoomed_area,
            &unzoomed,
            SpinnerFrame::REST,
            wall,
        );
        assert!(!row_text(&unzoomed_buf, unzoomed_area).contains("ZOOM"));

        let zoomed = Snapshot {
            zoomed: true,
            ..Snapshot::default()
        };

        let wide_area = Rect::new(0, 0, 80, 1);
        let mut wide_buf = Buffer::empty(wide_area);
        draw(&mut wide_buf, wide_area, &zoomed, SpinnerFrame::REST, wall);
        let wide_row = row_text(&wide_buf, wide_area);
        assert!(
            wide_row.contains(&format!("{PILL_LEFT}ZOOM (Ctrl+w z){PILL_RIGHT}")),
            "{wide_row}"
        );
        moonlight::assert_buffer_contrast(&wide_buf, "statusbar zoomed wide");

        let compact_area = Rect::new(0, 0, 22, 1);
        let mut compact_buf = Buffer::empty(compact_area);
        draw(
            &mut compact_buf,
            compact_area,
            &zoomed,
            SpinnerFrame::REST,
            wall,
        );
        let compact_row = row_text(&compact_buf, compact_area);
        assert!(
            compact_row.contains(&format!("{PILL_LEFT}ZOOM{PILL_RIGHT}")),
            "{compact_row}"
        );
        assert!(!compact_row.contains("Ctrl+w z"), "{compact_row}");
        moonlight::assert_buffer_contrast(&compact_buf, "statusbar zoomed compact");

        let narrow_area = Rect::new(0, 0, 9, 1);
        let mut narrow_buf = Buffer::empty(narrow_area);
        draw(
            &mut narrow_buf,
            narrow_area,
            &zoomed,
            SpinnerFrame::REST,
            wall,
        );
        let narrow_row = row_text(&narrow_buf, narrow_area);
        assert!(narrow_row.contains("ZOOM"), "{narrow_row}");
        moonlight::assert_buffer_contrast(&narrow_buf, "statusbar zoomed narrow");
    }

    #[test]
    fn foreign_size_status_bar_shows_pane_aware_hints_spots_and_narrow_fallbacks() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let owned = Snapshot::default();
        let wide_area = Rect::new(0, 0, 80, 1);
        let mut owned_buf = Buffer::empty(wide_area);
        let (owned_spots, _) = draw(&mut owned_buf, wide_area, &owned, SpinnerFrame::REST, wall);
        assert!(!row_text(&owned_buf, wide_area).contains(OTHER_SIZE_LABEL));
        for x in 0..wide_area.width {
            assert_ne!(
                owned_spots.at(ratatui::layout::Position::new(x, 0)),
                Some(&BarSpot::TakeSize)
            );
        }

        let typing = Snapshot {
            foreign_size: Some(ForeignSize::CanTake { can_type: true }),
            ..Snapshot::default()
        };
        let mut wide_buf = Buffer::empty(wide_area);
        let (wide_spots, _) = draw(&mut wide_buf, wide_area, &typing, SpinnerFrame::REST, wall);
        let wide_row = row_text(&wide_buf, wide_area);
        let wide_pill = format!("{PILL_LEFT}{OTHER_SIZE_TYPING_HINT_LABEL}{PILL_RIGHT}");
        assert!(wide_row.contains(&wide_pill), "{wide_row}");
        let pill_col =
            u16::try_from(wide_row[..wide_row.find(&wide_pill).unwrap()].width()).unwrap();
        for offset in 0..u16::try_from(wide_pill.width()).unwrap() {
            assert_eq!(
                wide_spots.at(ratatui::layout::Position::new(pill_col + offset, 0)),
                Some(&BarSpot::TakeSize)
            );
        }
        assert_eq!(
            wide_spots.at(ratatui::layout::Position::new(
                pill_col.saturating_sub(1),
                0
            )),
            None
        );
        moonlight::assert_buffer_contrast(&wide_buf, "statusbar foreign size wide");

        let non_typing = Snapshot {
            foreign_size: Some(ForeignSize::CanTake { can_type: false }),
            ..Snapshot::default()
        };
        let mut click_buf = Buffer::empty(wide_area);
        let (click_spots, _) = draw(
            &mut click_buf,
            wide_area,
            &non_typing,
            SpinnerFrame::REST,
            wall,
        );
        let click_row = row_text(&click_buf, wide_area);
        let click_pill = format!("{PILL_LEFT}{OTHER_SIZE_CLICK_HINT_LABEL}{PILL_RIGHT}");
        assert!(click_row.contains(&click_pill), "{click_row}");
        assert!(!click_row.contains("type to take"), "{click_row}");
        let click_col =
            u16::try_from(click_row[..click_row.find(&click_pill).unwrap()].width()).unwrap();
        assert_eq!(
            click_spots.at(ratatui::layout::Position::new(click_col, 0)),
            Some(&BarSpot::TakeSize)
        );
        moonlight::assert_buffer_contrast(&click_buf, "statusbar foreign size click");

        let compact_area = Rect::new(0, 0, 26, 1);
        let mut compact_buf = Buffer::empty(compact_area);
        let (compact_spots, _) = draw(
            &mut compact_buf,
            compact_area,
            &typing,
            SpinnerFrame::REST,
            wall,
        );
        let compact_row = row_text(&compact_buf, compact_area);
        let compact_pill = format!("{PILL_LEFT}{OTHER_SIZE_LABEL}{PILL_RIGHT}");
        assert!(compact_row.contains(&compact_pill), "{compact_row}");
        assert!(!compact_row.contains("type to take"), "{compact_row}");
        let compact_col =
            u16::try_from(compact_row[..compact_row.find(&compact_pill).unwrap()].width()).unwrap();
        assert_eq!(
            compact_spots.at(ratatui::layout::Position::new(compact_col, 0)),
            Some(&BarSpot::TakeSize)
        );
        moonlight::assert_buffer_contrast(&compact_buf, "statusbar foreign size compact");

        let narrow_area = Rect::new(0, 0, 12, 1);
        let mut narrow_buf = Buffer::empty(narrow_area);
        let (narrow_spots, _) = draw(
            &mut narrow_buf,
            narrow_area,
            &typing,
            SpinnerFrame::REST,
            wall,
        );
        let narrow_row = row_text(&narrow_buf, narrow_area);
        assert!(narrow_row.contains(OTHER_SIZE_LABEL), "{narrow_row}");
        let narrow_col =
            u16::try_from(narrow_row[..narrow_row.find(OTHER_SIZE_LABEL).unwrap()].width())
                .unwrap();
        assert_eq!(
            narrow_spots.at(ratatui::layout::Position::new(narrow_col, 0)),
            Some(&BarSpot::TakeSize)
        );
        moonlight::assert_buffer_contrast(&narrow_buf, "statusbar foreign size narrow");

        let in_terminal = Snapshot {
            foreign_size: Some(ForeignSize::InTerminal),
            ..Snapshot::default()
        };
        let mut inner_buf = Buffer::empty(wide_area);
        let (inner_spots, _) = draw(
            &mut inner_buf,
            wide_area,
            &in_terminal,
            SpinnerFrame::REST,
            wall,
        );
        let inner_row = row_text(&inner_buf, wide_area);
        assert!(
            inner_row.contains(&format!("{PILL_LEFT}{OTHER_SIZE_LABEL}{PILL_RIGHT}")),
            "{inner_row}"
        );
        assert!(!inner_row.contains("type to take"), "{inner_row}");
        assert!(!inner_row.contains("click"), "{inner_row}");
        for x in 0..wide_area.width {
            assert_ne!(
                inner_spots.at(ratatui::layout::Position::new(x, 0)),
                Some(&BarSpot::TakeSize)
            );
        }
        moonlight::assert_buffer_contrast(&inner_buf, "statusbar foreign size inner");
    }

    #[test]
    fn status_bar_marks_and_tallies_remain_distinct_under_colourless() {
        use std::collections::HashSet;

        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let area = Rect::new(0, 0, 120, 1);

        let tallies_snapshot = Snapshot {
            focus: BarFocus::View {
                mode: Mode::Insert,
                collapsed: true,
            },
            tallies: CollapsedTallies {
                waiting: 2,
                unread: 1,
                busy: 3,
            },
            ..Snapshot::default()
        };
        let mut tally_buf = Buffer::empty(area);
        draw(
            &mut tally_buf,
            area,
            &tallies_snapshot,
            SpinnerFrame::REST,
            wall,
        );
        moonlight::Look::Colourless.recolour(&mut tally_buf);
        let tally_row = row_text(&tally_buf, area);
        assert!(tally_row.contains("◈2 •1 ⠋3"), "{tally_row}");

        let marks = [
            (LiveMark::Waiting, "◈"),
            (LiveMark::Idle, "●"),
            (LiveMark::Error, "✗"),
            (LiveMark::Ended, "○"),
            (LiveMark::Busy, SpinnerFrame::REST.glyph()),
        ];
        let mut seen = HashSet::new();
        for (mark, expected) in marks {
            let snapshot = Snapshot {
                view: Some(ViewInfo {
                    marked: Some(ViewMarked { mark, since: None }),
                    icon: None,
                    label: "agent".to_owned(),
                    harness: None,
                    telemetry: None,
                }),
                ..Snapshot::default()
            };
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            moonlight::Look::Colourless.recolour(&mut buffer);
            let row = row_text(&buffer, area);
            assert!(
                row.contains(&format!("{expected} agent")),
                "{mark:?}: {row}"
            );
            seen.insert(expected);
        }
        assert_eq!(seen.len(), marks.len());
    }

    fn workspace_snapshot(wall: SystemTime) -> Snapshot {
        let usage = AgentUsage::new(
            vec![
                UsageWindow {
                    label: text("5h"),
                    used_permille: UsedPermille::try_new(380).unwrap(),
                    resets_at: Some(wall + Duration::from_mins(134)),
                },
                UsageWindow {
                    label: text("7d"),
                    used_permille: UsedPermille::try_new(610).unwrap(),
                    resets_at: None,
                },
            ],
            None,
        )
        .unwrap();
        let telemetry = AgentTelemetry::new(
            Some(text("opus")),
            Some(text("high")),
            Some(ContextWindow {
                used_permille: UsedPermille::try_new(420).unwrap(),
                window_tokens: None,
                used_tokens: None,
            }),
            Some(usage),
        )
        .unwrap();
        Snapshot {
            focus: BarFocus::View {
                mode: Mode::Insert,
                collapsed: false,
            },
            away: false,
            zoomed: false,
            foreign_size: None,
            tallies: CollapsedTallies::default(),
            machine: None,
            hardware: None,
            forwards: Vec::new(),
            update: Some(update::Mark {
                count: 1,
                incompatible: false,
            }),
            talk: None,
            notice: None,
            project: Some(ProjectInfo {
                name: "lune".to_owned(),
                colour: moonlight::BLUE,
            }),
            worktree: Some(WorktreeInfo {
                name: "feat/auth".to_owned(),
                branch: None,
                git_status: "!⇡".to_owned(),
                changed: Some(Changed::new(3, 1).unwrap()),
                pull_request: None,
                issue: Some(IssueInfo {
                    source: IssueSource::GitHub {
                        number: IssueNumber::of(1155).unwrap(),
                        repository: Some(NameWithOwner::parse("lorenzolfm", "lune").unwrap()),
                        state: IssueState::Open,
                    },
                    others: Others::NONE,
                }),
                missing: false,
            }),
            view: Some(ViewInfo {
                marked: Some(ViewMarked {
                    mark: LiveMark::Busy,
                    since: Some(wall - Duration::from_mins(2)),
                }),
                icon: icons::of("claude"),
                label: "claude".to_owned(),
                harness: Some(agents::Harness::ClaudeCode),
                telemetry: Some(telemetry),
            }),
            taken_over_flow: None,
            subscriptions: Vec::new(),
        }
    }

    #[test]
    fn passive_telemetry_sheds_before_workspace_context_and_update_badges() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let snapshot = workspace_snapshot(wall);
        let drawn = |width: u16| {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            row_text(&buffer, area)
        };

        let wide = drawn(200);
        assert!(wide.contains("opus · high"), "{wide}");
        assert!(wide.contains("lune"), "{wide}");
        assert!(wide.contains("feat/auth !⇡ +3 -1 #1155"), "{wide}");
        assert!(wide.contains("claude 2m"), "{wide}");
        assert!(wide.contains("⇡ update 1"), "{wide}");
        assert!(wide.contains("42%"), "{wide}");
        assert!(wide.contains("5h 38% 2h14m · 7d 61%"), "{wide}");

        let medium = drawn(120);
        assert!(medium.contains("lune"), "{medium}");
        assert!(medium.contains("feat/auth !⇡ +3 -1 #1155"), "{medium}");
        assert!(medium.contains("claude 2m"), "{medium}");
        assert!(medium.contains("⇡ update 1"), "{medium}");
        assert!(medium.contains("42%"), "{medium}");

        let narrow = drawn(80);
        assert!(!narrow.contains("5h 38%"), "{narrow}");
        assert!(!narrow.contains("7d 61%"), "{narrow}");
        assert!(!narrow.contains("opus"), "{narrow}");
        assert!(narrow.contains("feat/auth"), "{narrow}");
        assert!(narrow.contains("claude 2m"), "{narrow}");
        assert!(narrow.contains("⇡ update 1"), "{narrow}");
        assert!(narrow.contains("42%"), "{narrow}");

        for width in (1..=200u16).rev() {
            let row = drawn(width);
            if row.contains("5h 38%") {
                assert!(row.contains("opus"), "width={width}: {row}");
                assert!(row.contains("lune"), "width={width}: {row}");
                assert!(row.contains("feat/auth"), "width={width}: {row}");
                assert!(row.contains("claude 2m"), "width={width}: {row}");
                assert!(row.contains("⇡ update 1"), "width={width}: {row}");
            }
            if row.contains("opus") {
                assert!(row.contains("lune"), "width={width}: {row}");
                assert!(row.contains("feat/auth"), "width={width}: {row}");
                assert!(row.contains("claude 2m"), "width={width}: {row}");
                assert!(row.contains("⇡ update 1"), "width={width}: {row}");
            }
        }

        for tier in [FitTier::NoWorktree, FitTier::NoView, FitTier::NoContext] {
            assert!(
                build_update(&snapshot, FitPolicy::Tier(tier)).is_some(),
                "{tier:?}"
            );
        }
        assert!(build_update(&snapshot, FitPolicy::Tier(FitTier::Minimal)).is_none());
    }

    #[test]
    fn a_notice_can_replace_hardware_without_displacing_workspace_details() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let mut snapshot = workspace_snapshot(wall);
        snapshot.hardware = Some(in_use(123, 870, Some(554)));
        let message = "lune's orchestrator ended: Enter on its row starts it again";
        snapshot.notice = Some(NoticeInfo {
            level: Level::Warn,
            text: message.to_owned(),
            more: 0,
        });
        let expected = build(
            &snapshot,
            FitPolicy::Tier(FitTier::NoHardware),
            SpinnerFrame::REST,
            wall,
        );
        let inner =
            expected.needed_width() + expected.notice_gap() + "warn ".width() + cells(message);
        let bar = fit(&snapshot, inner, SpinnerFrame::REST, wall);
        assert_eq!(bar.needed_width(), inner);
        assert_eq!(bar.left, expected.left);
        let right = Line::from(bar.right).to_string();
        assert!(right.contains(message), "{right}");
        assert!(!right.contains(icons::CPU), "{right}");
    }

    #[test]
    fn long_notice_preserves_workspace_context_at_80_120_and_200_columns() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let notice_text = "Reconnected to daemon after a brief network interruption";
        assert_eq!(Level::Info.name().width() + 1 + cells(notice_text), 61);
        let mut snapshot = workspace_snapshot(wall);
        snapshot.notice = Some(NoticeInfo {
            level: Level::Info,
            text: notice_text.to_owned(),
            more: 0,
        });
        let drawn = |width: u16| {
            let area = Rect::new(0, 0, width, 1);
            let mut buffer = Buffer::empty(area);
            draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
            row_text(&buffer, area)
        };

        let narrow = drawn(80);
        assert!(narrow.contains("feat/auth"), "{narrow}");
        assert!(narrow.contains("claude 2m"), "{narrow}");
        assert!(narrow.contains("⇡ update 1"), "{narrow}");
        assert!(narrow.contains("42%"), "{narrow}");
        assert!(narrow.contains("info "), "{narrow}");
        assert!(narrow.contains('…'), "{narrow}");
        assert!(!narrow.contains("opus"), "{narrow}");
        assert!(!narrow.contains("5h 38%"), "{narrow}");

        let medium = drawn(120);
        assert!(medium.contains("lune"), "{medium}");
        assert!(medium.contains("feat/auth !⇡ +3 -1 #1155"), "{medium}");
        assert!(medium.contains("claude 2m"), "{medium}");
        assert!(medium.contains("⇡ update 1"), "{medium}");
        assert!(medium.contains("42%"), "{medium}");
        assert!(medium.contains("info Reconnected"), "{medium}");
        assert!(medium.contains('…'), "{medium}");
        assert!(!medium.contains("high"), "{medium}");
        assert!(!medium.contains("5h 38%"), "{medium}");

        let wide = drawn(200);
        assert!(wide.contains("opus · high"), "{wide}");
        assert!(wide.contains("lune"), "{wide}");
        assert!(wide.contains("feat/auth !⇡ +3 -1 #1155"), "{wide}");
        assert!(wide.contains("claude 2m"), "{wide}");
        assert!(wide.contains("⇡ update 1"), "{wide}");
        assert!(wide.contains("42%"), "{wide}");
        assert!(wide.contains("5h 38% 2h14m · 7d 61%"), "{wide}");
        assert!(wide.contains(&format!("info {notice_text}")), "{wide}");
        assert!(!wide.contains('…'), "{wide}");
    }

    #[test]
    fn warn_notice_stays_readable_alongside_foreign_size_badge_at_84_columns() {
        let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let snapshot = Snapshot {
            focus: BarFocus::View {
                mode: Mode::Insert,
                collapsed: false,
            },
            foreign_size: Some(ForeignSize::CanTake { can_type: true }),
            project: Some(ProjectInfo {
                name: "work".to_owned(),
                colour: moonlight::BLUE,
            }),
            worktree: Some(WorktreeInfo {
                name: "main".to_owned(),
                branch: None,
                git_status: String::new(),
                changed: None,
                pull_request: None,
                issue: None,
                missing: false,
            }),
            view: Some(ViewInfo {
                marked: None,
                icon: icons::of("bash"),
                label: "work/main".to_owned(),
                harness: None,
                telemetry: None,
            }),
            notice: Some(NoticeInfo {
                level: Level::Warn,
                text: "no notifications: could not connect to D-Bus session bus".to_owned(),
                more: 0,
            }),
            ..Snapshot::default()
        };
        let area = Rect::new(0, 0, 84, 1);
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, &snapshot, SpinnerFrame::REST, wall);
        let row = row_text(&buffer, area);
        assert!(row.contains("OTHER SIZE"), "{row}");
        assert!(row.contains("warn no notifications:"), "{row}");
    }
}
