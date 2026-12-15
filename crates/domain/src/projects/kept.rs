use serde::{Deserialize, Serialize};

use super::layout::{NODES_MAX, Preordered, Towards};
use super::{Dir, Holds, Line, Name, Project, ProjectName, Projects};
use super::{Focus, KeptTab, Laid, Layout, Worktree, WorktreeId};
use super::{LINE_BYTES_MAX, NAME_CHARS_MAX, PATH_BYTES_MAX, PROJECTS_MAX, SESSION_BYTES_MAX};
use super::{Role, VIEWS_MAX, WORKTREES_MAX};
use super::{Runs, Session, Subfolder, Terminal, TerminalViewId, Used, View};
use crate::agent::Harness;

const VERSION_FIRST: u32 = SchemaVersion::V15 as u32;

const VERSION: u32 = SchemaVersion::V19 as u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum SchemaVersion {
    V15 = 15,
    V16 = 16,
    V17 = 17,
    V18 = 18,
    V19 = 19,
}

impl SchemaVersion {
    fn of(version: u32) -> Result<SchemaVersion, String> {
        match version {
            15 => Ok(SchemaVersion::V15),
            16 => Ok(SchemaVersion::V16),
            17 => Ok(SchemaVersion::V17),
            18 => Ok(SchemaVersion::V18),
            19 => Ok(SchemaVersion::V19),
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
        matches!(
            self,
            SchemaVersion::V16 | SchemaVersion::V17 | SchemaVersion::V18 | SchemaVersion::V19
        )
    }

    fn allows_dashboards(self) -> bool {
        matches!(
            self,
            SchemaVersion::V17 | SchemaVersion::V18 | SchemaVersion::V19
        )
    }

    fn allows_roles(self) -> bool {
        matches!(self, SchemaVersion::V18 | SchemaVersion::V19)
    }

    fn allows_git(self) -> bool {
        matches!(self, SchemaVersion::V19)
    }
}

const CHAR_BYTES_MAX: usize = 4;

const ESCAPED_BYTES_PER_BYTE: usize = 2;

const NAME_BYTES_MAX: usize = CHAR_BYTES_MAX * NAME_CHARS_MAX;

const ENTRY_BYTES_MAX: usize = ESCAPED_BYTES_PER_BYTE * (PATH_BYTES_MAX + NAME_BYTES_MAX) + 256;

const TERMINAL_BYTES_MAX: usize = ESCAPED_BYTES_PER_BYTE
    * (PATH_BYTES_MAX + LINE_BYTES_MAX + SESSION_BYTES_MAX + NAME_BYTES_MAX)
    + 256;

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
    Agent(KeptAgent),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptAgent {
    harness: KeptHarness,
    session: String,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum KeptHarness {
    ClaudeCode,
    Pi,
    Antigravity,
    Codex,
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
    if !version.allows_dashboards() && nodes().any(|it| matches!(it, KeptNode::Dashboard(_))) {
        return Err(format!(
            "it is of version {number}, which holds no dashboard"
        ));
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

    fn of(project: &Project) -> KeptProject {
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
        };
        KeptProject {
            id: project.id.to_string(),
            name: project.name.as_str().to_owned(),
            dir: project.dir.0.clone(),
            holds,
        }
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
            KeptRuns::Agent(KeptAgent { harness, session }) => Runs::Agent {
                harness: harness.read(),
                session: Session::parse(&session).map_err(why)?,
            },
        };
        let role = self.role.map(KeptRole::read);
        Ok(Terminal::new(id, folder, runs).named(name).roled(role))
    }

    fn of(terminal: &Terminal) -> KeptTerminal {
        let runs = match terminal.runs() {
            Runs::Shell => KeptRuns::Shell,
            Runs::Command(line) => KeptRuns::Command(line.as_str().to_owned()),
            Runs::Unrun(line) => KeptRuns::Unrun(line.as_str().to_owned()),
            Runs::Agent { harness, session } => KeptRuns::Agent(KeptAgent {
                harness: KeptHarness::of(*harness),
                session: session.as_str().to_owned(),
            }),
        };
        KeptTerminal {
            id: terminal.id().to_string(),
            name: terminal.name().map(|name| name.as_str().to_owned()),
            folder: terminal.folder().as_str().to_owned(),
            runs,
            role: terminal.role().map(KeptRole::of),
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

impl KeptHarness {
    fn read(self) -> Harness {
        match self {
            KeptHarness::ClaudeCode => Harness::ClaudeCode,
            KeptHarness::Pi => Harness::Pi,
            KeptHarness::Antigravity => Harness::Antigravity,
            KeptHarness::Codex => Harness::Codex,
        }
    }

    fn of(harness: Harness) -> KeptHarness {
        match harness {
            Harness::ClaudeCode => KeptHarness::ClaudeCode,
            Harness::Pi => KeptHarness::Pi,
            Harness::Antigravity => KeptHarness::Antigravity,
            Harness::Codex => KeptHarness::Codex,
        }
    }
}

pub fn written(projects: &Projects) -> String {
    let projects = projects.projects.iter().map(KeptProject::of).collect();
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
    fn each_harness_is_kept_under_a_name_of_its_own_and_read_back() {
        let mut names = std::collections::BTreeSet::new();
        for harness in Harness::ALL {
            let kept = KeptHarness::of(harness);
            assert_eq!(kept.read(), harness);
            let name = serde_json::to_string(&kept).unwrap();
            let read: KeptHarness = serde_json::from_str(&name).unwrap();
            assert_eq!(read.read(), harness, "{name}");
            assert!(names.insert(name), "{harness:?}");
        }
        assert!(names.contains("\"codex\""), "{names:?}");
        assert!(names.contains("\"claude-code\""), "{names:?}");
    }

    #[test]
    fn only_the_active_layout_family_versions_15_to_19_are_read() {
        for version in [0, 1, 14, 20] {
            let text = format!(r#"{{"version": {version}, "projects": []}}"#);
            assert_eq!(
                parse(&text).err(),
                Some(format!(
                    "it is of version {version}, and this luned reads only 15 to 19"
                ))
            );
        }
        for version in [15, 16, 17, 18, 19] {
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
  "version": 19,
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
        for version in [15, 16, 17, 18, 19] {
            let text = want.replace(r#""version": 19"#, &format!(r#""version": {version}"#));
            assert_eq!(parse(&text), Ok(projects.clone()));
        }
        let unopened = r#""clone": [
          {
            "id": "0000000000000008",
            "worktree": "old"
          },"#;
        for version in [15, 16, 17, 18, 19] {
            let missing = want
                .replace(r#""version": 19"#, &format!(r#""version": {version}"#))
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
        let [shell, vim, agent] = [3, 5, 6].map(|id| ViewId::of(id).unwrap());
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
                agent,
                Runs::Agent {
                    harness: Harness::ClaudeCode,
                    session: Session::parse("7c22-ab").unwrap(),
                },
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
  "version": 19,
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
                          "agent": {
                            "harness": "claude-code",
                            "session": "7c22-ab"
                          }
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
        for version in [15, 16, 17, 18, 19] {
            let text = want.replace(r#""version": 19"#, &format!(r#""version": {version}"#));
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
        assert!(serialized.contains(r#""version": 19"#));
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
        assert!(serialized.contains(r#""version": 19"#));
        assert!(serialized.contains(r#""git":"#));
        assert!(serialized.contains(r#""folder": "/data/lune/worktrees/app-1234/feat""#));
        assert_eq!(parse(&serialized), Ok(kept));

        let v18 = v19.replace(r#""version": 19"#, r#""version": 18"#);
        assert_eq!(
            parse(&v18),
            Err("it is of version 18, which holds no git clone".to_owned())
        );
    }
}
