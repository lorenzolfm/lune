use std::fmt;

use lune_protocol::v1 as api;

use super::layout::{self, Leaf, Preordered, Rect, Removed, Sides, Towards, Tree};
use super::layout::{FRAME_CELLS, LAYOUT_VIEWS_MAX, SHARES};
use super::{Dir, Name, Size, ViewId};
use crate::agent::Harness;

pub const LINE_BYTES_MAX: usize = 1024;

pub const SESSION_BYTES_MAX: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TerminalViewId(ViewId);

impl TerminalViewId {
    pub(super) fn new(view: ViewId) -> TerminalViewId {
        TerminalViewId(view)
    }

    #[must_use]
    pub fn view(self) -> ViewId {
        self.0
    }
}

impl fmt::Display for TerminalViewId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Terminal {
    id: TerminalViewId,
    folder: Dir,
    runs: Runs,
    name: Option<Name>,
}

impl Terminal {
    #[must_use]
    pub fn new(id: TerminalViewId, folder: Dir, runs: Runs) -> Terminal {
        Terminal {
            id,
            folder,
            runs,
            name: None,
        }
    }

    #[must_use]
    pub fn id(&self) -> TerminalViewId {
        self.id
    }

    #[must_use]
    pub fn named(self, name: Option<Name>) -> Terminal {
        Terminal { name, ..self }
    }

    #[must_use]
    pub fn name(&self) -> Option<&Name> {
        self.name.as_ref()
    }

    #[must_use]
    pub fn folder(&self) -> &Dir {
        &self.folder
    }

    #[must_use]
    pub fn runs(&self) -> &Runs {
        &self.runs
    }

    pub(super) fn ran(&mut self, folder: Dir, runs: Runs) {
        self.folder = folder;
        self.runs = runs;
    }

    pub(super) fn renamed(&mut self, name: Option<Name>) {
        self.name = name;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    Terminal(Terminal),
    Welcome(ViewId),
    Review(ViewId),
    Findings(ViewId),
    Dashboard(ViewId),
}

impl View {
    #[must_use]
    pub fn terminal(&self) -> Option<&Terminal> {
        match self {
            View::Terminal(terminal) => Some(terminal),
            View::Welcome(_) | View::Review(_) | View::Findings(_) | View::Dashboard(_) => None,
        }
    }
}

impl Leaf for View {
    fn id(&self) -> ViewId {
        match self {
            View::Terminal(terminal) => terminal.id.view(),
            View::Welcome(id) | View::Review(id) | View::Findings(id) | View::Dashboard(id) => *id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Runs {
    Shell,
    Command(Line),
    Unrun(Line),
    Agent { harness: Harness, session: Session },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opens {
    Shell,
    Command(Argv),
    Agent(Prompted),
}

impl Opens {
    #[must_use]
    pub fn first(agent: Option<Argv>) -> Opens {
        agent.map_or(Opens::Shell, Opens::Command)
    }

    pub fn of_api(opens: Option<api::Opens>) -> Result<Opens, String> {
        match opens.and_then(|opens| opens.runs) {
            None => Err("it says nothing to open".to_owned()),
            Some(api::opens::Runs::Shell(())) => Ok(Opens::Shell),
            Some(api::opens::Runs::Command(argv)) => Argv::of_api(argv).map(Opens::Command),
            Some(api::opens::Runs::Agent(prompted)) => Prompted::of_api(prompted).map(Opens::Agent),
        }
    }

    #[must_use]
    pub fn to_api(&self) -> api::Opens {
        let runs = match self {
            Opens::Shell => api::opens::Runs::Shell(()),
            Opens::Command(argv) => api::opens::Runs::Command(argv.to_api()),
            Opens::Agent(prompted) => api::opens::Runs::Agent(prompted.to_api()),
        };
        api::Opens { runs: Some(runs) }
    }

    #[must_use]
    pub fn argv(&self) -> Option<&Argv> {
        match self {
            Opens::Shell => None,
            Opens::Command(argv) => Some(argv),
            Opens::Agent(prompted) => Some(&prompted.argv),
        }
    }

    #[must_use]
    pub fn runs(&self) -> Runs {
        match self.argv() {
            None => Runs::Shell,
            Some(argv) => Runs::Command(argv.line.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompted {
    harness: Harness,
    words: String,
    argv: Argv,
}

impl Prompted {
    pub fn of_api(api::Prompted { harness, words }: api::Prompted) -> Result<Prompted, String> {
        let harness = Harness::said(Some(harness))?;
        if words.trim().is_empty() {
            return Err("an agent is asked for with no words".to_owned());
        }
        let argv = Argv::on_words(harness, words.clone(), Access::Unprompted)?;
        Ok(Prompted {
            harness,
            words,
            argv,
        })
    }

    #[must_use]
    pub fn to_api(&self) -> api::Prompted {
        api::Prompted {
            harness: self.harness.to_api().into(),
            words: self.words.clone(),
        }
    }

    #[must_use]
    pub fn harness(&self) -> Harness {
        self.harness
    }

    #[must_use]
    pub fn argv(&self) -> &Argv {
        &self.argv
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access<'a> {
    Prompted(&'a [&'a str]),
    Unprompted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Argv {
    words: Vec<String>,
    line: Line,
}

impl Argv {
    pub fn parse(words: Vec<String>) -> Result<Argv, String> {
        match words.first() {
            None => return Err("an argv names no program".to_owned()),
            Some(program) if program.is_empty() => {
                return Err("an argv names its program with an empty word".to_owned());
            }
            Some(_) => {}
        }
        let line = Line::parse(&quoted(&words))?;
        Ok(Argv { words, line })
    }

    #[must_use]
    pub fn bare(harness: Harness) -> Argv {
        let program = harness.program();
        Argv {
            words: vec![program.to_owned()],
            line: Line(program.to_owned()),
        }
    }

    pub fn on_words(harness: Harness, words: String, access: Access<'_>) -> Result<Argv, String> {
        let mut command = vec![harness.program().to_owned()];
        match access {
            Access::Unprompted => {
                if let Some(flag) = harness.skip_permissions() {
                    command.push(flag.to_owned());
                }
            }
            Access::Prompted(files) => {
                if harness == Harness::ClaudeCode {
                    let rules: Vec<String> =
                        files.iter().filter_map(|file| read_rule(file)).collect();
                    if !rules.is_empty() {
                        command.push("--allowedTools".to_owned());
                        command.extend(rules);
                    }
                }
            }
        }
        match harness {
            Harness::ClaudeCode | Harness::Pi | Harness::Codex => command.push("--".to_owned()),
            Harness::Antigravity => command.push("-i".to_owned()),
        }
        command.push(words);
        Argv::parse(command)
    }

    pub fn of_api(argv: api::Argv) -> Result<Argv, String> {
        Argv::parse(argv.words)
    }

    #[must_use]
    pub fn to_api(&self) -> api::Argv {
        api::Argv {
            words: self.words.clone(),
        }
    }

    #[must_use]
    pub fn words(&self) -> &[String] {
        &self.words
    }

    #[must_use]
    pub fn program(&self) -> &str {
        &self.words[0]
    }

    #[must_use]
    pub fn args(&self) -> &[String] {
        &self.words[1..]
    }
}

#[must_use]
pub fn quoted(argv: &[String]) -> String {
    let plain = |word: &str| {
        let safe = |byte: u8| byte.is_ascii_alphanumeric() || b"-_./=:,+@%".contains(&byte);
        !word.is_empty() && word.bytes().all(safe)
    };
    let words = argv.iter().map(|word| {
        if plain(word) {
            word.clone()
        } else {
            format!("'{}'", word.replace('\'', r"'\''"))
        }
    });
    words.collect::<Vec<String>>().join(" ")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line(String);

impl Line {
    pub fn parse(text: &str) -> Result<Line, String> {
        if text.trim().is_empty() {
            return Err("a command line is blank".to_owned());
        }
        if text.len() > LINE_BYTES_MAX {
            return Err(format!(
                "a command line is longer than {LINE_BYTES_MAX} bytes"
            ));
        }
        if text
            .chars()
            .any(|char| char.is_control() && !matches!(char, '\n' | '\t'))
        {
            return Err("a command line holds a control character".to_owned());
        }
        Ok(Line(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session(String);

impl Session {
    pub fn parse(text: &str) -> Result<Session, String> {
        if text.is_empty() || text.len() > SESSION_BYTES_MAX {
            return Err(format!(
                "an agent's session is 1 to {SESSION_BYTES_MAX} bytes"
            ));
        }
        if !text.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(format!(
                "the agent's session {text:?} holds more than letters and marks"
            ));
        }
        if text.starts_with('-') {
            return Err(format!("the agent's session {text:?} reads as an option"));
        }
        Ok(Session(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout(Option<Laid>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutRef<'a>(Option<&'a Laid>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Laid {
    tabs: Vec<Tab>,
    active: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    tree: Tree<View>,
    focus: Focus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arranged {
    Tabs,
    Panes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Last(ViewId),
    Full(ViewId),
}

impl Focus {
    #[must_use]
    pub fn view(self) -> ViewId {
        match self {
            Focus::Last(view) | Focus::Full(view) => view,
        }
    }

    fn full(self) -> Option<ViewId> {
        match self {
            Focus::Full(full) => Some(full),
            Focus::Last(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitAt {
    pub at: ViewId,
    pub towards: Towards,
}

impl SplitAt {
    #[must_use]
    pub fn placed(self) -> Placed {
        Placed::Beside {
            at: self.at,
            towards: self.towards,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placed {
    Alone,
    Beside { at: ViewId, towards: Towards },
    Tab,
}

#[must_use]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Closed {
    Last,
    Kept { laid: Laid, heir: ViewId },
}

pub struct KeptTab {
    pub preorder: Vec<Preordered<View>>,
    pub focus: Focus,
}

impl Tab {
    fn read(KeptTab { preorder, focus }: KeptTab) -> Result<Tab, String> {
        if preorder.is_empty() {
            return Err("a tab holds no view, and so is kept as no tab".to_owned());
        }
        let tree = Tree::of_preorder(preorder)?;
        match focus {
            Focus::Last(last) => {
                if !tree.holds(last) {
                    return Err(format!("the tab holds no view {last} to focus"));
                }
            }
            Focus::Full(full) => fills(&tree, full)?,
        }
        Ok(Tab { tree, focus })
    }

    fn one(view: View) -> Tab {
        let focus = Focus::Last(view.id());
        Tab {
            tree: Tree::one(view),
            focus,
        }
    }

    #[must_use]
    pub fn tree(&self) -> &Tree<View> {
        &self.tree
    }

    #[must_use]
    pub fn focus(&self) -> ViewId {
        self.focus.view()
    }

    #[must_use]
    pub fn shown(&self) -> Focus {
        self.focus
    }

    #[must_use]
    pub fn full(&self) -> Option<ViewId> {
        self.focus.full()
    }

    #[expect(
        clippy::len_without_is_empty,
        reason = "a tab always holds at least one view"
    )]
    #[must_use]
    pub fn len(&self) -> usize {
        self.tree.len()
    }

    #[must_use]
    pub fn holds(&self, view: ViewId) -> bool {
        self.tree.holds(view)
    }

    pub fn views(&self) -> impl Iterator<Item = &View> {
        self.tree.leaves()
    }

    #[must_use]
    pub fn to_listed(&self) -> api::ListedTab {
        api::ListedTab {
            views: self.tree.views().into_iter().map(ViewId::get).collect(),
        }
    }

    #[must_use]
    pub fn to_api(&self) -> api::LaidTab {
        api::LaidTab {
            views: self.tree.views().into_iter().map(ViewId::get).collect(),
            focus: self.focus().get(),
            full: self.full().is_some(),
        }
    }

    fn unfilled(&mut self) {
        self.focus = Focus::Last(self.focus.view());
    }

    fn refilled(&mut self, slots: &mut impl Iterator<Item = View>) {
        let before = self.tree.views();
        let focused_at = before.iter().position(|view| *view == self.focus());
        let focused_at = focused_at.expect("a tab focuses a view of its own");
        let preorder = self.tree.preorder().into_iter().map(|node| match node {
            Preordered::Split { towards, share } => Preordered::Split { towards, share },
            Preordered::View(_) => {
                Preordered::View(slots.next().expect("the views wanted fill every slot"))
            }
        });
        self.tree = Tree::of_preorder(preorder.collect()).expect("a tab refilled keeps its shape");
        let after = self.tree.views();
        assert_eq!(after.len(), before.len(), "a tab refilled keeps its size");
        let (mut was, mut is) = (before, after.clone());
        was.sort_unstable();
        is.sort_unstable();
        if was != is {
            let focus = self.focus();
            let kept = if self.holds(focus) {
                focus
            } else {
                after[focused_at]
            };
            self.focus = Focus::Last(kept);
        }
        assert!(
            self.holds(self.focus()),
            "a tab refilled focuses a view of its own"
        );
    }

    fn focused(&mut self, view: ViewId) {
        assert!(self.holds(view), "view {view} is focused in its own tab");
        if self.focus.full() != Some(view) {
            self.focus = Focus::Last(view);
        }
    }
}

impl Laid {
    pub fn read(tabs: Vec<KeptTab>, active: usize) -> Result<Laid, String> {
        if tabs.is_empty() {
            return Err("a layout holds no tab, and so is kept as no layout".to_owned());
        }
        let count = tabs.len();
        if active >= count {
            return Err(format!(
                "the layout holds {count} tabs, and no tab {active}"
            ));
        }
        let tabs: Vec<Tab> = tabs.into_iter().map(Tab::read).collect::<Result<_, _>>()?;
        let mut seen = std::collections::BTreeSet::new();
        for view in tabs.iter().flat_map(Tab::views) {
            let id = view.id();
            if !seen.insert(id) {
                return Err(format!("view {id} is laid twice"));
            }
        }
        if seen.len() > LAYOUT_VIEWS_MAX {
            let most = LAYOUT_VIEWS_MAX;
            return Err(format!("the layout holds over {most} views"));
        }
        let laid = Laid { tabs, active };
        laid.assert_held();
        Ok(laid)
    }

    pub fn read_tabbed(
        preorder: Vec<Preordered<View>>,
        last: Option<ViewId>,
    ) -> Result<Laid, String> {
        if preorder.is_empty() {
            return Err("a layout holds no view, and so is kept as no layout".to_owned());
        }
        let tree = Tree::of_preorder(preorder)?;
        let views = tree.views();
        let active = match last {
            None => 0,
            Some(last) => views
                .iter()
                .position(|view| *view == last)
                .ok_or_else(|| format!("the layout holds no view {last} to focus"))?,
        };
        let tabs = tree
            .leaves()
            .map(|view| KeptTab {
                focus: Focus::Last(view.id()),
                preorder: vec![Preordered::View(view.clone())],
            })
            .collect();
        let laid = Laid::read(tabs, active)?;
        assert_eq!(
            laid.tabs.len(),
            views.len(),
            "a tabbed layout keeps a tab per view"
        );
        Ok(laid)
    }

    pub fn read_paned(
        preorder: Vec<Preordered<View>>,
        focus: Option<Focus>,
    ) -> Result<Laid, String> {
        let Some(first) = preorder.iter().find_map(|node| match node {
            Preordered::View(view) => Some(view.id()),
            Preordered::Split { .. } => None,
        }) else {
            return Err("a layout holds no view, and so is kept as no layout".to_owned());
        };
        let focus = focus.unwrap_or(Focus::Last(first));
        Laid::read(vec![KeptTab { preorder, focus }], 0)
    }

    fn assert_held(&self) {
        assert!(!self.tabs.is_empty(), "a layout holds a tab");
        assert!(
            self.active < self.tabs.len(),
            "a layout's active tab is one of its tabs"
        );
        for tab in &self.tabs {
            assert!(tab.holds(tab.focus()), "a tab focuses a view of its own");
            assert!(
                tab.full().is_none() || tab.len() > 1,
                "a tab of one view shows it whole already"
            );
        }
    }

    pub fn joined(&self, other: &Laid) -> Result<Laid, String> {
        let tabs: Vec<Tab> = self.tabs.iter().chain(&other.tabs).cloned().collect();
        let both = self.len() + other.len();
        if both > LAYOUT_VIEWS_MAX {
            let most = LAYOUT_VIEWS_MAX;
            return Err(format!("the layouts joined hold over {most} views"));
        }
        let joined = Laid {
            tabs,
            active: self.active,
        };
        joined.assert_held();
        assert_eq!(
            joined.len(),
            both,
            "a joined layout holds both layouts' views"
        );
        assert_eq!(
            joined.last_focus(),
            self.last_focus(),
            "a joined layout keeps the focus of the first"
        );
        Ok(joined)
    }

    #[must_use]
    pub fn as_layout(&self) -> LayoutRef<'_> {
        LayoutRef(Some(self))
    }

    #[must_use]
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    #[must_use]
    pub fn active(&self) -> usize {
        self.active
    }

    #[must_use]
    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    #[must_use]
    pub fn tab_at(&self, view: ViewId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.holds(view))
    }

    #[must_use]
    pub fn tab_of(&self, view: ViewId) -> Option<&Tab> {
        self.tab_at(view).map(|at| &self.tabs[at])
    }

    fn tab_mut(&mut self, view: ViewId) -> Option<&mut Tab> {
        let at = self.tab_at(view)?;
        Some(&mut self.tabs[at])
    }

    #[must_use]
    pub fn grouped(&self) -> Grouped {
        Grouped::of_tabs(self.tabs.iter().map(Tab::len)).expect("a layout holds a tab")
    }

    #[must_use]
    pub fn full(&self) -> Option<ViewId> {
        self.active_tab().full()
    }

    #[must_use]
    pub fn full_in_tab_of(&self, view: ViewId) -> Option<ViewId> {
        let full = self.tab_of(view)?.full();
        if let Some(full) = full {
            assert_eq!(
                self.tab_at(full),
                self.tab_at(view),
                "view {full} fills the tab of view {view}"
            );
        }
        full
    }

    #[must_use]
    pub fn last_focus(&self) -> ViewId {
        self.active_tab().focus()
    }

    #[expect(
        clippy::len_without_is_empty,
        reason = "a laid layout always holds at least one view"
    )]
    #[must_use]
    pub fn len(&self) -> usize {
        self.tabs.iter().map(Tab::len).sum()
    }

    pub fn views(&self) -> impl Iterator<Item = &View> {
        self.tabs.iter().flat_map(Tab::views)
    }

    pub fn terminals(&self) -> impl Iterator<Item = &Terminal> {
        self.views().filter_map(View::terminal)
    }

    #[must_use]
    pub fn get(&self, view: ViewId) -> Option<&View> {
        self.tab_of(view)?.tree.get(view)
    }

    #[must_use]
    pub fn holds(&self, view: ViewId) -> bool {
        self.tab_at(view).is_some()
    }

    #[must_use]
    pub fn beside(&self, view: ViewId, direction: layout::Direction, size: Size) -> Option<ViewId> {
        let tab = self.tab_of(view).expect("a view stepped from is laid");
        tab.tree.neighbour(view, direction, size)
    }

    #[must_use]
    pub fn in_order(&self, view: ViewId, order: layout::Order) -> Option<ViewId> {
        let tab = self.tab_of(view).expect("a view stepped from is laid");
        tab.tree.in_order(view, order)
    }

    #[must_use]
    pub fn tab_in_order(&self, from: ViewId, order: layout::Order) -> Option<ViewId> {
        let at = self.tab_at(from).expect("a view stepped from is laid");
        let count = self.tabs.len();
        (count > 1).then(|| self.tabs[order.stepped(at, count)].focus())
    }

    #[must_use]
    pub fn heir(&self, view: ViewId) -> Option<ViewId> {
        let at = self.tab_at(view).expect("a view with an heir is laid");
        let tab = &self.tabs[at];
        if tab.len() > 1 {
            return tab.tree.heir(view);
        }
        let next = if at + 1 < self.tabs.len() {
            Some(at + 1)
        } else {
            at.checked_sub(1)
        };
        next.map(|next| self.tabs[next].focus())
    }

    #[must_use]
    pub fn room_for(&self, new: ViewId, beside: Option<ViewId>, size: Size) -> Option<SplitAt> {
        assert!(
            !self.holds(new),
            "view {new} is placed in a layout that holds it"
        );
        let tab = match beside {
            Some(beside) => self.tab_of(beside)?,
            None => self.active_tab(),
        };
        let at = beside.unwrap_or_else(|| tab.tree.largest(size).0);
        let rects = tab.tree.rects(size);
        let (_, rect) = rects.iter().find(|(view, _)| *view == at)?;
        let towards = rect.longer();
        let mut ways = [towards, towards.across()].into_iter();
        let towards = ways.find(|towards| self.room_towards(at, *towards, new, size))?;
        Some(SplitAt { at, towards })
    }

    #[must_use]
    pub fn room_towards(&self, at: ViewId, towards: Towards, new: ViewId, size: Size) -> bool {
        self.tab_of(at)
            .is_some_and(|tab| tab.tree.room(at, towards, new, size).is_some())
    }

    #[must_use]
    pub fn fitted(&self, size: Size) -> Size {
        let fitted = self
            .tabs
            .iter()
            .map(|tab| tab.tree.fitted(size).get())
            .fold(size.get(), |(columns, rows), (tab_columns, tab_rows)| {
                (columns.max(tab_columns), rows.max(tab_rows))
            });
        let (columns, rows) = fitted;
        Size::of(columns.into(), rows.into()).expect("a size fitted to tabs is a size")
    }

    #[must_use]
    pub fn rects(&self, size: Size) -> (Size, Vec<(&View, Rect)>) {
        let fitted = self.fitted(size);
        let laid_out: Vec<(&View, Rect)> = self
            .tabs
            .iter()
            .flat_map(|tab| tab.tree.laid(fitted))
            .collect();
        assert_eq!(
            laid_out.len(),
            self.len(),
            "a layout lays out each of its views"
        );
        (fitted, laid_out)
    }

    #[must_use]
    pub fn sized(&self, size: Size) -> (Size, Vec<(&View, Size)>) {
        let fitted = self.fitted(size);
        let mut sized: Vec<(&View, Size)> = Vec::with_capacity(self.len());
        for tab in &self.tabs {
            let whole = fitted;
            for (view, rect) in tab.tree.laid(fitted) {
                let shown = if tab.full() == Some(view.id()) {
                    Rect::whole(whole)
                } else {
                    rect
                };
                let inner = shown.inner();
                let ((columns, rows), (columns_fitted, rows_fitted)) = (inner.get(), whole.get());
                let id = view.id();
                assert!(
                    columns + 2 * FRAME_CELLS <= columns_fitted,
                    "view {id} fits its width"
                );
                assert!(
                    rows + 2 * FRAME_CELLS <= rows_fitted,
                    "view {id} fits its height"
                );
                sized.push((view, inner));
            }
        }
        (fitted, sized)
    }

    #[must_use]
    pub fn resizes(&self, view: ViewId, sides: Sides, growth: layout::Growth, size: Size) -> bool {
        self.clone().resized(view, sides, growth, size).is_ok()
    }

    pub(super) fn terminal_mut(&mut self, terminal: TerminalViewId) -> &mut Terminal {
        let tab = self
            .tab_mut(terminal.view())
            .expect("its layout holds the terminal");
        match tab
            .tree
            .get_mut(terminal.view())
            .expect("its tab holds the terminal")
        {
            View::Terminal(held) => held,
            View::Welcome(_) | View::Review(_) | View::Findings(_) | View::Dashboard(_) => {
                unreachable!("terminal {terminal} is made only as a terminal")
            }
        }
    }

    pub(super) fn first(view: View) -> Laid {
        let first = Laid {
            tabs: vec![Tab::one(view)],
            active: 0,
        };
        assert_eq!(first.len(), 1, "a first layout holds its one view");
        first
    }

    fn room_left(&self) -> Result<(), String> {
        if self.len() >= LAYOUT_VIEWS_MAX {
            let most = LAYOUT_VIEWS_MAX;
            return Err(format!("the layout holds {most} views, as many as it may"));
        }
        Ok(())
    }

    pub(super) fn opened(&mut self, view: View, placed: SplitAt, size: Size) -> Result<(), String> {
        let SplitAt { at, towards } = placed;
        let id = view.id();
        let count = self.len();
        self.room_left()?;
        let Some(tab) = self.tab_mut(at) else {
            return Err(format!("the layout holds no view {at}"));
        };
        if tab.tree.room(at, towards, id, size).is_none() {
            return Err(format!("view {at} has no room for another beside it"));
        }
        tab.tree.split(at, towards, view, size);
        tab.unfilled();
        assert!(self.holds(id), "view {id} is in the layout it opened in");
        assert_eq!(self.len(), count + 1, "a layout opens one view at a time");
        Ok(())
    }

    pub(super) fn opened_tab(&mut self, view: View) -> Result<(), String> {
        let id = view.id();
        let (count, tabs) = (self.len(), self.tabs.len());
        self.room_left()?;
        self.tabs.insert(self.active + 1, Tab::one(view));
        assert!(self.holds(id), "view {id} is in the layout it opened in");
        assert_eq!(self.len(), count + 1, "a layout opens one view at a time");
        assert_eq!(
            self.tabs.len(),
            tabs + 1,
            "a view opened in a tab adds a tab"
        );
        Ok(())
    }

    pub(super) fn closed(mut self, view: ViewId) -> Closed {
        let at = self.tab_at(view).expect("a closed view is laid");
        let heir = self.heir(view);
        if self.tabs[at].len() == 1 {
            if self.tabs.len() == 1 {
                return Closed::Last;
            }
            self.tabs.remove(at);
            if self.active > at || self.active == self.tabs.len() {
                self.active -= 1;
            }
        } else {
            let tab = &mut self.tabs[at];
            match tab.tree.remove(view) {
                Removed::Last => unreachable!("a tab of more than one view keeps one"),
                Removed::Out { heir, .. } => {
                    if tab.focus() == view {
                        tab.focus = Focus::Last(heir);
                    } else if tab.len() == 1 {
                        tab.unfilled();
                    }
                }
            }
        }
        let heir = heir.expect("a layout that keeps a view has an heir");
        assert!(!self.holds(view), "view {view} left its layout");
        assert!(self.holds(heir), "view {heir} took the room of view {view}");
        self.assert_held();
        Closed::Kept { laid: self, heir }
    }

    pub(super) fn focused(&mut self, view: ViewId) {
        let at = self.tab_at(view).expect("a focused view is laid");
        self.tabs[at].focused(view);
        self.active = at;
        assert_eq!(
            self.last_focus(),
            view,
            "view {view} is its layout's last focus"
        );
    }

    pub(super) fn filled(&mut self, full: Option<ViewId>) -> Result<(), String> {
        match full {
            None => self.tabs[self.active].unfilled(),
            Some(full) => {
                let Some(at) = self.tab_at(full) else {
                    return Err(format!("the layout holds no view {full}"));
                };
                fills(&self.tabs[at].tree, full)?;
                self.tabs[at].focus = Focus::Full(full);
                self.active = at;
            }
        }
        assert_eq!(
            self.full(),
            full,
            "a layout is filled by the view it was asked to be"
        );
        Ok(())
    }

    pub(super) fn arranged_as(&mut self, arranged: Arranged) {
        let last_focus = self.last_focus();
        let count = self.len();
        let tabs = std::mem::take(&mut self.tabs);
        self.tabs = match arranged {
            Arranged::Tabs => tabs
                .into_iter()
                .flat_map(|tab| {
                    let leaves: Vec<View> = tab.tree.leaves().cloned().collect();
                    leaves.into_iter().map(Tab::one)
                })
                .collect(),
            Arranged::Panes => {
                let mut trees = tabs.into_iter().map(|tab| tab.tree);
                let first = trees.next().expect("a layout holds a tab");
                let (tree, _) = trees.fold((first, 1_u32), |(tree, held), next| {
                    let held = held + 1;
                    let share = SHARES / held * (held - 1);
                    (Tree::beside(&tree, &next, Towards::Right, share), held)
                });
                vec![Tab {
                    tree,
                    focus: Focus::Last(last_focus),
                }]
            }
        };
        self.active = self
            .tab_at(last_focus)
            .expect("a layout arranged anew keeps its views");
        self.assert_held();
        assert_eq!(self.len(), count, "a layout arranged anew keeps its views");
        assert_eq!(
            self.last_focus(),
            last_focus,
            "a layout arranged anew keeps its last focus"
        );
        assert!(
            self.full().is_none(),
            "a layout arranged anew is filled by no view"
        );
    }

    pub(super) fn resized(
        &mut self,
        view: ViewId,
        sides: Sides,
        growth: layout::Growth,
        size: Size,
    ) -> Result<(), String> {
        let Some(tab) = self.tab_mut(view) else {
            return Err(format!("the layout holds no view {view}"));
        };
        if tab.full().is_some() {
            return Err("a tab one view fills is resized by none".to_owned());
        }
        if !tab.tree.resize(view, sides, growth, size) {
            return Err(format!("no border of view {view} moves that way"));
        }
        Ok(())
    }

    pub(super) fn swapped(&mut self, one: ViewId, other: ViewId) -> Result<(), String> {
        let Some(tab) = self.tab_mut(one) else {
            return Err(format!("the layout holds no view {one}"));
        };
        if !tab.holds(other) {
            return Err(format!("views {one} and {other} are in two tabs"));
        }
        if tab.full().is_some() {
            return Err("a tab one view fills moves none of them".to_owned());
        }
        tab.tree.swap(one, other);
        Ok(())
    }

    pub(super) fn reordered(&mut self, views: &[ViewId]) -> Result<(), String> {
        let laid: Vec<ViewId> = self.views().map(layout::Leaf::id).collect();
        let (mut held, mut asked) = (laid, views.to_vec());
        held.sort_unstable();
        asked.sort_unstable();
        if held != asked {
            return Err("the views asked for are not the views laid".to_owned());
        }
        assert!(
            held.windows(2).all(|pair| pair[0] < pair[1]),
            "a layout lays no view twice"
        );
        let shown = self.last_focus();
        let count = self.tabs.len();
        let mut taken: std::collections::BTreeMap<ViewId, View> =
            self.views().map(|view| (view.id(), view.clone())).collect();
        let mut slots = views.iter().map(|id| {
            let view = taken.remove(id);
            view.expect("each view wanted is laid once")
        });
        for tab in &mut self.tabs {
            tab.refilled(&mut slots);
        }
        assert!(slots.next().is_none(), "every view wanted is laid");
        assert!(taken.is_empty(), "every view laid is laid again");
        self.active = self
            .tab_at(shown)
            .expect("a layout reordered keeps its views");
        self.tabs[self.active].focused(shown);
        self.assert_held();
        assert_eq!(self.tabs.len(), count, "a layout reordered keeps its tabs");
        assert_eq!(
            self.last_focus(),
            shown,
            "a layout reordered keeps what it shows"
        );
        assert!(
            self.views().map(View::id).eq(views.iter().copied()),
            "the views are laid as asked"
        );
        Ok(())
    }
}

impl<'a> LayoutRef<'a> {
    pub const EMPTY: LayoutRef<'static> = LayoutRef(None);

    #[must_use]
    pub fn laid(self) -> Option<&'a Laid> {
        self.0
    }

    #[must_use]
    pub fn tabs(self) -> &'a [Tab] {
        self.0.map_or(&[], Laid::tabs)
    }

    #[must_use]
    pub fn grouped(self) -> Option<Grouped> {
        self.0.map(Laid::grouped)
    }

    #[must_use]
    pub fn full(self) -> Option<ViewId> {
        self.0.and_then(Laid::full)
    }

    #[must_use]
    pub fn full_in_tab_of(self, view: ViewId) -> Option<ViewId> {
        self.0.and_then(|laid| laid.full_in_tab_of(view))
    }

    #[must_use]
    pub fn tab_at(self, view: ViewId) -> Option<usize> {
        self.0.and_then(|laid| laid.tab_at(view))
    }

    #[must_use]
    pub fn last_focus(self) -> Option<ViewId> {
        self.0.map(Laid::last_focus)
    }

    #[must_use]
    pub fn len(self) -> usize {
        self.0.map_or(0, Laid::len)
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.0.is_none()
    }

    pub fn views(self) -> impl Iterator<Item = &'a View> {
        self.0.into_iter().flat_map(Laid::views)
    }

    pub fn terminals(self) -> impl Iterator<Item = &'a Terminal> {
        self.views().filter_map(View::terminal)
    }

    #[must_use]
    pub fn holds(self, view: ViewId) -> bool {
        self.0.is_some_and(|laid| laid.holds(view))
    }

    #[must_use]
    pub fn beside(self, view: ViewId, direction: layout::Direction, size: Size) -> Option<ViewId> {
        self.0?.beside(view, direction, size)
    }

    #[must_use]
    pub fn room_for(self, new: ViewId, beside: Option<ViewId>, size: Size) -> Option<SplitAt> {
        self.0?.room_for(new, beside, size)
    }

    #[must_use]
    pub fn room_towards(self, at: ViewId, towards: Towards, new: ViewId, size: Size) -> bool {
        self.0
            .is_some_and(|laid| laid.room_towards(at, towards, new, size))
    }

    #[must_use]
    pub fn rects(self, size: Size) -> (Size, Vec<(&'a View, Rect)>) {
        match self.0 {
            Some(laid) => laid.rects(size),
            None => (size, Vec::new()),
        }
    }

    #[must_use]
    pub fn sized(self, size: Size) -> (Size, Vec<(&'a View, Size)>) {
        match self.0 {
            Some(laid) => laid.sized(size),
            None => (size, Vec::new()),
        }
    }

    #[must_use]
    pub fn resizes(self, view: ViewId, sides: Sides, growth: layout::Growth, size: Size) -> bool {
        self.0
            .is_some_and(|laid| laid.resizes(view, sides, growth, size))
    }
}

impl Layout {
    #[must_use]
    pub fn of(laid: Option<Laid>) -> Layout {
        Layout(laid)
    }

    pub fn joined(self, other: Layout) -> Result<Layout, String> {
        match (self.0, other.0) {
            (Some(one), Some(other)) => one.joined(&other).map(|laid| Layout(Some(laid))),
            (Some(one), None) => Ok(Layout(Some(one))),
            (None, other) => Ok(Layout(other)),
        }
    }

    #[must_use]
    pub fn as_ref(&self) -> LayoutRef<'_> {
        LayoutRef(self.0.as_ref())
    }

    #[must_use]
    pub fn laid(&self) -> Option<&Laid> {
        self.0.as_ref()
    }

    #[must_use]
    pub fn into_laid(self) -> Option<Laid> {
        self.0
    }

    pub(super) fn laid_mut(&mut self) -> Option<&mut Laid> {
        self.0.as_mut()
    }

    #[must_use]
    pub fn tabs(&self) -> &[Tab] {
        self.as_ref().tabs()
    }

    #[must_use]
    pub fn grouped(&self) -> Option<Grouped> {
        self.as_ref().grouped()
    }

    #[must_use]
    pub fn full(&self) -> Option<ViewId> {
        self.as_ref().full()
    }

    #[must_use]
    pub fn last_focus(&self) -> Option<ViewId> {
        self.as_ref().last_focus()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.as_ref().len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.as_ref().is_empty()
    }

    pub fn views(&self) -> impl Iterator<Item = &View> {
        self.as_ref().views()
    }

    pub fn terminals(&self) -> impl Iterator<Item = &Terminal> {
        self.as_ref().terminals()
    }

    #[must_use]
    pub fn holds(&self, view: ViewId) -> bool {
        self.as_ref().holds(view)
    }

    #[must_use]
    pub fn beside(&self, view: ViewId, direction: layout::Direction, size: Size) -> Option<ViewId> {
        self.as_ref().beside(view, direction, size)
    }

    #[must_use]
    pub fn room_for(&self, new: ViewId, beside: Option<ViewId>, size: Size) -> Option<SplitAt> {
        self.as_ref().room_for(new, beside, size)
    }

    #[must_use]
    pub fn room_towards(&self, at: ViewId, towards: Towards, new: ViewId, size: Size) -> bool {
        self.as_ref().room_towards(at, towards, new, size)
    }

    #[must_use]
    pub fn rects(&self, size: Size) -> (Size, Vec<(&View, Rect)>) {
        self.as_ref().rects(size)
    }

    #[must_use]
    pub fn sized(&self, size: Size) -> (Size, Vec<(&View, Size)>) {
        self.as_ref().sized(size)
    }

    #[must_use]
    pub fn resizes(&self, view: ViewId, sides: Sides, growth: layout::Growth, size: Size) -> bool {
        self.as_ref().resizes(view, sides, growth, size)
    }

    pub(super) fn first(view: View) -> Layout {
        Layout(Some(Laid::first(view)))
    }

    pub(super) fn opened(&mut self, view: View, placed: Placed, size: Size) -> Result<(), String> {
        let id = view.id();
        let count = self.len();
        match (&mut self.0, placed) {
            (None, Placed::Alone | Placed::Tab) => {
                self.0 = Some(Laid::first(view));
            }
            (None, Placed::Beside { at, .. }) => {
                return Err(format!("the layout is empty, and so holds no view {at}"));
            }
            (Some(_), Placed::Alone) => {
                return Err("the layout holds views already".to_owned());
            }
            (Some(laid), Placed::Beside { at, towards }) => {
                laid.opened(view, SplitAt { at, towards }, size)?;
            }
            (Some(laid), Placed::Tab) => laid.opened_tab(view)?,
        }
        assert!(self.holds(id), "view {id} is in the layout it opened in");
        assert_eq!(self.len(), count + 1, "a layout opens one view at a time");
        Ok(())
    }

    pub(super) fn closed(&mut self, view: ViewId) -> Option<ViewId> {
        let laid = self.0.take().expect("a closed view is in the layout");
        let heir = match laid.closed(view) {
            Closed::Last => None,
            Closed::Kept { laid, heir } => {
                self.0 = Some(laid);
                Some(heir)
            }
        };
        assert!(!self.holds(view), "view {view} left its layout");
        assert_eq!(
            self.is_empty(),
            heir.is_none(),
            "a layout empties if and only if its last view closed"
        );
        heir
    }

    pub(super) fn focused(&mut self, view: ViewId) {
        self.0
            .as_mut()
            .expect("a focused view is in the layout")
            .focused(view);
    }

    pub(super) fn filled(&mut self, full: Option<ViewId>) -> Result<(), String> {
        match &mut self.0 {
            None => match full {
                None => Ok(()),
                Some(full) => Err(format!("the layout is empty, and so holds no view {full}")),
            },
            Some(laid) => laid.filled(full),
        }
    }

    pub(super) fn reordered(&mut self, views: &[ViewId]) -> Result<(), String> {
        match &mut self.0 {
            None if views.is_empty() => Ok(()),
            None => Err("the layout is empty, and so holds no view to reorder".to_owned()),
            Some(laid) => laid.reordered(views),
        }
    }

    pub(super) fn arranged_as(&mut self, arranged: Arranged) -> Result<(), String> {
        let Some(laid) = &mut self.0 else {
            return Err("an empty layout is shown neither as tabs nor as panes".to_owned());
        };
        laid.arranged_as(arranged);
        Ok(())
    }
}

fn fills(tree: &Tree<View>, full: ViewId) -> Result<(), String> {
    if !tree.holds(full) {
        return Err(format!("the layout holds no view {full}"));
    }
    if tree.len() == 1 {
        return Err("a tab of one view shows it whole already".to_owned());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grouped {
    Lone,
    Tabs,
    Panes,
    Mixed,
}

impl Grouped {
    pub fn of_tabs(tabs: impl ExactSizeIterator<Item = usize>) -> Option<Grouped> {
        let count = tabs.len();
        let mut single = true;
        for views in tabs {
            assert!(views > 0, "a tab holds a view");
            single &= views == 1;
        }
        match count {
            0 => None,
            1 if single => Some(Grouped::Lone),
            1 => Some(Grouped::Panes),
            _ if single => Some(Grouped::Tabs),
            _ => Some(Grouped::Mixed),
        }
    }

    #[must_use]
    pub fn is(self, arranged: Arranged) -> bool {
        matches!(
            (self, arranged),
            (Grouped::Lone, _)
                | (Grouped::Tabs, Arranged::Tabs)
                | (Grouped::Panes, Arranged::Panes)
        )
    }
}

impl Arranged {
    pub fn said(said: i32) -> Result<Arranged, String> {
        match api::Arrangement::try_from(said) {
            Ok(api::Arrangement::Tabs) => Ok(Arranged::Tabs),
            Ok(api::Arrangement::Panes) => Ok(Arranged::Panes),
            Ok(api::Arrangement::Unspecified) | Err(_) => {
                Err("it says neither tabs nor panes".to_owned())
            }
        }
    }

    #[must_use]
    pub fn to_api(self) -> api::Arrangement {
        match self {
            Arranged::Tabs => api::Arrangement::Tabs,
            Arranged::Panes => api::Arrangement::Panes,
        }
    }
}

fn read_rule(file: &str) -> Option<String> {
    let mut rule = String::from("Read(/");
    let mut inside = true;
    for c in file.chars() {
        match c {
            '?' => return None,
            ' ' | ',' if !inside => return None,
            c if c.is_control() => return None,
            '(' => inside = true,
            ')' => inside = false,
            '*' | '[' | ']' => rule.push('\\'),
            '\\' => rule.push_str(r"\\\"),
            _ => {}
        }
        rule.push(c);
    }
    rule.push(')');
    Some(rule)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_s_session_is_one_word_that_reads_as_no_option() {
        assert_eq!(Session::parse("7c22-ab").unwrap().as_str(), "7c22-ab");
        for refused in ["", "-7c22", "--debug", "7c22 ab", "7c22\n"] {
            assert!(Session::parse(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_bare_agent_is_the_argv_its_program_alone_parses_to() {
        for harness in Harness::ALL {
            let alone = Argv::parse(vec![harness.program().to_owned()]).unwrap();
            assert_eq!(Argv::bare(harness), alone);
            assert_eq!(Argv::bare(harness).words(), [harness.program()]);
        }
    }

    #[test]
    fn an_agent_is_let_read_the_file_by_a_rule_that_names_it_alone() {
        for (file, rule) in [
            ("/w/plan.md", "Read(//w/plan.md)"),
            ("/w/My Plan (v2).md", "Read(//w/My Plan (v2).md)"),
            ("/w/a, b.md", "Read(//w/a, b.md)"),
            ("/w/b{a,c}.md", "Read(//w/b{a,c}.md)"),
            ("/w/[draft] a*.md", r"Read(//w/\[draft\] a\*.md)"),
            (r"/w/back\slash.md", r"Read(//w/back\\\\slash.md)"),
        ] {
            let prompt = format!("Tackle {file}");
            let command = ["claude", "--allowedTools", rule, "--", prompt.as_str()];
            assert_eq!(
                Argv::on_words(
                    Harness::ClaudeCode,
                    prompt.clone(),
                    Access::Prompted(&[file])
                )
                .unwrap()
                .words(),
                command.map(str::to_owned).to_vec(),
                "{file}"
            );
            assert_eq!(
                Argv::on_words(Harness::Pi, prompt.clone(), Access::Prompted(&[file]))
                    .unwrap()
                    .words(),
                ["pi".to_owned(), "--".to_owned(), prompt.clone()],
                "{file}"
            );
            assert_eq!(
                Argv::on_words(
                    Harness::Antigravity,
                    prompt.clone(),
                    Access::Prompted(&[file])
                )
                .unwrap()
                .words(),
                ["agy".to_owned(), "-i".to_owned(), prompt.clone()],
                "{file}"
            );
            assert_eq!(
                Argv::on_words(Harness::Codex, prompt.clone(), Access::Prompted(&[file]))
                    .unwrap()
                    .words(),
                ["codex".to_owned(), "--".to_owned(), prompt],
                "{file}"
            );
        }
        for file in [
            "/w/what?.md",
            "/w/Plan (v2) final.md",
            "/w/Plan (v2), final.md",
            "/w/two\nlines.md",
        ] {
            let prompt = format!("Tackle {file}");
            assert_eq!(
                Argv::on_words(
                    Harness::ClaudeCode,
                    prompt.clone(),
                    Access::Prompted(&[file])
                )
                .unwrap()
                .words(),
                ["claude".to_owned(), "--".to_owned(), prompt],
                "{file:?}"
            );
        }
    }

    #[test]
    fn unprompted_and_prompted_access_pin_each_harness_argv() {
        let prompt = "Tackle #1141".to_owned();
        for (harness, unprompted, prompted) in [
            (
                Harness::ClaudeCode,
                vec![
                    "claude",
                    "--dangerously-skip-permissions",
                    "--",
                    "Tackle #1141",
                ],
                vec!["claude", "--", "Tackle #1141"],
            ),
            (
                Harness::Pi,
                vec!["pi", "--", "Tackle #1141"],
                vec!["pi", "--", "Tackle #1141"],
            ),
            (
                Harness::Antigravity,
                vec![
                    "agy",
                    "--dangerously-skip-permissions",
                    "-i",
                    "Tackle #1141",
                ],
                vec!["agy", "-i", "Tackle #1141"],
            ),
            (
                Harness::Codex,
                vec![
                    "codex",
                    "--dangerously-bypass-approvals-and-sandbox",
                    "--",
                    "Tackle #1141",
                ],
                vec!["codex", "--", "Tackle #1141"],
            ),
        ] {
            assert_eq!(
                Argv::on_words(harness, prompt.clone(), Access::Unprompted)
                    .unwrap()
                    .words(),
                unprompted,
                "unprompted {harness:?}"
            );
            assert_eq!(
                Argv::on_words(harness, prompt.clone(), Access::Prompted(&[]))
                    .unwrap()
                    .words(),
                prompted,
                "prompted {harness:?}"
            );
        }
    }

    #[test]
    fn an_agent_asked_for_by_its_words_opens_as_its_command_line() {
        let asked = |harness: api::Harness, words: &str| api::Opens {
            runs: Some(api::opens::Runs::Agent(api::Prompted {
                harness: harness.into(),
                words: words.to_owned(),
            })),
        };
        for (said, harness, expected) in [
            (
                api::Harness::ClaudeCode,
                Harness::ClaudeCode,
                vec![
                    "claude",
                    "--dangerously-skip-permissions",
                    "--",
                    "Tackle #444",
                ],
            ),
            (
                api::Harness::Pi,
                Harness::Pi,
                vec!["pi", "--", "Tackle #444"],
            ),
            (
                api::Harness::Antigravity,
                Harness::Antigravity,
                vec!["agy", "--dangerously-skip-permissions", "-i", "Tackle #444"],
            ),
            (
                api::Harness::Codex,
                Harness::Codex,
                vec![
                    "codex",
                    "--dangerously-bypass-approvals-and-sandbox",
                    "--",
                    "Tackle #444",
                ],
            ),
        ] {
            let asked = asked(said, "Tackle #444");
            let opens = Opens::of_api(Some(asked.clone())).unwrap();
            let Opens::Agent(prompted) = &opens else {
                panic!("an agent opens as an agent, not {opens:?}")
            };
            assert_eq!(prompted.harness(), harness);
            assert_eq!(prompted.argv().words(), expected);
            assert_eq!(opens.argv(), Some(prompted.argv()));
            assert_eq!(
                opens.to_api(),
                asked,
                "an agent reads back as the agent asked for"
            );
            assert_eq!(opens.runs(), Runs::Command(prompted.argv().line.clone()));
        }
        let unnamed = Opens::of_api(Some(asked(api::Harness::Unspecified, "Tackle #444")));
        assert_eq!(
            unnamed,
            Err("a harness this luned does not know".to_owned())
        );
        let blank = Opens::of_api(Some(asked(api::Harness::ClaudeCode, " \n")));
        assert_eq!(blank, Err("an agent is asked for with no words".to_owned()));
    }

    #[test]
    fn an_agent_s_words_are_never_read_as_its_flags() {
        let words = "--dangerously-skip-permissions".to_owned();
        for harness in [Harness::ClaudeCode, Harness::Pi, Harness::Codex] {
            let argv = Argv::on_words(harness, words.clone(), Access::Prompted(&[])).unwrap();
            assert_eq!(argv.words(), [harness.program(), "--", words.as_str()]);
        }
        let argv =
            Argv::on_words(Harness::Antigravity, words.clone(), Access::Prompted(&[])).unwrap();
        assert_eq!(argv.words(), ["agy", "-i", words.as_str()]);
    }
}
