use lune_protocol::diff::RelativePath;
use serde::{Deserialize, Serialize};

use super::layout::{NODES_MAX, Preordered, Towards};
use super::{ASK_BY_BYTES_MAX, ASK_WHY_BYTES_MAX, AskState, AskView};
use super::{Dir, Holds, Line, Name, Project, ProjectName, Projects};
use super::{Focus, KeptTab, Laid, Layout, Worktree, WorktreeId};
use super::{LINE_BYTES_MAX, NAME_CHARS_MAX, PATH_BYTES_MAX, PROJECTS_MAX};
use super::{Role, VIEWS_MAX, WORKTREES_MAX};
use super::{Runs, Subfolder, Terminal, TerminalViewId, Used, View};

const VERSION_FIRST: u32 = SchemaVersion::V15 as u32;

const VERSION: u32 = SchemaVersion::V23 as u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum SchemaVersion {
    V15 = 15,
    V16 = 16,
    V17 = 17,
    V18 = 18,
    V19 = 19,
    V20 = 20,
    V21 = 21,
    V22 = 22,
    V23 = 23,
}

impl SchemaVersion {
    fn of(version: u32) -> Result<SchemaVersion, String> {
        match version {
            15 => Ok(SchemaVersion::V15),
            16 => Ok(SchemaVersion::V16),
            17 => Ok(SchemaVersion::V17),
            18 => Ok(SchemaVersion::V18),
            19 => Ok(SchemaVersion::V19),
            20 => Ok(SchemaVersion::V20),
            21 => Ok(SchemaVersion::V21),
            22 => Ok(SchemaVersion::V22),
            23 => Ok(SchemaVersion::V23),
            _ => {
                let read = format!("this luned reads only {VERSION_FIRST} to {VERSION}");
                Err(format!("it is of version {version}, and {read}"))
            }
        }
    }

    fn number(self) -> u32 {
        self as u32
    }

    fn allows_findings(self) -> bool {
        self.number() >= SchemaVersion::V16.number()
    }

    fn allows_dashboards(self) -> bool {
        self.number() >= SchemaVersion::V17.number()
    }

    fn allows_roles(self) -> bool {
        self.number() >= SchemaVersion::V18.number()
    }

    fn allows_git(self) -> bool {
        self.number() >= SchemaVersion::V19.number()
    }

    fn allows_ship_logs(self) -> bool {
        self.number() >= SchemaVersion::V20.number()
    }

    fn allows_asks(self) -> bool {
        self.number() >= SchemaVersion::V21.number()
    }

    fn allows_files(self) -> bool {
        self.number() >= SchemaVersion::V22.number()
    }

    fn allows_boards(self) -> bool {
        self.number() >= SchemaVersion::V23.number()
    }
}

const CHAR_BYTES_MAX: usize = 4;

const ESCAPED_BYTES_PER_BYTE: usize = 2;

const NAME_BYTES_MAX: usize = CHAR_BYTES_MAX * NAME_CHARS_MAX;

const ENTRY_BYTES_MAX: usize = ESCAPED_BYTES_PER_BYTE * (PATH_BYTES_MAX + NAME_BYTES_MAX) + 256;

const TERMINAL_BYTES_MAX: usize = ESCAPED_BYTES_PER_BYTE
    * (PATH_BYTES_MAX + LINE_BYTES_MAX + NAME_BYTES_MAX + ASK_BY_BYTES_MAX + ASK_WHY_BYTES_MAX)
    + 512;

const SPLIT_BYTES_MAX: usize = 128;

pub const FILE_BYTES_MAX: usize = 32 * 1024 * 1024;

const _: () = assert!(
    (PROJECTS_MAX + WORKTREES_MAX) * ENTRY_BYTES_MAX
        + VIEWS_MAX * TERMINAL_BYTES_MAX
        + WORKTREES_MAX * NODES_MAX * SPLIT_BYTES_MAX
        <= FILE_BYTES_MAX
);

#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    version: u32,
    projects: Vec<KeptProject>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptProject {
    id: String,
    name: String,
    dir: String,
    holds: KeptHolds,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum KeptHolds {
    Folder(KeptFolderWorktree),
    Clone(Vec<KeptCloneWorktree>),
    Git(Vec<KeptGitWorktree>),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptGitWorktree {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    folder: String,
    layout: KeptLayout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    used_millis: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptFolderWorktree {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout: Option<KeptLayout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    used_millis: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptCloneWorktree {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(rename = "worktree")]
    subfolder: String,
    layout: KeptLayout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    used_millis: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptLayout {
    tabs: Vec<KeptTabLayout>,
    #[serde(default, skip_serializing_if = "is_first")]
    active: usize,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_first(at: &usize) -> bool {
    *at == 0
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptTabLayout {
    focus: KeptFocus,
    tree: Vec<KeptNode>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum KeptFocus {
    Last(String),
    Full(String),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
enum KeptNode {
    Split(KeptSplit),
    Terminal(KeptTerminal),
    Welcome(KeptWelcome),
    Review(KeptReview),
    Findings(KeptFindings),
    Dashboard(KeptDashboard),
    File(KeptFile),
    Board(KeptBoard),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptWelcome {
    id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptReview {
    id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptFindings {
    id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptDashboard {
    id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptFile {
    id: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptBoard {
    id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptSplit {
    towards: KeptTowards,
    share: u32,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum KeptTowards {
    Right,
    Down,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptTerminal {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    folder: String,
    runs: KeptRuns,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<KeptRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ask: Option<KeptAsk>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptAsk {
    opened_by: String,
    why: String,
    state: KeptAskState,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    keep: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum KeptAskState {
    Running,
    Closing,
    Kept,
    WaitingOnUser,
    Failed,
    Unanswered,
    TakenOver,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum KeptRole {
    ProjectOrchestrator,
    MainOrchestrator,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
enum KeptRuns {
    Shell,
    Command(String),
    Unrun(String),
    ShipLog,
}

pub fn parse(text: &str) -> Result<Projects, String> {
    let Versioned { version } = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let schema = SchemaVersion::of(version)?;
    let kept: Kept = serde_json::from_str(text).map_err(|error| error.to_string())?;
    assert_eq!(kept.version, version, "a file says one version");
    bounded(schema, &kept.projects)?;
    let projects = kept.projects.into_iter().map(KeptProject::read);
    Projects::checked(projects.collect::<Result<_, String>>()?)
}

fn bounded(version: SchemaVersion, kept: &[KeptProject]) -> Result<(), String> {
    let number = version.number();
    if kept.len() > PROJECTS_MAX {
        return Err(format!("it holds over {PROJECTS_MAX} projects"));
    }
    let worktrees: usize = kept.iter().map(KeptProject::worktrees_count).sum();
    if worktrees > WORKTREES_MAX {
        return Err(format!("it holds over {WORKTREES_MAX} worktrees"));
    }
    let nodes = || kept.iter().flat_map(KeptProject::nodes);
    if nodes()
        .filter(|node| !matches!(node, KeptNode::Split(_)))
        .count()
        > VIEWS_MAX
    {
        return Err(format!("it holds over {VIEWS_MAX} views"));
    }
    if !version.allows_boards() && nodes().any(|it| matches!(it, KeptNode::Board(_))) {
        return Err(format!("it is of version {number}, which holds no board"));
    }
    if !version.allows_dashboards() && nodes().any(|it| matches!(it, KeptNode::Dashboard(_))) {
        return Err(format!(
            "it is of version {number}, which holds no dashboard"
        ));
    }
    if !version.allows_files() && nodes().any(|it| matches!(it, KeptNode::File(_))) {
        return Err(format!("it is of version {number}, which holds no file"));
    }
    if !version.allows_findings() && nodes().any(|it| matches!(it, KeptNode::Findings(_))) {
        return Err(format!(
            "it is of version {number}, which holds no findings"
        ));
    }
    let roled =
        |node: &KeptNode| matches!(node, KeptNode::Terminal(KeptTerminal { role: Some(_), .. }));
    if !version.allows_roles() && nodes().any(roled) {
        return Err(format!(
            "it is of version {number}, which holds no terminal's role"
        ));
    }
    if !version.allows_git()
        && kept
            .iter()
            .any(|project| matches!(project.holds, KeptHolds::Git(_)))
    {
        return Err(format!(
            "it is of version {number}, which holds no git clone"
        ));
    }
    let logs_ship = |node: &KeptNode| {
        matches!(
            node,
            KeptNode::Terminal(KeptTerminal {
                runs: KeptRuns::ShipLog,
                ..
            })
        )
    };
    if !version.allows_ship_logs() && nodes().any(logs_ship) {
        return Err(format!(
            "it is of version {number}, which holds no ship's log"
        ));
    }
    let asked =
        |node: &KeptNode| matches!(node, KeptNode::Terminal(KeptTerminal { ask: Some(_), .. }));
    if !version.allows_asks() && nodes().any(asked) {
        return Err(format!(
            "it is of version {number}, which holds no ask view"
        ));
    }
    Ok(())
}

impl KeptProject {
    fn worktrees_count(&self) -> usize {
        match &self.holds {
            KeptHolds::Folder(_) => 1,
            KeptHolds::Clone(rows) => rows.len(),
            KeptHolds::Git(rows) => rows.len(),
        }
    }

    fn nodes(&self) -> impl Iterator<Item = &KeptNode> {
        let (own, clone_rows, git_rows): (_, &[KeptCloneWorktree], &[KeptGitWorktree]) =
            match &self.holds {
                KeptHolds::Folder(own) => (own.layout.as_ref(), &[], &[]),
                KeptHolds::Clone(rows) => (None, rows, &[]),
                KeptHolds::Git(rows) => (None, &[], rows),
            };
        own.into_iter()
            .chain(clone_rows.iter().map(|row| &row.layout))
            .chain(git_rows.iter().map(|row| &row.layout))
            .flat_map(KeptLayout::nodes)
    }

    fn read(self) -> Result<Project, String> {
        let (id, name) = (self.id.parse()?, ProjectName::parse(&self.name)?);
        let dir = Dir::parse(&self.dir)?;
        let holds = match self.holds {
            KeptHolds::Folder(own) => Holds::Folder(own.read()?),
            KeptHolds::Clone(rows) => {
                let rows = rows.into_iter().map(KeptCloneWorktree::read);
                Holds::Clone(rows.collect::<Result<_, _>>()?)
            }
            KeptHolds::Git(rows) => {
                let rows = rows.into_iter().map(KeptGitWorktree::read);
                Holds::Git(rows.collect::<Result<_, _>>()?)
            }
        };
        Ok(Project {
            id,
            name,
            dir,
            holds,
        })
    }

    fn of(project: &Project) -> Option<KeptProject> {
        let holds = match &project.holds {
            Holds::Folder(own) => KeptHolds::Folder(KeptFolderWorktree::of(own)),
            Holds::Clone(rows) => {
                let rows = rows
                    .iter()
                    .map(|(subfolder, it)| KeptCloneWorktree::of(subfolder, it));
                KeptHolds::Clone(rows.collect())
            }
            Holds::Git(rows) => {
                let rows = rows
                    .iter()
                    .map(|(folder, it)| KeptGitWorktree::of(folder, it));
                KeptHolds::Git(rows.collect())
            }
            Holds::Scratch(_) | Holds::Visit(_) => return None,
        };
        Some(KeptProject {
            id: project.id.to_string(),
            name: project.name.as_str().to_owned(),
            dir: project.dir.0.clone(),
            holds,
        })
    }
}

fn read_worktree<L>(
    id: WorktreeId,
    name: Option<&str>,
    layout: L,
    used_millis: Option<u64>,
) -> Result<Worktree<L>, String> {
    Ok(Worktree {
        id,
        renamed: name.map(Name::parse).transpose()?,
        layout,
        used: used_millis
            .map(Used::read)
            .transpose()
            .map_err(|why| format!("worktree {id}: {why}"))?,
    })
}

impl KeptFolderWorktree {
    fn read(self) -> Result<Worktree<Layout>, String> {
        let id: WorktreeId = self.id.parse()?;
        let layout = self
            .layout
            .map(|layout| {
                layout
                    .read()
                    .map_err(|why| format!("worktree {id}'s layout: {why}"))
            })
            .transpose()?;
        read_worktree(
            id,
            self.name.as_deref(),
            Layout::of(layout),
            self.used_millis,
        )
    }

    fn of(worktree: &Worktree<Layout>) -> KeptFolderWorktree {
        KeptFolderWorktree {
            id: worktree.id.to_string(),
            name: worktree.renamed.as_ref().map(|name| name.0.clone()),
            layout: worktree.layout.laid().map(KeptLayout::of),
            used_millis: worktree.used.map(Used::millis),
        }
    }
}

impl KeptCloneWorktree {
    fn read(self) -> Result<(Subfolder, Worktree<Laid>), String> {
        let id: WorktreeId = self.id.parse()?;
        let layout = self
            .layout
            .read()
            .map_err(|why| format!("worktree {id}'s layout: {why}"))?;
        let worktree = read_worktree(id, self.name.as_deref(), layout, self.used_millis)?;
        let at = |why: String| format!("worktree {}: {why}", worktree.id);
        Ok((Subfolder::parse(&self.subfolder).map_err(at)?, worktree))
    }

    fn of(subfolder: &Subfolder, worktree: &Worktree<Laid>) -> KeptCloneWorktree {
        KeptCloneWorktree {
            id: worktree.id.to_string(),
            name: worktree.renamed.as_ref().map(|name| name.0.clone()),
            subfolder: subfolder.as_str().to_owned(),
            layout: KeptLayout::of(&worktree.layout),
            used_millis: worktree.used.map(Used::millis),
        }
    }
}

impl KeptGitWorktree {
    fn read(self) -> Result<(Dir, Worktree<Laid>), String> {
        let id: WorktreeId = self.id.parse()?;
        let layout = self
            .layout
            .read()
            .map_err(|why| format!("worktree {id}'s layout: {why}"))?;
        let worktree = read_worktree(id, self.name.as_deref(), layout, self.used_millis)?;
        let at = |why: String| format!("worktree {}: {why}", worktree.id);
        Ok((Dir::parse(&self.folder).map_err(at)?, worktree))
    }

    fn of(folder: &Dir, worktree: &Worktree<Laid>) -> KeptGitWorktree {
        KeptGitWorktree {
            id: worktree.id.to_string(),
            name: worktree.renamed.as_ref().map(|name| name.0.clone()),
            folder: folder.as_str().to_owned(),
            layout: KeptLayout::of(&worktree.layout),
            used_millis: worktree.used.map(Used::millis),
        }
    }
}

fn read_tree(tree: Vec<KeptNode>) -> Result<Vec<Preordered<View>>, String> {
    let tree = tree.into_iter().map(|node| match node {
        KeptNode::Split(KeptSplit { towards, share }) => Ok(Preordered::Split {
            towards: towards.read(),
            share,
        }),
        KeptNode::Terminal(terminal) => terminal
            .read()
            .map(|terminal| Preordered::View(View::Terminal(terminal))),
        KeptNode::Welcome(KeptWelcome { id }) => {
            id.parse().map(|id| Preordered::View(View::Welcome(id)))
        }
        KeptNode::Review(KeptReview { id }) => {
            id.parse().map(|id| Preordered::View(View::Review(id)))
        }
        KeptNode::Findings(KeptFindings { id }) => {
            id.parse().map(|id| Preordered::View(View::Findings(id)))
        }
        KeptNode::Dashboard(KeptDashboard { id }) => {
            id.parse().map(|id| Preordered::View(View::Dashboard(id)))
        }
        KeptNode::File(KeptFile { id, path }) => {
            let path = RelativePath::parse(path).map_err(|why| format!("file view {id}: {why}"))?;
            id.parse()
                .map(|id| Preordered::View(View::File { id, path }))
        }
        KeptNode::Board(KeptBoard { id }) => id.parse().map(|id| Preordered::View(View::Board(id))),
    });
    tree.collect()
}

impl KeptLayout {
    fn nodes(&self) -> impl Iterator<Item = &KeptNode> {
        self.tabs.iter().flat_map(|tab| &tab.tree)
    }

    fn read(self) -> Result<Laid, String> {
        let tabs = self.tabs.into_iter().map(|tab| {
            Ok(KeptTab {
                preorder: read_tree(tab.tree)?,
                focus: tab.focus.read()?,
            })
        });
        Laid::read(tabs.collect::<Result<_, String>>()?, self.active)
    }

    fn of(layout: &Laid) -> KeptLayout {
        let tabs = layout.tabs().iter().map(|tab| KeptTabLayout {
            focus: KeptFocus::of(tab.shown()),
            tree: tab
                .tree()
                .preorder()
                .into_iter()
                .map(|node| match node {
                    Preordered::Split { towards, share } => KeptNode::Split(KeptSplit {
                        towards: KeptTowards::of(towards),
                        share,
                    }),
                    Preordered::View(View::Terminal(terminal)) => {
                        KeptNode::Terminal(KeptTerminal::of(terminal))
                    }
                    Preordered::View(View::Welcome(id)) => {
                        KeptNode::Welcome(KeptWelcome { id: id.to_string() })
                    }
                    Preordered::View(View::Review(id)) => {
                        KeptNode::Review(KeptReview { id: id.to_string() })
                    }
                    Preordered::View(View::Findings(id)) => {
                        KeptNode::Findings(KeptFindings { id: id.to_string() })
                    }
                    Preordered::View(View::Dashboard(id)) => {
                        KeptNode::Dashboard(KeptDashboard { id: id.to_string() })
                    }
                    Preordered::View(View::File { id, path }) => KeptNode::File(KeptFile {
                        id: id.to_string(),
                        path: path.as_str().to_owned(),
                    }),
                    Preordered::View(View::Board(id)) => {
                        KeptNode::Board(KeptBoard { id: id.to_string() })
                    }
                })
                .collect(),
        });
        let kept = KeptLayout {
            tabs: tabs.collect(),
            active: layout.active(),
        };
        assert_eq!(
            kept.tabs.len(),
            layout.tabs().len(),
            "a layout is kept as its tabs"
        );
        kept
    }
}

impl KeptFocus {
    fn read(self) -> Result<Focus, String> {
        Ok(match self {
            KeptFocus::Last(last) => Focus::Last(last.parse()?),
            KeptFocus::Full(full) => Focus::Full(full.parse()?),
        })
    }

    fn of(focus: Focus) -> KeptFocus {
        match focus {
            Focus::Last(last) => KeptFocus::Last(last.to_string()),
            Focus::Full(full) => KeptFocus::Full(full.to_string()),
        }
    }
}

impl KeptTowards {
    fn read(self) -> Towards {
        match self {
            KeptTowards::Right => Towards::Right,
            KeptTowards::Down => Towards::Down,
        }
    }

    fn of(towards: Towards) -> KeptTowards {
        match towards {
            Towards::Right => KeptTowards::Right,
            Towards::Down => KeptTowards::Down,
        }
    }
}

impl KeptTerminal {
    fn read(self) -> Result<Terminal, String> {
        let id = TerminalViewId::new(self.id.parse()?);
        let why = |why: String| format!("terminal {id}: {why}");
        let folder = Dir::parse(&self.folder).map_err(why)?;
        let name = self
            .name
            .as_deref()
            .map(Name::parse)
            .transpose()
            .map_err(why)?;
        let runs = match self.runs {
            KeptRuns::Shell => Runs::Shell,
            KeptRuns::Command(line) => Runs::Command(Line::parse(&line).map_err(why)?),
            KeptRuns::Unrun(line) => Runs::Unrun(Line::parse(&line).map_err(why)?),
            KeptRuns::ShipLog => Runs::ShipLog,
        };
        let role = self.role.map(KeptRole::read);
        let ask = self.ask.map(KeptAsk::read).transpose().map_err(why)?;
        let terminal = Terminal::new(id, folder, runs)
            .named(name)
            .roled(role)
            .asked(ask);
        terminal.check_ask_allowed().map_err(why)?;
        Ok(terminal)
    }

    fn of(terminal: &Terminal) -> KeptTerminal {
        let runs = match terminal.runs() {
            Runs::Shell => KeptRuns::Shell,
            Runs::Command(line) => KeptRuns::Command(line.as_str().to_owned()),
            Runs::Unrun(line) => KeptRuns::Unrun(line.as_str().to_owned()),
            Runs::ShipLog => KeptRuns::ShipLog,
        };
        KeptTerminal {
            id: terminal.id().to_string(),
            name: terminal.name().map(|name| name.as_str().to_owned()),
            folder: terminal.folder().as_str().to_owned(),
            runs,
            role: terminal.role().map(KeptRole::of),
            ask: terminal.ask().map(KeptAsk::of),
        }
    }
}

impl KeptAsk {
    fn read(self) -> Result<AskView, String> {
        let state = match (self.state, self.keep) {
            (KeptAskState::Running, keep) => AskState::Running { keep },
            (KeptAskState::Closing, false) => AskState::Closing,
            (KeptAskState::Closing, true) => {
                return Err("a closing ask view cannot also be kept".to_owned());
            }
            (KeptAskState::Kept, true) => AskState::Kept,
            (KeptAskState::Kept, false) => {
                return Err("a kept ask view must carry keep".to_owned());
            }
            (KeptAskState::WaitingOnUser, keep) => AskState::WaitingOnUser { keep },
            (KeptAskState::Failed, keep) => AskState::Failed { keep },
            (KeptAskState::Unanswered, keep) => AskState::Unanswered { keep },
            (KeptAskState::TakenOver, false) => AskState::TakenOver,
            (KeptAskState::TakenOver, true) => {
                return Err("a taken-over ask view cannot also be kept".to_owned());
            }
        };
        AskView::parse(&self.opened_by, &self.why, state)
    }

    fn of(ask: &AskView) -> KeptAsk {
        let (state, keep) = match ask.state() {
            AskState::Running { keep } => (KeptAskState::Running, keep),
            AskState::Closing => (KeptAskState::Closing, false),
            AskState::Kept => (KeptAskState::Kept, true),
            AskState::WaitingOnUser { keep } => (KeptAskState::WaitingOnUser, keep),
            AskState::Failed { keep } => (KeptAskState::Failed, keep),
            AskState::Unanswered { keep } => (KeptAskState::Unanswered, keep),
            AskState::TakenOver => (KeptAskState::TakenOver, false),
        };
        KeptAsk {
            opened_by: ask.opened_by().to_owned(),
            why: ask.why().to_owned(),
            state,
            keep,
        }
    }
}

impl KeptRole {
    fn read(self) -> Role {
        match self {
            KeptRole::ProjectOrchestrator => Role::ProjectOrchestrator,
            KeptRole::MainOrchestrator => Role::MainOrchestrator,
        }
    }

    fn of(role: Role) -> KeptRole {
        match role {
            Role::ProjectOrchestrator => KeptRole::ProjectOrchestrator,
            Role::MainOrchestrator => KeptRole::MainOrchestrator,
        }
    }
}

pub fn written(projects: &Projects) -> String {
    let projects = projects
        .projects
        .iter()
        .filter_map(KeptProject::of)
        .collect();
    let kept = Kept {
        version: VERSION,
        projects,
    };
    let mut text = serde_json::to_string_pretty(&kept).expect("strings and numbers serialize");
    text.push('\n');
    assert!(
        text.len() <= FILE_BYTES_MAX,
        "what is kept is bounded to what is read back"
    );
    text
}

#[cfg(test)]
mod tests {
    use super::super::{
        Arranged, Change, Id, Listed, Opens, Placed, ProjectId, Relaid, Spot, ViewId,
    };
    use super::*;

    fn add_in(project: ProjectId, spot: Spot) -> Change {
        Change::AddWorktree {
            project,
            spot,
            name: None,
            opens: Opens::Shell,
        }
    }

    fn add_named(project: ProjectId, spot: Spot, name: Option<Name>) -> Change {
        Change::AddWorktree {
            project,
            spot,
            name,
            opens: Opens::Shell,
        }
    }

    fn dir(text: &str) -> Dir {
        Dir::parse(text).unwrap()
    }

    fn alone(at: &str) -> Spot {
        Spot::in_folder(dir(at), None)
    }

    fn tree(at: &str) -> Subfolder {
        Subfolder::parse(at).unwrap()
    }

    fn listing(at: &[&str]) -> Listed {
        Listed::of(at.iter().copied().map(tree).collect()).unwrap()
    }

    fn clone_of(root: &str, subfolders: &[&str]) -> Spot {
        Spot::in_clone(dir(root), listing(subfolders), None)
    }

    fn spot_at(root: &str, at: &str) -> Spot {
        Spot::in_clone(dir(root), listing(&[at]), Some(tree(at)))
    }

    #[test]
    fn only_the_active_layout_family_versions_15_to_23_are_read() {
        for version in [0, 1, 14, 24] {
            let text = format!(r#"{{"version": {version}, "projects": []}}"#);
            assert_eq!(
                parse(&text).err(),
                Some(format!(
                    "it is of version {version}, and this luned reads only 15 to 23"
                ))
            );
        }
        for version in [15, 16, 17, 18, 19, 20, 21, 22, 23] {
            let text = format!(r#"{{"version": {version}, "projects": []}}"#);
            assert_eq!(parse(&text), Ok(Projects::default()));
        }
    }

    #[test]
    fn the_file_says_its_version_and_only_what_differs_from_the_defaults() {
        let mut projects = Projects::default();
        let ids = [1, 2, 3, 4, 5, 6, 7].map(|id| Id::of(id).unwrap());
        let mut drawn = ids.into_iter();
        let mut draw = || Ok(drawn.next().unwrap());
        let change = Change::AddProject {
            spot: clone_of("/w/lune", &["top"]),
            name: None,
        };
        (projects, _) = projects.changed(change, None, &mut draw).unwrap();
        let project = ProjectId::new(ids[0]);
        let top = add_in(project, spot_at("/w/lune", "top"));
        (projects, _) = projects.changed(top, None, &mut draw).unwrap();
        let named = Some(Name::parse("release").unwrap());
        let main = add_named(project, spot_at("/w/lune", "main"), named);
        (projects, _) = projects.changed(main, None, &mut draw).unwrap();
        let change = Change::AddProject {
            spot: alone("/home/me/Vault"),
            name: None,
        };
        (projects, _) = projects.changed(change, None, &mut draw).unwrap();
        let want = r#"{
  "version": 23,
  "projects": [
    {
      "id": "0000000000000001",
      "name": "lune",
      "dir": "/w/lune",
      "holds": {
        "clone": [
          {
            "id": "0000000000000002",
            "worktree": "top",
            "layout": {
              "tabs": [
                {
                  "focus": {
                    "last": "0000000000000003"
                  },
                  "tree": [
                    {
                      "terminal": {
                        "id": "0000000000000003",
                        "folder": "/w/lune/top",
                        "runs": "shell"
                      }
                    }
                  ]
                }
              ]
            }
          },
          {
            "id": "0000000000000004",
            "name": "release",
            "worktree": "main",
            "layout": {
              "tabs": [
                {
                  "focus": {
                    "last": "0000000000000005"
                  },
                  "tree": [
                    {
                      "terminal": {
                        "id": "0000000000000005",
                        "folder": "/w/lune/main",
                        "runs": "shell"
                      }
                    }
                  ]
                }
              ]
            }
          }
        ]
      }
    },
    {
      "id": "0000000000000006",
      "name": "Vault",
      "dir": "/home/me/Vault",
      "holds": {
        "folder": {
          "id": "0000000000000007"
        }
      }
    }
  ]
}
"#;
        assert_eq!(written(&projects), want);
        for version in [15, 16, 17, 18, 19, 20, 21, 22, 23] {
            let text = want.replace(r#""version": 23"#, &format!(r#""version": {version}"#));
            assert_eq!(parse(&text), Ok(projects.clone()));
        }
        let unopened = r#""clone": [
          {
            "id": "0000000000000008",
            "worktree": "old"
          },"#;
        for version in [15, 16, 17, 18, 19, 20, 21, 22, 23] {
            let missing = want
                .replace(r#""version": 23"#, &format!(r#""version": {version}"#))
                .replace(r#""clone": ["#, unopened);
            let refused = parse(&missing).unwrap_err();
            assert!(
                refused.contains("missing field `layout`"),
                "version {version}: {refused}"
            );
        }
        let null_layout = r#""clone": [
          {
            "id": "0000000000000008",
            "worktree": "old",
            "layout": null
          },"#;
        let refused = parse(&want.replace(r#""clone": ["#, null_layout)).unwrap_err();
        assert!(
            refused.contains("invalid type: null"),
            "null layout on clone row: {refused}"
        );
    }

    #[test]
    fn a_layout_is_kept_as_its_terminals_in_preorder_with_what_each_runs() {
        let mut projects = Projects::default();
        let ids = [1, 2, 3].map(|id| Id::of(id).unwrap());
        let mut drawn = ids.into_iter();
        let mut draw = || Ok(drawn.next().unwrap());
        let change = Change::AddProject {
            spot: clone_of("/w/lune", &["top"]),
            name: None,
        };
        (projects, _) = projects.changed(change, None, &mut draw).unwrap();
        let top = add_in(ProjectId::new(ids[0]), spot_at("/w/lune", "top"));
        (projects, _) = projects.changed(top, None, &mut draw).unwrap();
        let worktree = WorktreeId::new(ids[1]);
        let size = super::super::Size::of(80, 24).unwrap();
        let [shell, vim, unrun] = [3, 5, 6].map(|id| ViewId::of(id).unwrap());
        let runs = [
            (
                vim,
                Runs::Command(Line::parse("vim notes").unwrap()),
                Placed::Beside {
                    at: shell,
                    towards: Towards::Right,
                },
            ),
            (
                unrun,
                Runs::Unrun(Line::parse("cargo test").unwrap()),
                Placed::Beside {
                    at: vim,
                    towards: Towards::Down,
                },
            ),
        ];
        for (id, runs, placed) in runs {
            let terminal = Terminal::new(TerminalViewId::new(id), dir("/w/lune/top"), runs);
            let open = Change::Open {
                worktree,
                view: View::Terminal(terminal),
                placed,
                size,
            };
            (projects, _) = projects.changed(open, None, &mut draw).unwrap();
        }
        projects = projects.relaid(Relaid::Focus { view: shell }).unwrap();
        let panes = Change::Arrange {
            worktree,
            arranged: Arranged::Panes,
        };
        (projects, _) = projects.changed(panes, None, &mut draw).unwrap();
        projects = projects
            .relaid(Relaid::Fill {
                worktree,
                full: Some(vim),
            })
            .unwrap();
        let want = r#"{
  "version": 23,
  "projects": [
    {
      "id": "0000000000000001",
      "name": "lune",
      "dir": "/w/lune",
      "holds": {
        "clone": [
          {
            "id": "0000000000000002",
            "worktree": "top",
            "layout": {
              "tabs": [
                {
                  "focus": {
                    "full": "0000000000000005"
                  },
                  "tree": [
                    {
                      "split": {
                        "towards": "right",
                        "share": 500000
                      }
                    },
                    {
                      "terminal": {
                        "id": "0000000000000003",
                        "folder": "/w/lune/top",
                        "runs": "shell"
                      }
                    },
                    {
                      "split": {
                        "towards": "down",
                        "share": 500000
                      }
                    },
                    {
                      "terminal": {
                        "id": "0000000000000005",
                        "folder": "/w/lune/top",
                        "runs": {
                          "command": "vim notes"
                        }
                      }
                    },
                    {
                      "terminal": {
                        "id": "0000000000000006",
                        "folder": "/w/lune/top",
                        "runs": {
                          "unrun": "cargo test"
                        }
                      }
                    }
                  ]
                }
              ]
            }
          }
        ]
      }
    }
  ]
}
"#;
        assert_eq!(written(&projects), want);
        for version in [15, 16, 17, 18, 19, 20, 21, 22, 23] {
            let text = want.replace(r#""version": 23"#, &format!(r#""version": {version}"#));
            assert_eq!(parse(&text), Ok(projects.clone()));
        }
        let (_, top) = projects.find(worktree).unwrap();
        assert_eq!(
            top.layout().last_focus(),
            Some(vim),
            "a full view is the last focus"
        );
        let vim_full = r#""full": "0000000000000005""#;
        let shell_last = r#""last": "0000000000000003""#;
        let tiled = projects.relaid(Relaid::Focus { view: shell }).unwrap();
        let on_shell = want.replace(vim_full, shell_last);
        assert_eq!(
            written(&tiled),
            on_shell,
            "a focus on another view tiles the layout"
        );
        assert_eq!(parse(&on_shell), Ok(tiled));
        let astray = r#""last": "0000000000000009""#;
        let refused = parse(&want.replace(vim_full, astray)).unwrap_err();
        assert!(
            refused.contains("holds no view 0000000000000009 to focus"),
            "{refused}"
        );
        let both = format!("{vim_full},\n                    {shell_last}");
        let both = want.replace(vim_full, &both);
        assert!(parse(&both).is_err(), "a focus is one view, full or last");
        let relaid = want.replace(r#""layout": {"#, r#""view": {"#);
        assert!(parse(&relaid).unwrap_err().contains("unknown field `view`"));
    }

    #[test]
    fn a_welcome_view_is_kept_by_its_id_alone() {
        let text = r#"{"version": 15, "projects": [{"id": "0000000000000001", "name": "a",
            "dir": "/a", "holds": {"clone": [{"id": "0000000000000002", "worktree": "b",
            "layout": {"tabs": [{"focus": {"last": "0000000000000003"},
            "tree": [{"split": {"towards": "right", "share": 500000}},
            {"terminal": {"id": "0000000000000003", "folder": "/a/b", "runs": "shell"}},
            {"welcome": {"id": "0000000000000004"}}]}]}}]}}]}"#;
        let projects = parse(text).unwrap();
        let (_, worktree) = projects.find(WorktreeId::of(2).unwrap()).unwrap();
        let views: Vec<&View> = worktree.layout().views().collect();
        assert!(matches!(views[..], [View::Terminal(_), View::Welcome(id)] if id.get() == 4));
        assert_eq!(parse(&written(&projects)), Ok(projects.clone()));
        assert!(written(&projects).contains(r#""welcome": {"#));
    }

    #[test]
    fn a_review_view_is_kept_by_its_id_alone() {
        let text = r#"{"version": 15, "projects": [{"id": "0000000000000001", "name": "a",
            "dir": "/a", "holds": {"clone": [{"id": "0000000000000002", "worktree": "b",
            "layout": {"tabs": [{"focus": {"last": "0000000000000003"},
            "tree": [{"split": {"towards": "right", "share": 500000}},
            {"terminal": {"id": "0000000000000003", "folder": "/a/b", "runs": "shell"}},
            {"review": {"id": "0000000000000004"}}]}]}}]}}]}"#;
        let projects = parse(text).unwrap();
        let (_, worktree) = projects.find(WorktreeId::of(2).unwrap()).unwrap();
        let views: Vec<&View> = worktree.layout().views().collect();
        assert!(matches!(views[..], [View::Terminal(_), View::Review(id)] if id.get() == 4));
        assert_eq!(parse(&written(&projects)), Ok(projects.clone()));
        assert!(written(&projects).contains(r#""review": {"#));
    }

    #[test]
    fn a_findings_view_is_kept_by_its_id_alone_and_only_from_version_16() {
        let text = |version: u32| {
            format!(
                r#"{{"version": {version}, "projects": [{{"id": "0000000000000001", "name": "a",
                "dir": "/a", "holds": {{"clone": [{{"id": "0000000000000002", "worktree": "b",
                "layout": {{"tabs": [{{"focus": {{"last": "0000000000000003"}},
                "tree": [{{"terminal": {{"id": "0000000000000003", "folder": "/a/b", "runs": "shell"}}}}]}},
                {{"focus": {{"last": "0000000000000004"}},
                "tree": [{{"findings": {{"id": "0000000000000004"}}}}]}}]}}}}]}}}}]}}"#
            )
        };
        let projects = parse(&text(16)).unwrap();
        let (_, worktree) = projects.find(WorktreeId::of(2).unwrap()).unwrap();
        let views: Vec<&View> = worktree.layout().views().collect();
        assert!(matches!(views[..], [View::Terminal(_), View::Findings(id)] if id.get() == 4));
        assert_eq!(parse(&written(&projects)), Ok(projects.clone()));
        assert!(written(&projects).contains(r#""findings": {"#));
        let refused = "it is of version 15, which holds no findings";
        assert_eq!(parse(&text(15)), Err(refused.to_owned()));
    }

    #[test]
    fn a_dashboard_view_is_kept_by_its_id_alone_and_only_from_version_17() {
        let text = |version: u32| {
            format!(
                r#"{{"version": {version}, "projects": [{{"id": "0000000000000001", "name": "a",
                "dir": "/a", "holds": {{"clone": [{{"id": "0000000000000002", "worktree": "b",
                "layout": {{"tabs": [{{"focus": {{"last": "0000000000000003"}},
                "tree": [{{"terminal": {{"id": "0000000000000003", "folder": "/a/b", "runs": "shell"}}}}]}},
                {{"focus": {{"last": "0000000000000004"}},
                "tree": [{{"dashboard": {{"id": "0000000000000004"}}}}]}}]}}}}]}}}}]}}"#
            )
        };
        let projects = parse(&text(17)).unwrap();
        let (_, worktree) = projects.find(WorktreeId::of(2).unwrap()).unwrap();
        let views: Vec<&View> = worktree.layout().views().collect();
        assert!(matches!(views[..], [View::Terminal(_), View::Dashboard(id)] if id.get() == 4));
        assert_eq!(parse(&written(&projects)), Ok(projects.clone()));
        assert!(written(&projects).contains(r#""dashboard": {"#));
        let refused = "it is of version 16, which holds no dashboard";
        assert_eq!(parse(&text(16)), Err(refused.to_owned()));
        let refused = "it is of version 15, which holds no dashboard";
        assert_eq!(parse(&text(15)), Err(refused.to_owned()));
    }

    #[test]
    fn a_file_view_is_kept_with_its_path_and_only_from_version_22() {
        let text = |version: u32, path: &str| {
            format!(
                r#"{{"version": {version}, "projects": [{{"id": "0000000000000001", "name": "a",
                "dir": "/a", "holds": {{"clone": [{{"id": "0000000000000002", "worktree": "b",
                "layout": {{"tabs": [{{"focus": {{"last": "0000000000000004"}},
                "tree": [{{"file": {{"id": "0000000000000004", "path": "{path}"}}}}]}}]}}}}]}}}}]}}"#
            )
        };
        let projects = parse(&text(22, "src/main.rs")).unwrap();
        let (_, worktree) = projects.find(WorktreeId::of(2).unwrap()).unwrap();
        let views: Vec<&View> = worktree.layout().views().collect();
        let [View::File { id, path }] = views[..] else {
            panic!("the layout holds its file view alone: {views:?}");
        };
        assert_eq!((id.get(), path.as_str()), (4, "src/main.rs"));
        assert_eq!(parse(&written(&projects)), Ok(projects.clone()));
        let refused = "it is of version 21, which holds no file";
        assert_eq!(parse(&text(21, "src/main.rs")), Err(refused.to_owned()));
        for refused in ["", "../b", "/b"] {
            assert!(parse(&text(22, refused)).is_err(), "{refused:?}");
        }
        let unnamed = text(22, "b").replace(r#", "path": "b""#, "");
        assert!(parse(&unnamed).is_err(), "a file view names its file");
    }

    #[test]
    fn a_board_view_is_kept_by_its_id_alone_and_only_from_version_23() {
        let text = |version: u32| {
            format!(
                r#"{{"version": {version}, "projects": [{{"id": "0000000000000001", "name": "a",
                "dir": "/a", "holds": {{"clone": [{{"id": "0000000000000002", "worktree": "b",
                "layout": {{"tabs": [{{"focus": {{"last": "0000000000000003"}},
                "tree": [{{"terminal": {{"id": "0000000000000003", "folder": "/a/b", "runs": "shell"}}}}]}},
                {{"focus": {{"last": "0000000000000004"}},
                "tree": [{{"board": {{"id": "0000000000000004"}}}}]}}]}}}}]}}}}]}}"#
            )
        };
        let projects = parse(&text(23)).unwrap();
        let (_, worktree) = projects.find(WorktreeId::of(2).unwrap()).unwrap();
        let views: Vec<&View> = worktree.layout().views().collect();
        assert!(matches!(views[..], [View::Terminal(_), View::Board(id)] if id.get() == 4));
        assert_eq!(parse(&written(&projects)), Ok(projects.clone()));
        assert!(written(&projects).contains(r#""board": {"#));
        let refused = "it is of version 22, which holds no board";
        assert_eq!(parse(&text(22)), Err(refused.to_owned()));
    }

    #[test]
    fn a_file_over_the_project_limit_is_refused() {
        let project = |at: usize| {
            format!(
                r#"{{"id": "{at:016x}", "name": "p{at}", "dir": "/p{at}",
                "holds": {{"clone": []}}}}"#
            )
        };
        let many: Vec<String> = (1..=PROJECTS_MAX + 1).map(project).collect();
        let text = format!(r#"{{"version": 17, "projects": [{}]}}"#, many.join(", "));
        assert_eq!(
            parse(&text),
            Err(format!("it holds over {PROJECTS_MAX} projects"))
        );
    }

    #[test]
    fn a_welcome_view_counts_toward_the_views_a_file_may_hold() {
        let welcome = |at: usize| format!(r#"{{"welcome": {{"id": "{:016x}"}}}}"#, at + 3);
        let many: Vec<String> = (0..=VIEWS_MAX).map(welcome).collect();
        let text = format!(
            r#"{{"version": 17, "projects": [{{"id": "0000000000000001", "name": "a", "dir": "/a",
            "holds": {{"clone": [{{"id": "0000000000000002", "worktree": "b",
            "layout": {{"tabs": [{{"focus": {{"last": "0000000000000003"}},
            "tree": [{}]}}]}}}}]}}}}]}}"#,
            many.join(", ")
        );
        assert_eq!(
            parse(&text),
            Err(format!("it holds over {VIEWS_MAX} views"))
        );
    }

    #[test]
    fn a_line_left_unrun_is_kept_apart_from_a_command() {
        let text = |runs: &str| {
            format!(
                r#"{{"version": 17, "projects": [{{"id": "0000000000000001", "name": "a",
                "dir": "/a", "holds": {{"clone": [{{"id": "0000000000000002", "worktree": "b",
                "layout": {{"tabs": [{{"focus": {{"last": "0000000000000003"}},
                "tree": [{{"terminal": {{"id": "0000000000000003", "folder": "/a", "runs": {runs}}}}}]}}]}}}}]}}}}]}}"#
            )
        };
        let unrun = parse(&text(r#"{"unrun": "make test"}"#)).unwrap();
        let (_, held) = unrun.holding_terminal(ViewId::of(3).unwrap()).unwrap();
        assert_eq!(held.runs(), &Runs::Unrun(Line::parse("make test").unwrap()));
        assert!(
            written(&unrun).contains(r#""unrun": "make test""#),
            "{}",
            written(&unrun)
        );
        assert_eq!(parse(&written(&unrun)), Ok(unrun.clone()));
        let command = parse(&text(r#"{"command": "make test"}"#)).unwrap();
        assert_ne!(command, unrun, "a command run is not a line left unrun");
    }

    #[test]
    fn legacy_agent_runs_are_refused() {
        for version in [15, 16, 17, 18] {
            let text = format!(
                r#"{{"version": {version}, "projects": [{{"id": "0000000000000001", "name": "a",
                "dir": "/a", "holds": {{"clone": [{{"id": "0000000000000002", "worktree": "b",
                "layout": {{"tabs": [{{"focus": {{"last": "0000000000000003"}},
                "tree": [{{"terminal": {{"id": "0000000000000003", "folder": "/a",
                "runs": {{"agent": {{"harness": "claude-code", "session": "7c22-ab"}}}}}}}}]}}]}}}}]}}}}]}}"#
            );
            let refused = parse(&text).unwrap_err();
            assert!(
                refused.contains("unknown variant `agent`"),
                "version {version}: {refused}"
            );
        }
    }

    #[test]
    fn a_terminal_s_name_and_a_worktree_s_use_are_kept() {
        let text = |name: &str, used: &str| {
            format!(
                r#"{{"version": 17, "projects": [{{"id": "0000000000000001", "name": "a",
                "dir": "/a", "holds": {{"clone": [{{"id": "0000000000000002", "worktree": "b",
                "layout": {{"tabs": [{{"focus": {{"last": "0000000000000003"}},
                "tree": [{{"terminal": {{"id": "0000000000000003", {name} "folder": "/a", "runs": "shell"}}}}]}}]}} {used}}}]}}}}]}}"#
            )
        };
        let (name, used) = (r#""name": "tests","#, r#", "used_millis": 1763460000123"#);
        let kept = parse(&text(name, used)).unwrap();
        let (worktree, held) = kept.holding_terminal(ViewId::of(3).unwrap()).unwrap();
        assert_eq!(held.name().map(Name::as_str), Some("tests"));
        assert_eq!(worktree.used(), Some(Used::of_millis(1_763_460_000_123)));
        let again = written(&kept);
        assert!(again.contains(r#""name": "tests""#));
        assert!(again.contains(r#""used_millis": 1763460000123"#));
        assert_eq!(parse(&again), Ok(kept));
        assert!(
            parse(&text(r#""name": "","#, ""))
                .unwrap_err()
                .contains("a name is empty")
        );
        let past = format!(r#", "used_millis": {}"#, u64::MAX);
        let refused = parse(&text("", &past)).unwrap_err();
        assert!(
            refused.contains("worktree 0000000000000002: a use at"),
            "{refused}"
        );
    }

    #[test]
    fn v18_keeps_orchestrator_roles_and_loads_v17_files() {
        let v17 = r#"{"version": 17, "projects": [{"id": "0000000000000001", "name": "lune",
            "dir": "/w/lune", "holds": {"folder": {"id": "0000000000000002",
            "layout": {"tabs": [{"focus": {"last": "0000000000000003"},
            "tree": [{"terminal": {"id": "0000000000000003", "folder": "/w/lune",
            "runs": "shell"}}]}]}}}}]}"#;
        let loaded = parse(v17).unwrap();
        let (_, term) = loaded.holding_terminal(ViewId::of(3).unwrap()).unwrap();
        assert_eq!(term.role(), None);

        let v17_with_role = r#"{"version": 17, "projects": [{"id": "0000000000000001", "name": "lune",
            "dir": "/w/lune", "holds": {"folder": {"id": "0000000000000002",
            "layout": {"tabs": [{"focus": {"last": "0000000000000003"},
            "tree": [{"terminal": {"id": "0000000000000003", "folder": "/w/lune",
            "runs": "shell", "role": "project-orchestrator"}}]}]}}}}]}"#;
        assert_eq!(
            parse(v17_with_role),
            Err("it is of version 17, which holds no terminal's role".to_owned())
        );

        let v18 = r#"{"version": 18, "projects": [
            {"id": "0000000000000001", "name": "lune", "dir": "/w/lune",
             "holds": {"folder": {"id": "0000000000000002",
             "layout": {"tabs": [{"focus": {"last": "0000000000000003"},
             "tree": [{"terminal": {"id": "0000000000000003", "folder": "/w/lune",
             "runs": "shell", "role": "project-orchestrator"}}]}]}}}},
            {"id": "0000000000000004", "name": "Orchestrator", "dir": "/w/Orchestrator",
             "holds": {"folder": {"id": "0000000000000005",
             "layout": {"tabs": [{"focus": {"last": "0000000000000006"},
             "tree": [{"terminal": {"id": "0000000000000006", "folder": "/w/Orchestrator",
             "runs": "shell", "role": "main-orchestrator"}}]}]}}}}
        ]}"#;
        let kept = parse(v18).unwrap();
        assert_eq!(
            kept.holding_terminal(ViewId::of(3).unwrap())
                .unwrap()
                .1
                .role(),
            Some(Role::ProjectOrchestrator)
        );
        assert_eq!(
            kept.holding_terminal(ViewId::of(6).unwrap())
                .unwrap()
                .1
                .role(),
            Some(Role::MainOrchestrator)
        );
        let serialized = written(&kept);
        assert!(serialized.contains(&format!(r#""version": {VERSION}"#)));
        assert!(serialized.contains(r#""role": "project-orchestrator""#));
        assert!(serialized.contains(r#""role": "main-orchestrator""#));
        assert_eq!(parse(&serialized), Ok(kept));

        let dup_project = r#"{"version": 18, "projects": [{"id": "0000000000000001", "name": "lune",
            "dir": "/w/lune", "holds": {"folder": {"id": "0000000000000002",
            "layout": {"tabs": [
                {"focus": {"last": "0000000000000003"},
                 "tree": [{"terminal": {"id": "0000000000000003", "folder": "/w/lune",
                 "runs": "shell", "role": "project-orchestrator"}}]},
                {"focus": {"last": "0000000000000004"},
                 "tree": [{"terminal": {"id": "0000000000000004", "folder": "/w/lune",
                 "runs": "shell", "role": "project-orchestrator"}}]}
            ]}}}}]}"#;
        assert!(
            parse(dup_project)
                .unwrap_err()
                .contains("more than one orchestrator")
        );

        let dup_main = r#"{"version": 18, "projects": [
            {"id": "0000000000000001", "name": "a", "dir": "/w/a",
             "holds": {"folder": {"id": "0000000000000002",
             "layout": {"tabs": [{"focus": {"last": "0000000000000003"},
             "tree": [{"terminal": {"id": "0000000000000003", "folder": "/w/a",
             "runs": "shell", "role": "main-orchestrator"}}]}]}}}},
            {"id": "0000000000000004", "name": "b", "dir": "/w/b",
             "holds": {"folder": {"id": "0000000000000005",
             "layout": {"tabs": [{"focus": {"last": "0000000000000006"},
             "tree": [{"terminal": {"id": "0000000000000006", "folder": "/w/b",
             "runs": "shell", "role": "main-orchestrator"}}]}]}}}}
        ]}"#;
        assert!(
            parse(dup_main)
                .unwrap_err()
                .contains("more than one main orchestrator")
        );
    }

    #[test]
    fn v19_keeps_standard_git_clone_worktrees_and_v18_refuses_them() {
        let v19 = r#"{"version": 19, "projects": [{"id": "0000000000000001", "name": "app",
            "dir": "/w/app", "holds": {"git": [
                {"id": "0000000000000002", "folder": "/w/app",
                 "layout": {"tabs": [{"focus": {"last": "0000000000000003"},
                 "tree": [{"terminal": {"id": "0000000000000003", "folder": "/w/app",
                 "runs": "shell"}}]}]}},
                {"id": "0000000000000004", "folder": "/data/lune/worktrees/app-1234/feat",
                 "layout": {"tabs": [{"focus": {"last": "0000000000000005"},
                 "tree": [{"terminal": {"id": "0000000000000005",
                 "folder": "/data/lune/worktrees/app-1234/feat", "runs": "shell"}}]}]}}
            ]}}]}"#;
        let kept = parse(v19).unwrap();
        let serialized = written(&kept);
        assert!(serialized.contains(&format!(r#""version": {VERSION}"#)));
        assert!(serialized.contains(r#""git":"#));
        assert!(serialized.contains(r#""folder": "/data/lune/worktrees/app-1234/feat""#));
        assert_eq!(parse(&serialized), Ok(kept));

        let v18 = v19.replace(r#""version": 19"#, r#""version": 18"#);
        assert_eq!(
            parse(&v18),
            Err("it is of version 18, which holds no git clone".to_owned())
        );
    }

    #[test]
    fn v21_keeps_ask_views_and_rejects_ask_views_in_older_versions() {
        let v20 = r#"{"version": 20, "projects": [{"id": "0000000000000001", "name": "lune",
            "dir": "/w/lune", "holds": {"folder": {"id": "0000000000000002",
            "layout": {"tabs": [{"focus": {"last": "0000000000000003"},
            "tree": [{"terminal": {"id": "0000000000000003", "folder": "/w/lune",
            "runs": "shell"}}]}]}}}}]}"#;
        let loaded = parse(v20).unwrap();
        assert_eq!(
            loaded
                .holding_terminal(ViewId::of(3).unwrap())
                .unwrap()
                .1
                .ask(),
            None
        );

        let v20_with_ask = r#"{"version": 20, "projects": [{"id": "0000000000000001", "name": "lune",
            "dir": "/w/lune", "holds": {"folder": {"id": "0000000000000002",
            "layout": {"tabs": [{"focus": {"last": "0000000000000003"},
            "tree": [{"terminal": {"id": "0000000000000003", "folder": "/w/lune",
            "runs": "shell", "ask": {"opened_by": "lune orchestrator", "why": "check pricing",
            "state": "kept", "keep": true}}}]}]}}}}]}"#;
        assert_eq!(
            parse(v20_with_ask),
            Err("it is of version 20, which holds no ask view".to_owned())
        );

        let v21 = v20_with_ask.replace(r#""version": 20"#, r#""version": 21"#);
        let kept = parse(&v21).unwrap();
        let (_, term) = kept.holding_terminal(ViewId::of(3).unwrap()).unwrap();
        let ask = term.ask().expect("ask view loaded");
        assert_eq!(ask.opened_by(), "lune orchestrator");
        assert_eq!(ask.why(), "check pricing");
        assert_eq!(ask.state(), AskState::Kept);
        let roundtrip = written(&kept);
        assert_eq!(parse(&roundtrip), Ok(kept));

        let illegal_kept = v21.replace(r#""keep": true"#, r#""keep": false"#);
        assert!(
            parse(&illegal_kept)
                .unwrap_err()
                .contains("must carry keep")
        );
        let illegal_closing = v21.replace(r#""state": "kept""#, r#""state": "closing""#);
        assert!(
            parse(&illegal_closing)
                .unwrap_err()
                .contains("cannot also be kept")
        );
        let illegal_taken_over = v21.replace(r#""state": "kept""#, r#""state": "taken-over""#);
        assert!(
            parse(&illegal_taken_over)
                .unwrap_err()
                .contains("cannot also be kept")
        );
        let illegal_roled_ask = v21.replace(
            r#""runs": "shell","#,
            r#""runs": "shell", "role": "project-orchestrator","#,
        );
        assert!(
            parse(&illegal_roled_ask)
                .unwrap_err()
                .contains("cannot be an ask view")
        );
        let illegal_ship_log_ask = v21.replace(r#""runs": "shell""#, r#""runs": "ship-log""#);
        assert!(
            parse(&illegal_ship_log_ask)
                .unwrap_err()
                .contains("cannot be an ask view")
        );
    }
}
