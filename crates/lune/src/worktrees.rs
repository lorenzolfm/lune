use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

use lune_domain::mux::TerminalKey;
use lune_domain::projects::ProjectName;
use lune_domain::projects::ViewId;
use lune_domain::projects::WorktreeId;
use lune_domain::projects::{self, Argv, Dir, Holders, Name, Opens, OwnedFolder, ProjectId, Size};
use lune_domain::rows::{self, Holds, Project};
use lune_protocol::copy::{CatalogEntry, ServiceState, WorktreeOp, format as copy_format};
use lune_protocol::github::NameWithOwner;
use lune_protocol::status::RefusalScope;
use luned::api::ChangeProjectsResponse;
use luned::api::change_projects_request::RenameProject;
use luned::api::change_projects_request::{AddProject, AddWorktree, Change, CloseProject};
use luned::api::change_projects_request::{
    Bring, Join, MoveView, RenameTerminal, ReviveView, SleepView, WakeView,
};
use luned::api::change_projects_request::{
    CloseView, CloseWorktree, OpenScratch, OpenVisit, Pull, Start,
};
use luned::api::change_projects_request::{ReorderProjects, ReorderTerminals, ReorderWorktrees};
use luned::api::change_projects_response::Made;
use luned::api::clone_repository_response::Landed as ClonedAnswered;
use luned::api::make_worktree_response::Landed as Answered;
use luned::api::projects::Held;
use luned::api::{
    self, ChangeProjectsRequest, CloneRepositoryRequest, ListWorkRequest, MakeWorktreeRequest,
    NewProjectRequest, On, PromoteScratchRequest, ReadDiffRequest, StartScratchRequest, Version,
};
use luned::changes::{Unadded, Unchanged};
use luned::links::{self, Branch, Unready};
use luned::projects::Opened;
use luned::repositories::{CLONE_PATIENCE, NewFolder, OWNED_FOLDER};
use luned::work::{self, Listed};
use luned::{AskNumber, Beside, Echoed, FocusAsked, Heard, Laid, Shared, Unasked};
use tonic::{Code, Status};

use crate::daemon;
use crate::machines::Machine;
use crate::review::LoadedDiff;
use crate::sidebar::Reorder;

const WORK_PATIENCE: Duration = work::ANSWERED_MAX.saturating_add(daemon::ASKING.waits());

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Folder {
    Home(projects::Below),
    At(projects::Dir),
}

impl Folder {
    #[must_use]
    pub fn typed(typed: &str) -> Option<Folder> {
        let folder = typed.trim();
        if let Some(below) = projects::Dir::below_home(folder) {
            let below = projects::Below::parse(below.trim_matches('/')).ok()?;
            let held = below.is_own() || below.as_str() == OWNED_FOLDER;
            return (!held).then_some(Folder::Home(below));
        }
        projects::Dir::parse_normalized(folder).ok().map(Folder::At)
    }

    #[must_use]
    pub fn is_in(&self, owned: Option<&OwnedFolder>) -> bool {
        let mut folders = owned.into_iter().flat_map(OwnedFolder::folders);
        match self {
            Folder::Home(_) => false,
            Folder::At(at) => folders.any(|folder| at.below(folder).is_some()),
        }
    }
}

impl fmt::Display for Folder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Folder::Home(below) => write!(f, "~/{}", below.as_str()),
            Folder::At(at) => f.write_str(at.as_str()),
        }
    }
}

impl From<&projects::Dir> for Folder {
    fn from(path: &projects::Dir) -> Folder {
        Folder::At(path.clone())
    }
}

pub fn said_unmade(unchanged: Unchanged, what: &str) -> String {
    unchanged.said(
        &format!("no {what} made"),
        &format!("the {what} may be made"),
    )
}

pub fn said_unopened(unchanged: Unchanged, folder: &Dir, tab: &str) -> String {
    match unchanged {
        Unchanged::Refused(why) => unopened(folder, tab, &why),
        Unchanged::InDoubt(why) => format!("{why}, so {folder}, {tab}'s worktree, may be opened"),
    }
}

enum Tried {
    Went(String),
    Failed(String),
}

impl From<String> for Tried {
    fn from(why: String) -> Tried {
        Tried::Failed(why)
    }
}

impl Tried {
    fn said(self) -> String {
        match self {
            Tried::Went(why) | Tried::Failed(why) => why,
        }
    }
}

fn twice<T>(mut tried: impl FnMut() -> Result<T, Tried>) -> Result<T, String> {
    match tried() {
        Err(Tried::Went(_)) => tried().map_err(Tried::said),
        done => done.map_err(Tried::said),
    }
}

fn in_kept<T>(path: &Path, project: ProjectId, made: Result<T, String>) -> Result<T, Tried> {
    let why = match made {
        Ok(made) => return Ok(made),
        Err(why) => why,
    };
    let went = kept(path)?.iter().all(|it| it.id != project);
    Err(if went {
        Tried::Went(why)
    } else {
        Tried::Failed(why)
    })
}

fn on_current<T, E>(
    path: &Path,
    asking: impl AsyncFnOnce(&Shared) -> Result<T, E>,
) -> Result<Result<T, E>, String> {
    luned::tasks::shared().block_on(async {
        let daemon = daemon::current(path).await?.daemon;
        Ok(asking(&daemon).await)
    })
}

async fn answered_within<T, E>(
    within: Duration,
    answer: impl Future<Output = Result<T, E>>,
    late: impl FnOnce(String) -> E,
) -> Result<T, E> {
    let answered = tokio::time::timeout(within, answer).await;
    answered.map_err(|_| late(luned::unanswered(within)))?
}

pub fn kept(path: &Path) -> Result<Vec<Project>, String> {
    rows::listed(&kept_as_said(path)?)
}

pub fn holders(path: &Path) -> Result<Holders, String> {
    Holders::of_api(&kept_as_said(path)?)
}

fn kept_as_said(path: &Path) -> Result<Vec<api::Project>, String> {
    on_current(path, async |daemon| {
        let host = daemon
            .snapshot(daemon::ASKING, luned::LocalWatch::Client)
            .await
            .map_err(|error| error.said(None))?
            .into_host();
        match host.projects.and_then(|projects| projects.held) {
            Some(Held::Kept(kept)) => Ok(kept.projects),
            Some(Held::Unkept(why)) => {
                luned::log::say(&format!("luned keeps no projects: {why}"));
                Err(copy_format(CatalogEntry::Worktree(WorktreeOp::ProjectsUnavailable)).render())
            }
            None => {
                luned::log::say("luned is older than its projects");
                Err(copy_format(CatalogEntry::Worktree(WorktreeOp::ProjectsUnavailable)).render())
            }
        }
    })
    .unwrap_or_else(Err)
}

fn change_answered<E: From<Unchanged>>(
    path: &Path,
    on: Option<On>,
    change: Change,
    read: fn(&Unasked) -> E,
) -> Result<ChangeProjectsResponse, E> {
    let request = ChangeProjectsRequest {
        on,
        change: Some(change),
    };
    let answered = on_current(path, async |daemon| {
        daemon
            .change_projects(daemon::ASKING, request)
            .await
            .map_err(|unasked| read(&unasked))
    });
    answered.unwrap_or_else(|unasked| Err(E::from(Unchanged::Refused(unasked))))
}

fn changed_on(path: &Path, on: Option<On>, change: Change) -> Result<Option<Made>, Unchanged> {
    let answered = change_answered(path, on, change, Unchanged::of_asked)?;
    if let Some(opened) = answered.opened {
        luned::log::say(&format!(
            "worktree RPC unexpected opened payload when nothing should be opened: {opened:?}"
        ));
        return Err(Unchanged::InDoubt(plain(WorktreeOp::UnexpectedOpen)));
    }
    Ok(answered.made)
}

fn add_project(path: &Path, dir: &str, name: Option<&str>) -> Result<ProjectId, Unadded> {
    let (dir, name) = (dir.to_owned(), name.map(str::to_owned));
    let change = Change::AddProject(AddProject { dir, name });
    let answered = change_answered(path, None, change, Unadded::of_asked)?;
    project_of(answered.made).map_err(Unadded::from)
}

fn project_of(made: Option<Made>) -> Result<ProjectId, Unchanged> {
    match made {
        Some(Made::Project(made)) => {
            ProjectId::of(made).ok_or_else(|| Unchanged::InDoubt(zero("project")))
        }
        made => Err(unread(made, "project")),
    }
}

fn plain(op: WorktreeOp) -> String {
    copy_format(CatalogEntry::Worktree(op)).summary().to_owned()
}

fn zero(made: &str) -> String {
    luned::log::say(&format!("worktree RPC returned invalid {made} id 0"));
    plain(WorktreeOp::InvalidId)
}

fn unread(answer: Option<Made>, wanted: &str) -> Unchanged {
    luned::log::say(&format!(
        "worktree RPC unexpected answer {answer:?} while expecting {wanted}"
    ));
    Unchanged::InDoubt(plain(WorktreeOp::UnexpectedResponse))
}

fn landed(made: Option<Made>) -> Result<Landed, Unchanged> {
    let id = |id| WorktreeId::of(id).ok_or_else(|| Unchanged::InDoubt(zero("worktree")));
    match made {
        Some(Made::Worktree(made)) => id(made).map(Landed::Made),
        Some(Made::Found(found)) => id(found).map(Landed::Found),
        made => Err(unread(made, "worktree")),
    }
}

pub fn add_worktree(
    path: &Path,
    machine: &Machine,
    (project, folder): (ProjectId, &str),
) -> Result<Landed, String> {
    let (project, folder) = (project.get(), folder.to_owned());
    let opens = Some(Opens::Shell.to_api());
    let change = Change::AddWorktree(AddWorktree {
        project,
        folder,
        name: None,
        opens,
    });
    let added = changed_on(path, on(machine), change).and_then(landed);
    added.map_err(|unchanged| said_unmade(unchanged, "worktree"))
}

fn branched_target(
    path: &Path,
    machine: &Machine,
    project: u64,
    folder: Option<String>,
    branch: &Branch,
) -> Result<Landed, String> {
    let (on, branch) = (on(machine), branch.as_str().to_owned());
    let request = MakeWorktreeRequest {
        on,
        project,
        branch,
        opens: None,
        folder,
    };
    let late = |late: String| Unready::InDoubt(format!("{late}, so the worktree may be made"));
    let asking = async |daemon: &Shared| {
        let mut answer = daemon
            .make_worktree(daemon::ASKING, request)
            .await
            .map_err(|unasked| unbranched_asked(&unasked))?;
        let answered = answered_within(
            links::WORKTREE_PATIENCE,
            async { answer.message().await.map_err(|status| unbranched(&status)) },
            late,
        )
        .await?;
        let unsaid = || {
            luned::log::say("make_worktree RPC ended with no worktree");
            late(plain(WorktreeOp::MissingResult))
        };
        let id = |id| WorktreeId::of(id).ok_or_else(|| late(zero("worktree")));
        match answered
            .and_then(|answered| answered.landed)
            .ok_or_else(unsaid)?
        {
            Answered::Made(made) | Answered::Started(made) => id(made).map(Landed::Made),
            Answered::Found(found) => id(found).map(Landed::Found),
        }
    };
    let made = on_current(path, asking).unwrap_or_else(|unasked| Err(Unready::Failed(unasked)));
    made.map_err(|unready| match unready {
        Unready::Nowhere(why) | Unready::Failed(why) => format!("no worktree made: {why}"),
        Unready::InDoubt(why) => why,
    })
}

pub fn branched(
    path: &Path,
    machine: &Machine,
    project: ProjectId,
    branch: &Branch,
) -> Result<Landed, String> {
    branched_target(path, machine, project.get(), None, branch)
}

pub fn branched_at(
    path: &Path,
    machine: &Machine,
    folder: &Folder,
    branch: &Branch,
) -> Result<Landed, String> {
    branched_target(path, machine, 0, Some(folder.to_string()), branch)
}

pub fn work(path: &Path, machine: &Machine, project: ProjectId) -> Result<Listed, String> {
    let request = ListWorkRequest {
        on: on(machine),
        project: project.get(),
    };
    let asking = async |daemon: &Shared| {
        let mut answer = daemon
            .list_work(daemon::ASKING, request)
            .await
            .map_err(|unasked| unasked.said(None))?;
        let listed = answered_within(
            WORK_PATIENCE,
            async {
                answer
                    .message()
                    .await
                    .map_err(|status| status.message().to_owned())
            },
            |late| late,
        )
        .await?;
        let listed = listed.ok_or_else(|| {
            luned::log::say("list_work RPC ended with no list");
            copy_format(CatalogEntry::Worktree(WorktreeOp::MissingResult)).render()
        })?;
        Listed::of(listed)
    };
    on_current(path, asking).unwrap_or_else(Err)
}

fn unbranched_asked(unasked: &Unasked) -> Unready {
    match unasked {
        Unasked::Unsent(unsent) => Unready::Failed(unsent.to_string()),
        Unasked::Asked(status) => unbranched(status),
    }
}

pub fn read_diff(
    path: &Path,
    machine: &Machine,
    worktree: WorktreeId,
) -> Result<Arc<LoadedDiff>, String> {
    let request = ReadDiffRequest {
        on: on(machine),
        worktree: worktree.get(),
    };
    let asking = async |daemon: &Shared| {
        let mut answer = daemon
            .read_diff(daemon::ASKING, request)
            .await
            .map_err(|unasked| unasked.said(None))?;
        let read = answered_within(
            WORK_PATIENCE,
            async {
                answer
                    .message()
                    .await
                    .map_err(|status| status.message().to_owned())
            },
            |late| late,
        )
        .await?;
        let read = read.ok_or_else(|| {
            luned::log::say("read_diff RPC ended with no patch");
            copy_format(CatalogEntry::Worktree(WorktreeOp::MissingResult)).render()
        })?;
        LoadedDiff::of_wire(read).map(Arc::new)
    };
    on_current(path, asking).unwrap_or_else(Err)
}

fn unbranched(status: &Status) -> Unready {
    let why = status.message().to_owned();
    match status.code() {
        Code::NotFound => Unready::Nowhere(why),
        Code::AlreadyExists => Unready::Failed(why),
        code if RefusalScope::Others.is_refusal_i32(code as i32) => Unready::Failed(why),
        _ => Unready::InDoubt(why),
    }
}

fn started_at(path: &Path, folder: &str) -> Result<Option<Landed>, String> {
    let start = Start {
        prepare_ship: false,
        folder: folder.to_owned(),
        name: None,
    };
    let started = changed_on(path, None, Change::Start(start)).and_then(|made| match made {
        Some(Made::Project(_)) => Ok(None),
        made => landed(made).map(Some),
    });
    started.map_err(|unchanged| said_unmade(unchanged, "worktree"))
}

pub fn closed(
    path: &Path,
    machine: &Machine,
    worktree: WorktreeId,
    seen: &[ViewId],
) -> Result<(), Unchanged> {
    changed_on(path, on(machine), close(worktree, seen)).map(drop)
}

pub fn closed_view(path: &Path, machine: &Machine, terminal: TerminalKey) -> Result<(), Unchanged> {
    let (id, made_at) = (terminal.id.get(), Some(terminal.made.into()));
    let terminal = Some(luned::api::TerminalKey { id, made_at });
    let change = Change::CloseView(CloseView {
        terminal,
        view: None,
    });
    changed_on(path, on(machine), change).map(drop)
}

pub fn closed_view_by_id(path: &Path, machine: &Machine, view: ViewId) -> Result<(), Unchanged> {
    let change = Change::CloseView(CloseView {
        terminal: None,
        view: Some(view.get()),
    });
    changed_on(path, on(machine), change).map(drop)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Revived {
    pub worktree: WorktreeId,
    pub view: ViewId,
}

pub fn revive_view(path: &Path, machine: &Machine) -> Result<Revived, Unchanged> {
    let change = Change::ReviveView(ReviveView {});
    change_answered(path, on(machine), change, Unchanged::of_asked).and_then(revived_of)
}

pub fn sleep_view(path: &Path, machine: &Machine, view: ViewId) -> Result<(), Unchanged> {
    let change = Change::SleepView(SleepView { view: view.get() });
    changed_on(path, on(machine), change).map(drop)
}

pub fn wake_view(path: &Path, machine: &Machine, view: ViewId) -> Result<(), Unchanged> {
    let change = Change::WakeView(WakeView { view: view.get() });
    changed_on(path, on(machine), change).map(drop)
}

pub fn move_view(
    path: &Path,
    machine: &Machine,
    view: ViewId,
    worktree: WorktreeId,
) -> Result<(), Unchanged> {
    let change = Change::MoveView(MoveView {
        view: view.get(),
        worktree: worktree.get(),
    });
    changed_on(path, on(machine), change).map(drop)
}

fn revived_of(answered: ChangeProjectsResponse) -> Result<Revived, Unchanged> {
    let ChangeProjectsResponse { made, opened, .. } = answered;
    let worktree = landed(made)?.worktree();
    let opened = Opened::of_api(opened).map_err(Unchanged::InDoubt)?;
    match opened {
        Some(Opened::View(view)) => Ok(Revived { worktree, view }),
        other => {
            luned::log::say(&format!(
                "revive_view RPC for worktree {worktree} returned unexpected payload: {other:?}"
            ));
            Err(Unchanged::InDoubt(plain(WorktreeOp::UnexpectedResponse)))
        }
    }
}

fn close(worktree: WorktreeId, seen: &[ViewId]) -> Change {
    let (worktree, seen) = (worktree.get(), seen.iter().map(|it| it.get()).collect());
    Change::CloseWorktree(CloseWorktree { worktree, seen })
}

pub fn closed_project(
    path: &Path,
    machine: &Machine,
    project: ProjectId,
    worktrees: &[WorktreeId],
    seen: &[ViewId],
) -> Result<(), Unchanged> {
    let project = project.get();
    let worktrees = worktrees.iter().map(|it| it.get()).collect();
    let seen = seen.iter().map(|it| it.get()).collect();
    let change = Change::CloseProject(CloseProject {
        project,
        worktrees,
        seen,
    });
    changed_on(path, on(machine), change).map(drop)
}

fn on(machine: &Machine) -> Option<On> {
    match machine {
        Machine::Local => None,
        Machine::Remote(destination) => Some(On {
            destination: destination.to_string(),
        }),
    }
}

pub fn reordered(
    path: &Path,
    machine: &Machine,
    order: &Reorder,
) -> Result<Option<Version>, Unchanged> {
    let change = match order {
        Reorder::Projects { seen, wanted } => {
            let ids = |ids: &[ProjectId]| ids.iter().map(|it| it.get()).collect();
            Change::ReorderProjects(ReorderProjects {
                projects: ids(wanted),
                seen: ids(seen),
            })
        }
        Reorder::Worktrees {
            project,
            seen,
            wanted,
        } => {
            let ids = |ids: &[WorktreeId]| ids.iter().map(|it| it.get()).collect();
            let (project, worktrees, seen) = (project.get(), ids(wanted), ids(seen));
            Change::ReorderWorktrees(ReorderWorktrees {
                project,
                worktrees,
                seen,
            })
        }
        Reorder::Views {
            worktree,
            seen,
            wanted,
        } => {
            let ids = |ids: &[ViewId]| ids.iter().map(|it| it.get()).collect();
            let (worktree, terminals, seen) = (worktree.get(), ids(wanted), ids(seen));
            Change::ReorderTerminals(ReorderTerminals {
                worktree,
                terminals,
                seen,
            })
        }
    };
    change_answered(path, on(machine), change, Unchanged::of_asked).map(|answered| answered.kept)
}

fn holds(dir: &Dir, folder: &Path) -> bool {
    folder.starts_with(dir.as_path())
}

fn at_folder(path: &Path, project: &Project, folder: &Dir) -> Result<Landing, Tried> {
    let dir = &project.dir;
    assert!(dir.below(folder).is_some(), "{folder} is in {dir}");
    let started = in_kept(path, project.id, started_at(path, folder.as_str()))?;
    Ok(started.map_or(Landing::Unopened(project.id), Landing::Worktree))
}

fn chosen(
    path: &Path,
    projects: &[Project],
    name: Option<&str>,
    cwd: &Path,
    folder: &str,
) -> Option<Result<Arrival, Tried>> {
    if let Some(name) = name
        && let Some(named) = projects
            .iter()
            .find(|project| project.name.as_str() == name)
    {
        return Some(Ok(Arrival::Home(named.id)));
    }
    let holding = projects.iter().find(|project| holds(&project.dir, cwd))?;
    let landed = match name {
        Some(name) => branched_in(path, holding, name),
        None => match Dir::parse_normalized(folder) {
            Ok(folder) => at_folder(path, holding, &folder),
            Err(why) => Err(Tried::Failed(why)),
        },
    };
    Some(landed.map(Arrival::of))
}

fn branched_in(path: &Path, holding: &Project, name: &str) -> Result<Landing, Tried> {
    assert_ne!(
        holding.name.as_str(),
        name,
        "a name a project has goes to that project"
    );
    match holding.holds {
        Holds::Clone { .. } => {}
        Holds::Folder(_) | Holds::Scratch(_) | Holds::Visit(_) => {
            let one = projects::folder_has_one_worktree(&holding.name);
            return Err(Tried::Failed(format!("{name} names no project, and {one}")));
        }
    }
    let branch = Branch::parse(name).map_err(|why| format!("no worktree made: {why}"))?;
    let made = branched(path, &Machine::Local, holding.id, &branch);
    made.map(Landing::Worktree).map_err(Tried::Failed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrival {
    Worktree(WorktreeId),
    Home(ProjectId),
}

impl Arrival {
    fn of(landing: Landing) -> Arrival {
        match landing {
            Landing::Worktree(landed) => Arrival::Worktree(landed.worktree()),
            Landing::Unopened(project) => Arrival::Home(project),
        }
    }
}

pub fn start(
    path: &Path,
    name: Option<&str>,
    cwd: &Path,
    seen: impl Fn(ProjectId) -> Option<SystemTime>,
) -> Result<Option<Arrival>, String> {
    let folder = cwd
        .to_str()
        .ok_or_else(|| format!("{} is not UTF-8", cwd.display()))?;
    let name = name.map(str::trim);
    twice(|| started(path, name, cwd, folder, &seen))
}

fn started(
    path: &Path,
    name: Option<&str>,
    cwd: &Path,
    folder: &str,
    seen: &impl Fn(ProjectId) -> Option<SystemTime>,
) -> Result<Option<Arrival>, Tried> {
    let projects = kept(path)?;
    if let Some(chosen) = chosen(path, &projects, name, cwd, folder) {
        return chosen.map(Some);
    }
    let Some(name) = name else {
        let last = |project: &&Project| seen(project.id);
        let held = projects
            .iter()
            .filter(|project| !project.worktrees().is_empty());
        let found = held
            .max_by_key(last)
            .and_then(|it| projects::last_used(it.uses()));
        return Ok(found.map(Arrival::Worktree));
    };
    let unmade = match add_project(path, folder, Some(name)) {
        Ok(_) => None,
        Err(Unadded::Unchanged(refused @ Unchanged::Refused(_))) => {
            return Err(Tried::Failed(said_unmade(refused, "project")));
        }
        Err(Unadded::Nests(why)) => Some(said_unmade(Unchanged::Refused(why), "project")),
        Err(Unadded::Unchanged(in_doubt @ Unchanged::InDoubt(_))) => {
            Some(said_unmade(in_doubt, "project"))
        }
    };
    let unlisted = |unlisted: String| Tried::Failed(unmade.clone().unwrap_or(unlisted));
    let projects = kept(path).map_err(unlisted)?;
    let unkept = || {
        format!(
            "luned made the project of {}, and keeps it nowhere",
            cwd.display()
        )
    };
    let unfound = unmade.unwrap_or_else(unkept);
    let chosen = chosen(path, &projects, Some(name), cwd, folder);
    chosen.unwrap_or(Err(Tried::Failed(unfound))).map(Some)
}

pub fn made_at(path: &Path, machine: &Machine, folder: &Folder) -> Result<Landing, String> {
    let start = Change::Start(Start {
        prepare_ship: false,
        folder: folder.to_string(),
        name: None,
    });
    landing(path, machine, start)
}

pub fn open_visit(path: &Path, machine: &Machine, folder: &Folder) -> Result<Landing, String> {
    let open = Change::OpenVisit(OpenVisit {
        dir: folder.to_string(),
        opens: Some(Opens::Shell.to_api()),
    });
    landing(path, machine, open)
}

pub fn open_scratch(path: &Path, machine: &Machine, dir: &Dir) -> Result<Landing, String> {
    let open = Change::OpenScratch(OpenScratch {
        dir: dir.to_string(),
        name: None,
        opens: Some(Opens::Shell.to_api()),
    });
    landing(path, machine, open)
}

pub fn ship_at(path: &Path, folder: &Dir) -> Result<Landing, String> {
    let start = Change::Start(Start {
        folder: folder.to_string(),
        name: None,
        prepare_ship: true,
    });
    landing(path, &Machine::Local, start)
}

pub fn join_ship(path: &Path, folder: &Dir, tab: &str) -> Result<Landed, String> {
    let join = Change::Join(Join {
        folder: folder.to_string(),
        opens: Some(Opens::Shell.to_api()),
        prepare_ship: true,
    });
    changed_on(path, None, join)
        .and_then(landed)
        .map_err(|unchanged| said_unopened(unchanged, folder, tab))
}

pub fn pull_ship(
    path: &Path,
    machine: &Machine,
    folder: &Dir,
    name: &str,
) -> Result<Pulled, String> {
    let pull = Change::Pull(Pull {
        folder: folder.to_string(),
        name: name.to_owned(),
        agent: None,
        prepare_ship: true,
    });
    changed_on(path, on(machine), pull)
        .and_then(landed)
        .map(|landed| Pulled::Went(landed.worktree()))
        .map_err(|unchanged| said_unopened(unchanged, folder, name))
}

fn landing(path: &Path, machine: &Machine, start: Change) -> Result<Landing, String> {
    let made = changed_on(path, on(machine), start).and_then(|made| match made {
        Some(Made::Project(_)) => project_of(made).map(Landing::Unopened),
        made => landed(made).map(Landing::Worktree),
    });
    made.map_err(|unchanged| said_unmade(unchanged, "worktree"))
}

pub fn cloned(
    path: &Path,
    machine: &Machine,
    repository: &NameWithOwner,
    opens: &Opens,
) -> Result<Landing, String> {
    assert!(
        !repository.owner().starts_with('-'),
        "a repository owner never starts with a dash"
    );
    let request = CloneRepositoryRequest {
        on: on(machine),
        owner: repository.owner().to_owned(),
        name: repository.name().to_owned(),
        opens: Some(opens.to_api()),
    };
    let late = |late: String| Unready::InDoubt(format!("{late}, so {repository} may be cloned"));
    let asking = async |daemon: &Shared| {
        let mut answer = daemon
            .clone_repository(daemon::ASKING, request)
            .await
            .map_err(|unasked| unbranched_asked(&unasked))?;
        let answered = answered_within(
            CLONE_PATIENCE,
            async { answer.message().await.map_err(|status| unbranched(&status)) },
            late,
        )
        .await?;
        let unsaid = || {
            luned::log::say("clone_repository RPC ended with no cloned project");
            late(plain(WorktreeOp::MissingResult))
        };
        match answered
            .and_then(|answered| answered.landed)
            .ok_or_else(unsaid)?
        {
            ClonedAnswered::Worktree(id) => WorktreeId::of(id)
                .ok_or_else(|| late(zero("worktree")))
                .map(Landed::Made)
                .map(Landing::Worktree),
            ClonedAnswered::Project(id) => ProjectId::of(id)
                .ok_or_else(|| late(zero("project")))
                .map(Landing::Unopened),
        }
    };
    let made = on_current(path, asking).unwrap_or_else(|unasked| Err(Unready::Failed(unasked)));
    made.map_err(|unready| match unready {
        Unready::Nowhere(why) | Unready::Failed(why) => {
            format!("nothing cloned for {repository}: {why}")
        }
        Unready::InDoubt(why) => why,
    })
}

pub fn made_new(
    path: &Path,
    machine: &Machine,
    folder: &NewFolder,
    opens: &Opens,
) -> Result<Landing, String> {
    let request = NewProjectRequest {
        on: on(machine),
        name: folder.as_str().to_owned(),
        opens: Some(opens.to_api()),
    };
    let named = folder.target();
    let late = |late: String| Unready::InDoubt(format!("{late}, so {named} may be made"));
    let asking = async |daemon: &Shared| {
        let mut answer = daemon
            .new_project(daemon::ASKING, request)
            .await
            .map_err(|unasked| unbranched_asked(&unasked))?;
        let answered = answered_within(
            CLONE_PATIENCE,
            async { answer.message().await.map_err(|status| unbranched(&status)) },
            late,
        )
        .await?;
        let unsaid = || {
            luned::log::say("new_project RPC ended with no new project");
            late(plain(WorktreeOp::MissingResult))
        };
        let worktree = answered.ok_or_else(unsaid)?.worktree;
        WorktreeId::of(worktree)
            .ok_or_else(|| late(zero("worktree")))
            .map(Landed::Made)
            .map(Landing::Worktree)
    };
    let made = on_current(path, asking).unwrap_or_else(|unasked| Err(Unready::Failed(unasked)));
    made.map_err(|unready| match unready {
        Unready::Nowhere(why) | Unready::Failed(why) => {
            format!("no project made at {named}: {why}")
        }
        Unready::InDoubt(why) => why,
    })
}

pub fn start_scratch(
    path: &Path,
    machine: &Machine,
    prompt: &str,
    opens: &Opens,
) -> Result<Landing, String> {
    let request = StartScratchRequest {
        on: on(machine),
        prompt: prompt.to_owned(),
        opens: Some(opens.to_api()),
    };
    let late = |late: String| Unready::InDoubt(format!("{late}, so scratch run may have started"));
    let asking = async |daemon: &Shared| {
        let answered = answered_within(
            daemon::ASKING.waits(),
            async {
                daemon
                    .start_scratch(daemon::ASKING, request)
                    .await
                    .map_err(|unasked| unbranched_asked(&unasked))
            },
            late,
        )
        .await?;
        WorktreeId::of(answered.worktree)
            .ok_or_else(|| late(zero("worktree")))
            .map(Landed::Made)
            .map(Landing::Worktree)
    };
    let made = on_current(path, asking).unwrap_or_else(|unasked| Err(Unready::Failed(unasked)));
    made.map_err(|unready| match unready {
        Unready::Nowhere(why) | Unready::Failed(why) => {
            format!("no scratch run started: {why}")
        }
        Unready::InDoubt(why) => why,
    })
}

pub fn promote_scratch(
    path: &Path,
    machine: &Machine,
    scratch_dir: &Dir,
    folder: &NewFolder,
    opens: &Opens,
) -> Result<Landing, String> {
    let request = PromoteScratchRequest {
        on: on(machine),
        dir: scratch_dir.to_string(),
        name: folder.as_str().to_owned(),
        opens: Some(opens.to_api()),
    };
    let named = folder.target();
    let late = |late: String| Unready::InDoubt(format!("{late}, so {named} may be made"));
    let asking = async |daemon: &Shared| {
        let mut answer = daemon
            .promote_scratch(daemon::ASKING, request)
            .await
            .map_err(|unasked| unbranched_asked(&unasked))?;
        let answered = answered_within(
            CLONE_PATIENCE,
            async { answer.message().await.map_err(|status| unbranched(&status)) },
            late,
        )
        .await?;
        let unsaid = || {
            luned::log::say("promote_scratch RPC ended with no promoted project");
            late(plain(WorktreeOp::MissingResult))
        };
        let worktree = answered.ok_or_else(unsaid)?.worktree;
        WorktreeId::of(worktree)
            .ok_or_else(|| late(zero("worktree")))
            .map(Landed::Made)
            .map(Landing::Worktree)
    };
    let made = on_current(path, asking).unwrap_or_else(|unasked| Err(Unready::Failed(unasked)));
    made.map_err(|unready| match unready {
        Unready::Nowhere(why) | Unready::Failed(why) => {
            format!("no project promoted to {named}: {why}")
        }
        Unready::InDoubt(why) => why,
    })
}

pub fn pulled(
    path: &Path,
    machine: &Machine,
    cwd: &Dir,
    name: &str,
    agent: Option<&Argv>,
) -> Result<Pulled, String> {
    let change = Change::Pull(Pull {
        prepare_ship: false,
        folder: cwd.to_string(),
        name: name.to_owned(),
        agent: agent.map(Argv::to_api),
    });
    let pulled =
        change_answered(path, on(machine), change, Unchanged::of_asked).and_then(pulled_of);
    match pulled {
        Ok(Pulled::Unopened { worktree, why }) => {
            let why = format!("{cwd} is {name}'s worktree, and its command does not run: {why}");
            Ok(Pulled::Unopened { worktree, why })
        }
        Ok(pulled @ (Pulled::Went(_) | Pulled::Opened { .. })) => Ok(pulled),
        Err(unchanged) => Err(said_unopened(unchanged, cwd, name)),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pulled {
    Went(WorktreeId),
    Opened { worktree: WorktreeId, view: ViewId },
    Unopened { worktree: WorktreeId, why: String },
}

fn pulled_of(answered: ChangeProjectsResponse) -> Result<Pulled, Unchanged> {
    let ChangeProjectsResponse { made, opened, .. } = answered;
    let opened = Opened::of_api(opened).map_err(Unchanged::InDoubt)?;
    match (landed(made)?, opened) {
        (Landed::Made(worktree) | Landed::Found(worktree), None) => Ok(Pulled::Went(worktree)),
        (Landed::Found(worktree), Some(Opened::View(view))) => {
            Ok(Pulled::Opened { worktree, view })
        }
        (Landed::Found(worktree), Some(Opened::Unopened(why))) => {
            Ok(Pulled::Unopened { worktree, why })
        }
        (Landed::Made(worktree), Some(opened)) => {
            luned::log::say(&format!(
                "pull RPC created worktree {worktree} and also returned unexpected opened payload: {opened:?}"
            ));
            Err(Unchanged::InDoubt(plain(WorktreeOp::UnexpectedResponse)))
        }
    }
}

pub fn unopened(folder: &Dir, tab: &str, why: &str) -> String {
    format!("{folder} is {tab}'s worktree, and it is not opened: {why}")
}

pub fn real(cwd: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(cwd).map_err(|error| format!("{}: {error}", cwd.display()))
}

fn unmade(answered: ChangeProjectsResponse) -> Result<(), Unchanged> {
    match (answered.made, answered.opened) {
        (None, None) => Ok(()),
        (Some(made), _) => {
            luned::log::say(&format!(
                "worktree RPC returned unexpected made payload when nothing should be made: {made:?}"
            ));
            Err(Unchanged::InDoubt(plain(WorktreeOp::UnexpectedCreate)))
        }
        (None, Some(opened)) => {
            luned::log::say(&format!(
                "worktree RPC returned unexpected opened payload when nothing should be opened: {opened:?}"
            ));
            Err(Unchanged::InDoubt(plain(WorktreeOp::UnexpectedOpen)))
        }
    }
}

pub fn renamed_project(
    path: &Path,
    machine: &Machine,
    project: ProjectId,
    to: &ProjectName,
) -> Result<(), Unchanged> {
    let (project, to) = (project.get(), to.as_str().to_owned());
    change_answered(
        path,
        on(machine),
        Change::RenameProject(RenameProject { project, to }),
        Unchanged::of_asked,
    )
    .and_then(unmade)
}

pub fn renamed_worktree(
    path: &Path,
    machine: &Machine,
    worktree: WorktreeId,
    to: Option<&Name>,
) -> Result<(), Unchanged> {
    let (worktree, to) = (worktree.get(), to.map(|to| to.as_str().to_owned()));
    let renames = luned::api::change_projects_request::RenameWorktree { worktree, to };
    change_answered(
        path,
        on(machine),
        Change::RenameWorktree(renames),
        Unchanged::of_asked,
    )
    .and_then(unmade)
}

pub fn renamed_terminal(
    path: &Path,
    machine: &Machine,
    terminal: ViewId,
    to: Option<&Name>,
) -> Result<(), Unchanged> {
    let (terminal, to) = (terminal.get(), to.map(|to| to.as_str().to_owned()));
    change_answered(
        path,
        on(machine),
        Change::RenameTerminal(RenameTerminal { terminal, to }),
        Unchanged::of_asked,
    )
    .and_then(unmade)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    Worktree(Landed),
    Unopened(ProjectId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landed {
    Made(WorktreeId),
    Found(WorktreeId),
}

impl Landed {
    pub fn worktree(self) -> WorktreeId {
        match self {
            Landed::Found(worktree) | Landed::Made(worktree) => worktree,
        }
    }
}

pub fn worked_in(path: &Path, folder: &Path, opens: &Opens) -> Result<Landed, String> {
    let folder = folder
        .to_str()
        .ok_or_else(|| format!("{} is not UTF-8", folder.display()))?;
    let folder = Dir::parse(folder)?;
    joined(path, &folder, opens).map_err(|unchanged| match unchanged {
        Unchanged::Refused(why) => why,
        Unchanged::InDoubt(why) => format!("{why}, so luned may keep {folder} as a worktree"),
    })
}

pub fn joined_as(path: &Path, folder: &Dir, tab: &str, opens: &Opens) -> Result<Landed, String> {
    joined(path, folder, opens).map_err(|unchanged| said_unopened(unchanged, folder, tab))
}

fn joined(path: &Path, folder: &Dir, opens: &Opens) -> Result<Landed, Unchanged> {
    let change = Change::Join(Join {
        prepare_ship: false,
        folder: folder.as_str().to_owned(),
        opens: Some(opens.to_api()),
    });
    changed_on(path, None, change).and_then(landed)
}

pub fn dirs(path: &Path) -> Result<Vec<Dir>, String> {
    Ok(kept(path)?
        .iter()
        .map(|project| project.dir.clone())
        .collect())
}

pub fn folder_of(path: &Path, worktree: WorktreeId) -> Result<PathBuf, String> {
    let projects = kept(path)?;
    let mut worktrees = projects.iter().flat_map(Project::worktrees);
    let found = worktrees.find(|it| it.id == worktree);
    let found = found.ok_or_else(|| format!("luned keeps no worktree {worktree}"))?;
    Ok(PathBuf::from(found.folder.as_str()))
}

pub enum Went {
    Taken,
    Elsewhere,
}

pub fn bring(path: &Path, worktree: WorktreeId, from: TerminalKey) -> Result<Went, Unchanged> {
    let from = luned::api::TerminalKey {
        id: from.id.get(),
        made_at: Some(from.made.into()),
    };
    let change = Change::Bring(Bring {
        worktree: worktree.get(),
        from: Some(from),
    });
    changed_on(path, None, change).and_then(|made| match made {
        Some(Made::Taken(taken)) if taken == worktree.get() => Ok(Went::Taken),
        Some(Made::Untaken(())) => Ok(Went::Elsewhere),
        made => Err(unread(made, "taken worktree")),
    })
}

const OPENING: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    IfEmpty,
    Tab,
}

enum Asking {
    Unsent(FocusAsked),
    Sent {
        before: BTreeSet<ViewId>,
        asked: AskNumber,
    },
}

pub fn opened(
    path: &Path,
    worktree: WorktreeId,
    opens: Opens,
    opening: Opening,
) -> Result<(), String> {
    open_in(path, worktree, opens, opening).map(drop)
}

pub fn opened_in_tab(path: &Path, worktree: WorktreeId, opens: Opens) -> Result<ViewId, String> {
    let made = open_in(path, worktree, opens, Opening::Tab)?;
    made.ok_or_else(|| "luned opened no view of its own".to_owned())
}

fn open_in(
    path: &Path,
    worktree: WorktreeId,
    opens: Opens,
    opening: Opening,
) -> Result<Option<ViewId>, String> {
    let folder = luned::folder::open(path).map_err(|refusal| refusal.to_string())?;
    let folder = folder
        .ok_or_else(|| copy_format(CatalogEntry::Service(ServiceState::NotRunning)).render())?;
    let size = Size::of(80, 24).expect("80 by 24 cells is a size");
    let (heard, hearing) = mpsc::channel();
    let at = luned::Where::Here { runs_in: None };
    let unvisited = true;
    let mut show = luned::show(folder, at, worktree, size, unvisited, move |it| {
        drop(heard.send(it));
    });
    let beside = match opening {
        Opening::IfEmpty => Beside::Alone,
        Opening::Tab => Beside::Tab,
    };
    let mut asking = Asking::Unsent(FocusAsked::Open { beside, opens });
    let until = Instant::now() + OPENING;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        let late = |_| format!("luned opened no terminal in {}s", OPENING.as_secs());
        match hearing.recv_timeout(left).map_err(late)? {
            Heard::Laid { laid, .. } if laid.worktree() != worktree => {
                let other = laid.worktree();
                return Err(format!("luned laid out worktree {other}, not {worktree}"));
            }
            Heard::Laid { laid, heard } => {
                asking = match (asking, opening) {
                    (Asking::Unsent(_), Opening::IfEmpty) if !laid.is_empty() => return Ok(None),
                    (Asking::Unsent(open), Opening::IfEmpty | Opening::Tab) => {
                        let before = laid.views().map(|view| view.id).collect();
                        let asked = show.ask_focus(open);
                        Asking::Sent { before, asked }
                    }
                    (Asking::Sent { before, asked }, _) if !heard_through(heard, asked) => {
                        Asking::Sent { before, asked }
                    }
                    (Asking::Sent { before, .. }, _) => return made_in(&laid, &before, opening),
                };
            }
            Heard::Edged { .. } | Heard::Sent(_) => {}
            Heard::Left(gone) => return Err(format!("worktree {gone} is gone")),
            Heard::Refused { why, .. } => return Err(format!("luned refused: {why}")),
            Heard::Forgotten(why) | Heard::Lost(why) => return Err(why),
        }
    }
}

fn heard_through(heard: Echoed, asked: AskNumber) -> bool {
    match heard {
        Echoed::Unnumbered => true,
        Echoed::Through(through) => through >= asked,
    }
}

fn made_in(
    laid: &Laid,
    before: &BTreeSet<ViewId>,
    opening: Opening,
) -> Result<Option<ViewId>, String> {
    let focused = laid.focused().map(|view| view.id);
    match (focused.filter(|view| !before.contains(view)), opening) {
        (Some(view), _) => Ok(Some(view)),
        (None, Opening::IfEmpty) => Ok(None),
        (None, Opening::Tab) => {
            Err("luned heard the ask to open a view, and focused no new one".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(status: &Status) -> String {
        said_unmade(Unchanged::of(status), "project")
    }

    #[test]
    fn only_a_refusal_from_luned_says_nothing_was_made() {
        let refused = Status::failed_precondition("it said no");
        assert_eq!(said(&refused), "no project made: it said no");
        let nests = Status::already_exists("/a/b is inside /a");
        assert_eq!(said(&nests), "no project made: /a/b is inside /a");
        let doubt = Status::unavailable("it dropped");
        assert_eq!(said(&doubt), "it dropped, so the project may be made");
        let timed_out = Status::deadline_exceeded("luned did not answer in 5s");
        let late = "luned did not answer in 5s, so the project may be made";
        assert_eq!(said(&timed_out), late);

        let folder = Dir::parse("/w/cdk/issue-5").unwrap();
        let unopened = |status: &Status| said_unopened(Unchanged::of(status), &folder, "#5");
        let left = "/w/cdk/issue-5 is #5's worktree, and it is not opened: it said no";
        assert_eq!(
            unopened(&refused),
            left,
            "a pull refused leaves the worktree made"
        );
        let maybe = "it dropped, so /w/cdk/issue-5, #5's worktree, may be opened";
        assert_eq!(
            unopened(&doubt),
            maybe,
            "a pull answered late may have opened it"
        );
    }

    #[test]
    fn a_late_answer_says_the_change_may_be_made() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let never = std::future::pending::<Result<Option<Made>, Unchanged>>();
        let late = runtime.block_on(answered_within(Duration::ZERO, never, Unchanged::InDoubt));
        let said = late.map_err(|unchanged| said_unmade(unchanged, "worktree"));
        let late = "luned did not answer in 0s, so the worktree may be made";
        assert_eq!(said, Err(late.to_owned()));
    }

    #[test]
    fn an_answer_that_names_no_such_thing_says_it_cannot_be_read() {
        use lune_protocol::copy::{has_banned_term, has_debug_braces};

        let unexpected = plain(WorktreeOp::UnexpectedResponse);
        let invalid_id = plain(WorktreeOp::InvalidId);
        let said = |unchanged| said_unmade(unchanged, "worktree");
        let missing = landed(None).map_err(said).unwrap_err();
        assert_eq!(
            missing,
            format!("{unexpected}, so the worktree may be made")
        );
        assert_eq!(has_banned_term(&missing), None, "{missing}");
        assert!(!has_debug_braces(&missing), "{missing}");

        let zero_wt = landed(Some(Made::Worktree(0))).map_err(said).unwrap_err();
        assert_eq!(
            zero_wt,
            format!("{invalid_id}, so the worktree may be made")
        );
        assert_eq!(has_banned_term(&zero_wt), None, "{zero_wt}");
        assert!(!has_debug_braces(&zero_wt), "{zero_wt}");

        let said = |unchanged| said_unmade(unchanged, "project");
        let project = project_of(Some(Made::Taken(4))).map_err(said).unwrap_err();
        assert_eq!(project, format!("{unexpected}, so the project may be made"));
        assert_eq!(has_banned_term(&project), None, "{project}");
        assert!(!has_debug_braces(&project), "{project}");
        assert!(matches!(project_of(Some(Made::Project(4))), Ok(id) if id.get() == 4));
        assert!(matches!(landed(Some(Made::Found(5))), Ok(Landed::Found(id)) if id.get() == 5));
        let revived = |made, opened| {
            revived_of(ChangeProjectsResponse {
                made,
                kept: None,
                opened,
            })
        };
        let view = Some(luned::api::change_projects_response::Opened::View(9));
        assert_eq!(
            revived(Some(Made::Found(5)), view.clone()),
            Ok(Revived {
                worktree: WorktreeId::of(5).unwrap(),
                view: ViewId::of(9).unwrap(),
            })
        );
        assert_eq!(
            revived(Some(Made::Worktree(6)), view),
            Ok(Revived {
                worktree: WorktreeId::of(6).unwrap(),
                view: ViewId::of(9).unwrap(),
            })
        );
        let revived_none = revived(Some(Made::Found(5)), None).unwrap_err();
        assert!(matches!(revived_none, Unchanged::InDoubt(_)));
        if let Unchanged::InDoubt(why) = revived_none {
            assert_eq!(has_banned_term(&why), None, "{why}");
            assert!(!has_debug_braces(&why), "{why}");
        }
        let zero_view = Some(luned::api::change_projects_response::Opened::View(0));
        assert!(matches!(
            revived(Some(Made::Found(5)), zero_view),
            Err(Unchanged::InDoubt(_))
        ));
    }

    #[test]
    fn a_pull_goes_to_its_worktree_and_a_found_one_says_what_its_command_opened() {
        use luned::api::change_projects_response::Opened as Said;
        let answer = |made, opened| ChangeProjectsResponse {
            made,
            opened,
            kept: None,
        };
        let (worktree, view) = (WorktreeId::of(5).unwrap(), ViewId::of(9).unwrap());
        let made = answer(Some(Made::Worktree(5)), None);
        assert_eq!(pulled_of(made), Ok(Pulled::Went(worktree)));
        let found = answer(Some(Made::Found(5)), None);
        assert_eq!(pulled_of(found), Ok(Pulled::Went(worktree)));
        let opened = answer(Some(Made::Found(5)), Some(Said::View(9)));
        assert_eq!(pulled_of(opened), Ok(Pulled::Opened { worktree, view }));
        let unopened = answer(
            Some(Made::Found(5)),
            Some(Said::Unopened("no room".to_owned())),
        );
        let why = "no room".to_owned();
        assert_eq!(pulled_of(unopened), Ok(Pulled::Unopened { worktree, why }));
        let zero = Unchanged::InDoubt("opened: it names view 0".to_owned());
        assert_eq!(
            pulled_of(answer(Some(Made::Found(5)), Some(Said::View(0)))),
            Err(zero)
        );
        let both = answer(Some(Made::Worktree(5)), Some(Said::View(9)));
        let both = pulled_of(both).unwrap_err();
        assert_eq!(
            both,
            Unchanged::InDoubt(plain(WorktreeOp::UnexpectedResponse))
        );
    }

    #[test]
    fn unmade_accepts_empty_reply_and_rejects_made_or_opened_replies() {
        use luned::api::change_projects_response::Opened as Said;

        let answer = |made, opened| ChangeProjectsResponse {
            made,
            kept: None,
            opened,
        };
        assert_eq!(unmade(answer(None, None)), Ok(()));
        for reply in [Made::Project(1), Made::Worktree(2), Made::Found(3)] {
            let error = unmade(answer(Some(reply), None)).unwrap_err();
            assert_eq!(
                error,
                Unchanged::InDoubt(plain(WorktreeOp::UnexpectedCreate))
            );
        }
        for opened in [Said::View(9), Said::Unopened("no terminal".to_owned())] {
            let error = unmade(answer(None, Some(opened))).unwrap_err();
            assert_eq!(error, Unchanged::InDoubt(plain(WorktreeOp::UnexpectedOpen)));
        }
    }
}
