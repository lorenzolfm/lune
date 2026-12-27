use std::fs::{self, File};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileTypeExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use base64::Engine as _;
use lune_domain::projects::Grouped;
use lune_mux::screen::{Ending, Glyph, SCROLLBACK_BYTES_NONE, Screen, Size, View};
use lune_waits::{Began, QUIET, Span, eventually, eventually_or_stalled, seen_within};
use luned::api;
use luned::api::projects::Held;
use luned::api::terminal::State;
use luned::folder;
use luned::program;
use luned::program::alone;
use luned::shells;
use rustix::fs::{Mode, OFlags};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::process::{Pid, Signal};
use rustix::pty::{self, OpenptFlags};
use rustix::termios::{self, Winsize};
use tempfile::TempDir;

use crate::demand::{Detached, answering, moved, stop};
use crate::host::{Host, LUNE, Running, Vars, script};
use crate::own::Owned;
use crate::projects::{project, worktree};
use crate::worktree::{cloned_as_wt, git, worktree_added};

macro_rules! from_normal {
    ($keys:literal) => {
        concat!("\x1b[27u", $keys)
    };
}
pub(crate) use from_normal;

pub const UNSHOWN: &str = "Welcome to Lune";

pub const NORMAL: &str = from_normal!("");

pub const MENU: &str = from_normal!(" ");

pub const SPLIT: &str = from_normal!(" ts");

pub const TAB: &str = from_normal!(" tt");

pub const PULL_REQUEST: &str = "\u{e728}";

const NO_BUS: &str = "no notifications:";

const DISMISS_NOTICE: &str = from_normal!("x\x1b[108;5ui");

const FRAME_BEGINS: &[u8] = b"\x1b[?2026h";

const FRAME_ENDS: &[u8] = b"\x1b[?2026l";

const CD_FEAT: &str = "cd ../feat && printf '\\033]7;file://localhost%s\\007' \"$PWD\"\r";

pub struct Ended {
    pub status: ExitStatus,
    pub said: String,
}

pub fn terminal() -> (OwnedFd, OwnedFd) {
    terminal_sized(120, 40)
}

pub fn terminal_sized(columns: u16, rows: u16) -> (OwnedFd, OwnedFd) {
    let controller = pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    fcntl_setfd(&controller, FdFlags::CLOEXEC).unwrap();
    pty::grantpt(&controller).unwrap();
    pty::unlockpt(&controller).unwrap();
    let path = pty::ptsname(&controller, Vec::new())
        .unwrap()
        .into_string()
        .unwrap();
    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    let tty: OwnedFd = rustix::fs::open(&path, flags, Mode::empty()).unwrap();
    let size = Winsize {
        ws_row: rows,
        ws_col: columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    termios::tcsetwinsize(&tty, size).unwrap();
    (controller, tty)
}

pub fn spawn_on(tty: &OwnedFd, command: &mut Command) -> Running {
    let stdio = || Stdio::from(tty.try_clone().unwrap());
    Running::spawn(
        alone(command)
            .stdin(stdio())
            .stdout(stdio())
            .stderr(stdio()),
    )
}

fn on_terminal_with(mut command: Command, meanwhile: impl FnOnce(&Running)) -> Ended {
    let (controller, tty) = terminal();
    let reader = thread::spawn(move || {
        let mut said = Vec::new();
        let _ = File::from(controller).read_to_end(&mut said);
        said
    });
    let mut lune = spawn_on(&tty, &mut command);
    drop(command);
    drop(tty);
    meanwhile(&lune);
    let status = lune.ended("lune ends");
    let said = reader.join().unwrap();
    Ended {
        status,
        said: String::from_utf8_lossy(&said).into_owned(),
    }
}

pub struct Directory {
    _parent: TempDir,
    pub path: PathBuf,
}

pub fn directory(name: &str) -> Directory {
    let parent = tempfile::tempdir().unwrap();
    let path = parent.path().join(name);
    fs::create_dir(&path).unwrap();
    Directory {
        _parent: parent,
        path,
    }
}

pub fn cloned(name: &str, worktrees: &[&str]) -> Directory {
    let made = directory(name);
    let parent = made.path.parent().unwrap().to_owned();
    cloned_as_wt(&parent, &parent.join("up"), &made.path);
    for worktree in worktrees {
        worktree_added(&made.path, worktree);
    }
    made
}

pub fn work_in(owned: &Owned, name: &str) -> Directory {
    let mut made = cloned(name, &[]);
    project(&owned.host, Path::new(&real(&made.path)), None);
    made.path.push("main");
    made
}

pub fn lune(vars: Vars, dir: &Path) -> Command {
    lune_at(&LUNE, vars, dir)
}

fn lune_at(program: &str, vars: Vars, dir: &Path) -> Command {
    let mut command = vars.command(program);
    command.current_dir(dir);
    command
}

pub struct Window {
    typed: File,
    said: Arc<Mutex<Vec<u8>>>,
    columns: u16,
    rows: u16,
    pub lune: Running,
}

impl Window {
    pub fn open(host: &Host, dir: &Directory, args: &[&str]) -> Window {
        Window::open_sized(host, dir, args, 120, 40)
    }

    pub fn open_sized(
        host: &Host,
        dir: &Directory,
        args: &[&str],
        columns: u16,
        rows: u16,
    ) -> Window {
        let mut command = lune(host.vars(), &dir.path);
        command.args(args);
        Window::running_sized(command, columns, rows)
    }

    pub fn opening(host: &Host, dir: &Directory, args: &[&str]) -> Window {
        let mut command = lune(host.vars(), &dir.path);
        command.args(args);
        Window::started_sized(command, 120, 40)
    }

    pub fn running(command: Command) -> Window {
        Window::running_sized(command, 120, 40)
    }

    fn running_sized(command: Command, columns: u16, rows: u16) -> Window {
        let mut window = Window::started_sized(command, columns, rows);
        eventually("lune draws its sidebar", || {
            window.shows("☾ lune").then_some(())
        });
        let dismissing = if window.shows(&mode("INSERT")) {
            DISMISS_NOTICE
        } else {
            "x"
        };
        window.past_the_session_bus(dismissing);
        window
    }

    pub fn past_the_session_bus(&mut self, dismissing: &str) {
        if cfg!(target_os = "macos") {
            return;
        }
        eventually("lune warns that it has no session bus", || {
            self.shows(NO_BUS).then_some(())
        });
        self.send(dismissing);
        eventually("the warning is dismissed", || {
            (!self.shows(NO_BUS)).then_some(())
        });
    }

    fn started_sized(mut command: Command, columns: u16, rows: u16) -> Window {
        let (controller, tty) = terminal_sized(columns, rows);
        let typed = File::from(controller.try_clone().unwrap());
        let said = Arc::new(Mutex::new(Vec::new()));
        let reading = Arc::clone(&said);
        thread::spawn(move || {
            let mut controller = File::from(controller);
            let mut read = [0; 4096];
            loop {
                match controller.read(&mut read) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => reading.lock().unwrap().extend_from_slice(&read[..count]),
                }
            }
        });
        let lune = spawn_on(&tty, &mut command);
        drop(tty);
        Window {
            typed,
            said,
            columns,
            rows,
            lune,
        }
    }

    pub fn send(&mut self, sent: &str) {
        self.typed.write_all(sent.as_bytes()).unwrap();
    }

    fn view(&self) -> View {
        let said = self.said.lock().unwrap().clone();
        let size = Size::new(self.columns, self.rows).unwrap();
        let mut screen = Screen::new(size, SCROLLBACK_BYTES_NONE).unwrap();
        screen.write(drawn(&said)).unwrap();
        assert!(!screen.syncs(), "a frame lune has not ended is not read");
        screen.drawn().unwrap().view().clone()
    }

    pub fn cursor(&self) -> Option<(usize, usize)> {
        let cursor = self.view().cursor()?;
        Some((usize::from(cursor.row), usize::from(cursor.column)))
    }

    pub fn screen(&self) -> Vec<String> {
        let line = |line: &lune_mux::screen::Line| -> String {
            let mut said = String::new();
            for cell in line.cells() {
                match &cell.glyph {
                    Glyph::Blank => said.push(' '),
                    Glyph::Narrow(grapheme) => said.extend(grapheme.chars().take(1)),
                    Glyph::Wide(grapheme) => {
                        said.extend(grapheme.chars().take(1));
                        said.push(' ');
                    }
                }
            }
            if line.ending() == Ending::WrapsWide {
                said.push(' ');
            }
            said
        };
        self.view().lines().iter().map(line).collect()
    }

    pub fn shows(&self, text: &str) -> bool {
        self.screen().iter().any(|line| line.contains(text))
    }

    pub fn seats(&self, view: &str) -> bool {
        seats_in(&self.screen(), view)
    }

    pub fn seated(&self, view: &str) {
        assert!(!view.is_empty(), "sidebar view label must be non-empty");
        eventually(&format!("the sidebar seats {view}"), || {
            self.seats(view).then_some(())
        });
    }

    pub fn spot_of(&self, text: &str) -> (usize, usize) {
        eventually(&format!("lune shows {text:?}"), || {
            let screen = self.screen();
            screen.iter().enumerate().find_map(|(row, line)| {
                let at = line.find(text)?;
                Some((row, line[..at].chars().count()))
            })
        })
    }

    pub fn copied(&self) -> Vec<String> {
        let said = String::from_utf8_lossy(&self.said.lock().unwrap()).into_owned();
        let copies = said.split("\x1b]52;c;").skip(1);
        let decoded = copies.map(|copy| {
            let end = copy.find('\x07').unwrap();
            let text = base64::engine::general_purpose::STANDARD
                .decode(&copy[..end])
                .unwrap();
            String::from_utf8(text).unwrap()
        });
        decoded.collect()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("lune shows:\n{}", self.screen().join("\n"));
        }
    }
}

pub fn mode(label: &str) -> String {
    format!("☾ \u{e0b6}{label}\u{e0b4}")
}

pub fn project_row(name: &str) -> String {
    format!("\u{f07c} {name}")
}

pub fn worktree_row(name: &str) -> String {
    format!("▾ \u{e725} {name}")
}

pub fn in_sidebar(line: &str) -> String {
    line.strip_prefix('│')
        .and_then(|rest| rest.split_once('│'))
        .map_or_else(String::new, |(inside, _)| inside.to_owned())
}

pub fn sidebar_row_body(sidebar: &str) -> &str {
    sidebar
        .strip_prefix("▸ ")
        .or_else(|| sidebar.strip_prefix("▹ "))
        .or_else(|| sidebar.strip_prefix("  "))
        .unwrap_or(sidebar)
}

pub fn is_seated_row(sidebar: &str) -> bool {
    sidebar_row_body(sidebar).starts_with('▌')
}

pub fn is_worktree_row(sidebar: &str) -> bool {
    let body = sidebar_row_body(sidebar);
    let body = body
        .strip_prefix('▌')
        .or_else(|| body.strip_prefix(' '))
        .unwrap_or(body);
    body.starts_with("▾ ") || body.starts_with("▸ ")
}

pub fn seats_in(screen: &[String], view: &str) -> bool {
    assert!(!view.is_empty(), "sidebar view label must be non-empty");
    let want = format!(" {view}");
    screen.iter().any(|line| {
        let sidebar = in_sidebar(line);
        is_seated_row(&sidebar) && !is_worktree_row(&sidebar) && sidebar.contains(&want)
    })
}

pub fn sidebar_view_rows(screen: &[String], view: &str) -> usize {
    assert!(!view.is_empty(), "sidebar view label must be non-empty");
    let want = format!(" {view}");
    screen
        .iter()
        .filter(|line| {
            let sidebar = in_sidebar(line);
            !is_worktree_row(&sidebar) && sidebar.contains(&want)
        })
        .count()
}

pub fn mouse(code: u8, (row, column): (usize, usize), last: char) -> String {
    format!("\x1b[<{code};{};{}{last}", column + 1, row + 1)
}

fn log_of(host: &Host) -> String {
    fs::read_to_string(host.home.path().join(".local/state/lune/lune.log")).unwrap()
}

const PROJECTS: &str = "\x1b[111;9u";

pub fn makes_shells() -> bool {
    Path::new(shells::your_shell().as_str()).is_file()
}

pub fn projects_of(owned: &Owned) -> Vec<api::Project> {
    match owned
        .host
        .host()
        .projects
        .and_then(|projects| projects.held)
    {
        Some(Held::Kept(kept)) => kept.projects,
        Some(Held::Unkept(_)) | None => Vec::new(),
    }
}

fn real(path: &Path) -> String {
    fs::canonicalize(path).unwrap().to_str().unwrap().to_owned()
}

pub fn grouped(worktree: &api::Worktree) -> Option<Grouped> {
    Grouped::of_tabs(worktree.tabs.iter().map(|tab| tab.views.len()))
}

pub fn key_of(terminal: &api::Terminal) -> Option<api::TerminalKey> {
    match terminal.state.as_ref()? {
        State::Running(running) => running.key,
        State::Ended(ended) => ended.key,
        State::Unlisted(key) => Some(*key),
        State::StateLost(()) | State::StateLooking(()) | State::Sleeping(_) => None,
    }
}

pub fn shown(owned: &Owned, folder: &Path) -> Option<api::Worktree> {
    let folder = real(folder);
    let projects = projects_of(owned);
    let worktrees = projects
        .iter()
        .flat_map(|project| project.worktrees().unwrap());
    let mut held = worktrees.filter(|worktree| worktree.folder == folder);
    held.find(|worktree| worktree.terminals.iter().any(|it| key_of(it).is_some()))
        .cloned()
}

fn drawn(said: &[u8]) -> &[u8] {
    let last = |mark: &[u8]| said.windows(mark.len()).rposition(|bytes| bytes == mark);
    match (last(FRAME_BEGINS), last(FRAME_ENDS)) {
        (Some(begun), Some(ended)) if ended > begun => said,
        (Some(begun), _) => &said[..begun],
        (None, _) => said,
    }
}

#[test]
fn a_window_reads_lune_s_frames_whole() {
    let said = [b"one".as_slice(), FRAME_BEGINS, b"two", FRAME_ENDS].concat();
    assert_eq!(drawn(&said), said);
    let held = [said.as_slice(), FRAME_BEGINS, b"thr"].concat();
    assert_eq!(drawn(&held), said);
    assert_eq!(drawn(b"plain"), b"plain");
}

#[test]
fn a_bare_lune_where_no_project_holds_its_folder_makes_none_and_shows_none() {
    let owned = Owned::new();
    let dir = directory("project");
    let window = Window::open(&owned.host, &dir, &[]);
    let none = || window.shows("no projects").then_some(());
    eventually("lune's sidebar says it has no project", none);
    let made = || Some(projects_of(&owned)).filter(|projects| !projects.is_empty());
    lune_waits::never("a project is made though none was asked for", made);
}

#[test]
fn a_bare_lune_in_a_project_s_own_folder_shows_its_worktree_used_last() {
    if !makes_shells() {
        return;
    }
    let owned = Owned::new();
    let dir = cloned("project", &["one", "two"]);
    project(&owned.host, Path::new(&real(&dir.path)), None);
    let folders = ["one", "two"].map(|name| dir.path.join(name));
    let window = Window::running(lune(owned.host.vars(), &folders[1]));
    eventually("lune shows two", || shown(&owned, &folders[1]));
    drop(window);
    let _window = Window::open(&owned.host, &dir, &[]);
    lune_waits::never("the next lune opens a terminal of its own", || {
        let two = self::shown(&owned, &folders[1]).map(|it| it.terminals.len());
        (two != Some(1) || self::shown(&owned, &folders[0]).is_some()).then(|| projects_of(&owned))
    });
    let shown = eventually("lune shows two again", || shown(&owned, &folders[1]));
    assert_eq!(shown.terminals.len(), 1, "{:?}", projects_of(&owned));
    assert!(
        self::shown(&owned, &folders[0]).is_none(),
        "one, used never, stays empty"
    );
    let counted = |it: &api::Project| it.worktrees().unwrap().len();
    let worktrees = projects_of(&owned).iter().map(counted).sum::<usize>();
    assert_eq!(
        worktrees, 1,
        "none is opened at the clone's root, nor one never opened"
    );
}

#[test]
fn a_bare_lune_at_a_clone_s_root_shows_its_home_and_asks_the_agent_of_what_is_marked() {
    let owned = Owned::new();
    let dir = cloned("project", &["one", "two"]);
    git(
        &dir.path.join(".bare"),
        &["remote", "add", "upstream", "git@github.com:o/n.git"],
    );
    let root = real(&dir.path);
    project(&owned.host, Path::new(&root), None);
    let issues = serde_json::json!([
        {"number": 507, "title": "Open a project on a home view", "labels": [{"name": "enhancement"}]},
        {"number": 498, "title": "Menu says no project", "labels": []},
    ]);
    let pulls = serde_json::json!([
        {"number": 524, "title": "Say view, not pane", "isDraft": true, "headRefName": "issue-511",
         "author": {"login": "o"}},
    ]);
    owned.host.gh.work(&issues, &pulls);
    let home = owned.host.home.path().display().to_string();
    let claude = format!(
        r#"pwd -P > "{home}/asked-in"
cat > "{home}/words"
echo '{{"type":"system","subtype":"init","session_id":"7c22"}}'
echo '{{"type":"result","subtype":"success","is_error":false,"result":"Started both."}}'
"#
    );
    script(&owned.host.bin().join("claude"), &claude);
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually(
        "lune shows the project's open issues and pull requests",
        || {
            let listed = [
                "#507",
                "Open a project on a home view",
                "enhancement",
                "!524",
                "issue-511",
            ];
            listed.iter().all(|it| window.shows(it)).then_some(())
        },
    );
    assert!(window.shows("Issues · 2") && window.shows("Pull requests · 1"));
    let projects = projects_of(&owned);
    assert!(
        projects[0].worktrees().unwrap().is_empty(),
        "no worktree opens: {projects:?}"
    );
    window.send("\t\t\ttackle these\r");
    eventually("the agent's answer shows in the home", || {
        window.shows("Started both.").then_some(())
    });
    let asked_in = fs::read_to_string(owned.host.home.path().join("asked-in")).unwrap();
    assert_eq!(
        asked_in.trim(),
        root,
        "the agent works in the project's folder"
    );
    let words = fs::read_to_string(owned.host.home.path().join("words")).unwrap();
    let marked = "[lune: in the project's work view the user marked issues #498 and #507, and \
                  pull request !524:";
    assert!(words.contains(marked), "{words}");
    assert!(words.ends_with("\n\ntackle these"), "{words}");
}

#[test]
fn a_clone_s_root_picked_from_the_projects_shows_its_home() {
    let owned = Owned::new();
    let dir = cloned("project", &["one", "two"]);
    let root = real(&dir.path);
    script(
        &owned.host.bin().join("zoxide"),
        &format!("echo '{root}'\n"),
    );
    let mut window = Window::open(&owned.host, &directory("elsewhere"), &[]);
    let none = || window.shows("no projects").then_some(());
    eventually("lune's sidebar says it has no project", none);
    window.send(PROJECTS);
    let tmp = dir
        .path
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    eventually("the projects list the clone's root", || {
        let screen = window.screen();
        let has = |text: &str| screen.iter().any(|line| line.contains(text));
        (has("─ Projects") && has(r#"<ENTER> Make "project""#) && has(&tmp)).then_some(())
    });
    window.send("\r");
    eventually("lune shows the project's home", || {
        window
            .shows("no remote on GitHub, so nothing is listed here")
            .then_some(())
    });
    let projects = projects_of(&owned);
    let opened = projects[0].worktrees().unwrap();
    assert!(
        opened.is_empty(),
        "none opens until one is picked: {projects:?}"
    );
}

#[test]
fn a_bare_lune_in_a_project_shows_the_worktree_of_its_folder() {
    if !makes_shells() {
        return;
    }
    let owned = Owned::new();
    let dir = cloned("project", &["below", "other"]);
    let (below, other) = (dir.path.join("below"), dir.path.join("other"));
    let made = project(&owned.host, Path::new(&real(&dir.path)), None);
    let in_other = worktree(&owned.host, made, Path::new(&real(&other)));
    let in_below = worktree(&owned.host, made, Path::new(&real(&below)));
    let _window = Window::running(lune(owned.host.vars(), &below));
    let used = |id: u64| {
        let projects = projects_of(&owned);
        let mut worktrees = projects.iter().flat_map(|it| it.worktrees().unwrap());
        worktrees.find(|it| it.id == id).and_then(|it| it.used_at)
    };
    eventually("lune goes to the folder's worktree", || {
        used(in_below).map(drop)
    });
    assert!(
        used(in_other).is_none(),
        "the project's other is not gone to"
    );
    assert_eq!(projects_of(&owned).len(), 1);
}

#[test]
fn a_new_worktree_on_a_view_in_a_folder_of_a_project_shows_that_folder_in_the_project() {
    if !makes_shells() {
        return;
    }
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let feat = dir.path.parent().unwrap().join("feat");
    git(
        &dir.path.parent().unwrap().join(".bare"),
        &["worktree", "add", "-q", "../feat", "feat"],
    );
    let mut window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    window.seated("work/main");
    window.send(TAB);
    eventually("a second view opens in work", || {
        (shown(&owned, &dir.path)?.terminals.len() == 2).then_some(())
    });
    window.send(CD_FEAT);
    window.seated("work/feat");
    window.send(from_normal!(" wnfeat\r"));
    eventually("lune shows feat", || shown(&owned, &feat));
    let projects = projects_of(&owned);
    let folders: Vec<(&str, Vec<&str>)> = projects
        .iter()
        .map(|project| {
            let worktrees = project.worktrees().unwrap();
            let folders = worktrees.iter().map(|it| it.folder.as_str()).collect();
            (project.name.as_str(), folders)
        })
        .collect();
    assert_eq!(
        folders,
        [("work", vec![real(&dir.path).as_str(), real(&feat).as_str()])]
    );
}

#[test]
fn a_named_lune_shows_the_project_of_that_name_wherever_it_starts() {
    if !makes_shells() {
        return;
    }
    let owned = Owned::new();
    let named = cloned("named", &[]);
    let made = project(&owned.host, Path::new(&real(&named.path)), None);
    let main = named.path.join("main");
    worktree(&owned.host, made, Path::new(&real(&main)));
    let _window = Window::open(&owned.host, &directory("anywhere"), &["named"]);
    eventually("lune shows named", || shown(&owned, &main));
    assert_eq!(projects_of(&owned).len(), 1);
}

#[test]
fn a_named_lune_in_a_clone_shows_the_worktree_of_the_branch_no_project_is_named() {
    if !makes_shells() {
        return;
    }
    let owned = Owned::new();
    let main = work_in(&owned, "lune");
    let clone = main.path.parent().unwrap().to_owned();
    git(
        &clone.join(".bare"),
        &["update-ref", "refs/remotes/origin/main", "main"],
    );
    let window = Window::open(&owned.host, &main, &["fix/foo"]);
    let fix = clone.join("fix-foo");
    eventually("lune shows fix-foo, the worktree it made", || {
        shown(&owned, &fix)
    });
    drop(window);
    let head = fs::read_to_string(clone.join(".bare/worktrees/fix-foo/HEAD")).unwrap();
    assert_eq!(head, "ref: refs/heads/fix/foo\n", "on a branch of its own");
    let names: Vec<String> = projects_of(&owned).into_iter().map(|it| it.name).collect();
    assert_eq!(names, ["lune"], "no project is made of fix/foo");
}

#[test]
fn a_named_lune_in_a_folder_project_says_the_folder_is_its_one_worktree() {
    let owned = Owned::new();
    let vault = directory("Vault");
    project(&owned.host, Path::new(&real(&vault.path)), None);
    let output = program::output(lune(owned.host.vars(), &vault.path).arg(" foo ")).unwrap();
    assert_eq!(output.status.code(), Some(1));
    let refusal = String::from_utf8(output.stderr).unwrap();
    let said = ": foo names no project, and Vault is a folder, and its own is its one worktree";
    assert!(refusal.contains(said), "{refusal}");
    let projects = projects_of(&owned);
    assert_eq!(projects.len(), 1, "no project is made of foo: {projects:?}");
}

#[test]
fn a_lune_whose_terminal_variables_name_no_terminal_opens_nothing() {
    let owned = Owned::new();
    let main = work_in(&owned, "named");
    let mut lune = lune(owned.host.vars(), &main.path);
    let output = program::output(lune.env("LUNE_MUX_TERMINAL", "7")).unwrap();
    assert_eq!(output.status.code(), Some(1));
    let refusal = String::from_utf8(output.stderr).unwrap();
    assert!(
        refusal.contains("name no terminal: LUNE_MUX_TERMINAL_MADE is unset"),
        "{refusal}"
    );
    let projects = projects_of(&owned);
    assert_eq!(
        projects[0].worktrees().unwrap(),
        [],
        "lune opened its folder's worktree"
    );
}

#[test]
fn a_named_lune_says_why_luned_keeps_no_more_projects_rather_than_go_to_another() {
    let mut owned = Owned::new();
    owned.spawn_mux(|_| {});
    owned.new_terminal(b"keeps luned while the projects are added");
    let kept = directory("kept");
    for at in 0..lune_domain::projects::PROJECTS_MAX {
        let dir = kept.path.join(format!("p{at}"));
        fs::create_dir(&dir).unwrap();
        project(&owned.host, Path::new(&real(&dir)), None);
    }
    let dir = directory("new");
    let output = program::output(lune(owned.host.vars(), &dir.path).arg("new")).unwrap();
    assert_eq!(output.status.code(), Some(1));
    let refusal = String::from_utf8(output.stderr).unwrap();
    assert!(
        refusal.contains("projects, as many as are kept"),
        "{refusal}"
    );
}

#[test]
fn a_bare_lune_where_no_project_may_be_made_shows_the_one_it_saw_last() {
    if !makes_shells() {
        return;
    }
    let owned = Owned::new();
    let outer = directory("outer");
    let inner = outer.path.join("inner");
    fs::create_dir(&inner).unwrap();
    cloned_as_wt(&outer.path, &outer.path.join("up"), &inner);
    let made = project(&owned.host, Path::new(&real(&inner)), None);
    let main = inner.join("main");
    worktree(&owned.host, made, Path::new(&real(&main)));
    let _window = Window::open(&owned.host, &outer, &[]);
    eventually("lune shows inner", || shown(&owned, &main));
    assert_eq!(
        projects_of(&owned).len(),
        1,
        "no project is made around another"
    );
}

#[test]
fn the_log_says_lune_ended_by_a_signal() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let command = lune(owned.host.vars(), &dir.path);
    let ended = on_terminal_with(command, |lune| {
        eventually("lune shows work", || shown(&owned, &dir.path));
        stop(lune.pid());
    });
    assert_eq!(ended.status.code(), Some(1), "{}", ended.said);
    let log = log_of(&owned.host);
    assert!(log.contains("ends: ended by signal 15"), "{log}");
}

#[test]
fn a_window_closed_while_lune_starts_ends_it_as_a_failure() {
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let (controller, tty) = terminal();
    let mut lune = spawn_on(&tty, &mut lune(owned.host.vars(), &dir.path));
    drop(tty);
    eventually("lune shows work", || shown(&owned, &dir.path));
    drop(controller);
    hang_up(lune.pid());
    let status = lune.ended("lune ends");
    assert_eq!(status.code(), Some(1), "{}", log_of(&owned.host));
}

fn hang_up(pid: u32) {
    let pid = Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    rustix::process::kill_process(pid, Signal::HUP).unwrap();
}

#[test]
fn q_in_the_sidebar_quits_lune_and_its_terminal_runs_on_for_the_next_one() {
    if !makes_shells() {
        return;
    }
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    let ids = |worktree: api::Worktree| -> Vec<u64> {
        worktree.terminals.iter().map(|it| it.id).collect()
    };
    let terminals = ids(eventually("lune shows work", || shown(&owned, &dir.path)));
    window.send("printf 'be%s\\n' fore-42\r");
    eventually("the terminal runs what was typed", || {
        window.shows("before-42").then_some(())
    });
    window.send(NORMAL);
    eventually("Esc reaches the sidebar", || {
        window.shows("? keys").then_some(())
    });
    window.send("q");
    let status = window.lune.ended("q ends lune");
    assert_eq!(status.code(), Some(0), "{}", window.screen().join("\n"));
    let log = log_of(&owned.host);
    assert!(log.contains("ends: asked to quit"), "{log}");
    let kept = shown(&owned, &dir.path).expect("the worktree keeps its terminal");
    assert_eq!(ids(kept), terminals);
    let again = Window::open(&owned.host, &dir, &[]);
    eventually("the next lune shows the same terminal", || {
        again.shows("before-42").then_some(())
    });
}

#[test]
fn keys_typed_before_lune_draws_reach_the_shell_of_its_worktree() {
    if !makes_shells() {
        return;
    }
    let owned = Owned::new();
    let dir = work_in(&owned, "work");
    let mut window = Window::opening(&owned.host, &dir, &[]);
    window.send("printf 'be%s\\n' fore-42\r");
    eventually("the terminal runs what was typed", || {
        window.shows("before-42").then_some(())
    });
    let shown = shown(&owned, &dir.path).expect("lune shows work");
    assert_eq!(shown.terminals.len(), 1, "{:?}", projects_of(&owned));
}

pub fn started_again_by_lune(owned: &mut Owned) -> u32 {
    let was = answering(&owned.host).expect("a daemon answers before it goes away");
    owned.stop_daemon();
    eventually("a daemon answers again", || {
        answering(&owned.host).filter(|answers| *answers != was)
    })
}

#[test]
fn a_daemon_that_goes_away_is_started_again_in_moments() {
    let mut owned = Owned::new();
    let dir = work_in(&owned, "work");
    let _window = Window::open(&owned.host, &dir, &[]);
    eventually("lune shows work", || shown(&owned, &dir.path));
    let pid = started_again_by_lune(&mut owned);
    let _daemon = Detached {
        host: &owned.host,
        pid,
    };
}

#[test]
fn a_luned_that_does_not_start_is_started_once_a_second_at_the_most() {
    let mut owned = Owned::new();
    let elsewhere = moved();
    let started = elsewhere.path().join("started");
    let note = format!("echo started >> '{}'\nexit 1\n", started.display());
    script(&elsewhere.path().join("luned"), &note);
    let program = elsewhere.path().join("lune").display().to_string();

    let dir = work_in(&owned, "work");
    let mut window = Window::running(lune_at(&program, owned.host.vars(), &dir.path));
    eventually("lune shows work", || shown(&owned, &dir.path));
    let began = Began::now();
    owned.stop_daemon();
    let starts = || {
        fs::read_to_string(&started)
            .unwrap_or_default()
            .lines()
            .count()
    };
    eventually_or_stalled(
        "lune starts luned again and again",
        || (starts() >= 3).then_some(()),
        || stalled(&owned.host, elsewhere.path(), starts()),
    );
    stop(window.lune.pid());
    let status = window.lune.ended("lune ends");
    let lasted = began.lasted();
    assert_eq!(status.code(), Some(1), "{}", window.screen().join("\n"));
    let starts = fs::read_to_string(&started).unwrap().lines().count();
    lasted.at_most_once_a_second(starts, "lune starts luned");
}

const LAST_LINES_MAX: usize = 200;

const SAID_WITHIN: Span = Span::of(QUIET.saturating_mul(10));

fn stalled(host: &Host, elsewhere: &Path, starts: usize) -> String {
    let lune = host.home.path().join(".local/state/lune/lune.log");
    let folder = host.folder();
    let claimed = folder::open(&folder)
        .and_then(|found| found.map(|found| folder::claimed(&found)).transpose())
        .map_err(|refusal| refusal.to_string());
    let listed = match fs::read_dir(&folder) {
        Ok(entries) => entries
            .map(|entry| match entry {
                Ok(entry) => {
                    let kind = entry.file_type().map_or("unread", |kind| {
                        if kind.is_socket() {
                            "socket"
                        } else if kind.is_dir() {
                            "folder"
                        } else {
                            "file"
                        }
                    });
                    format!("{} ({kind})", entry.file_name().display())
                }
                Err(error) => error.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Err(error) => error.to_string(),
    };
    let ours = ours(&[&folder, elsewhere]);
    let lsof = if ours.pids.is_empty() {
        "no process of this test runs".to_owned()
    } else {
        let pids = ours.pids.join(",");
        said(
            &["lsof", "/usr/sbin/lsof"],
            &["-nP", "-a", "-U", "-p", &pids],
        )
    };
    format!(
        "lune started luned {starts} times\n\
         --- {} (claimed: {claimed:?})\n{listed}\n\
         --- lune.log\n{}\n\
         --- luned.log\n{}\n\
         --- ps\n{}\n\
         --- lsof\n{lsof}",
        folder.display(),
        last_lines(&lune),
        last_lines(&folder.join(folder::LOG)),
        ours.listed,
    )
}

struct Ours {
    listed: String,
    pids: Vec<String>,
}

fn ours(named: &[&Path]) -> Ours {
    let ps = said(&["ps"], &["-A", "-o", "pid=,ppid=,stat=,etime=,args="]);
    let processes: Vec<(&str, &str, &str)> = ps
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?, fields.next()?, line))
        })
        .collect();
    let me = std::process::id().to_string();
    let mut picked: Vec<&str> = processes
        .iter()
        .filter(|(pid, _, line)| {
            *pid == me
                || named
                    .iter()
                    .any(|path| line.contains(&*path.to_string_lossy()))
        })
        .map(|(pid, _, _)| *pid)
        .collect();
    for _ in 0..processes.len() {
        let children: Vec<&str> = processes
            .iter()
            .filter(|(pid, parent, _)| picked.contains(parent) && !picked.contains(pid))
            .map(|(pid, _, _)| *pid)
            .collect();
        if children.is_empty() {
            break;
        }
        picked.extend(children);
    }
    let listed = processes
        .iter()
        .filter(|(pid, _, _)| picked.contains(pid))
        .map(|(_, _, line)| *line)
        .collect::<Vec<_>>()
        .join("\n");
    Ours {
        listed,
        pids: picked.into_iter().map(str::to_owned).collect(),
    }
}

fn last_lines(file: &Path) -> String {
    match fs::read_to_string(file) {
        Ok(read) => {
            let lines: Vec<&str> = read.lines().collect();
            lines[lines.len().saturating_sub(LAST_LINES_MAX)..].join("\n")
        }
        Err(error) => format!("{}: {error}", file.display()),
    }
}

fn said(programs: &[&str], args: &[&str]) -> String {
    let mut failed = Vec::new();
    for program in programs {
        let mut out = tempfile::tempfile().unwrap();
        let spawned = program::spawn(
            Command::new(program)
                .args(args)
                .stdin(Stdio::null())
                .stdout(out.try_clone().unwrap())
                .stderr(out.try_clone().unwrap()),
        );
        match spawned {
            Ok(mut child) => {
                let ended = ended_within(program, &mut child);
                out.seek(SeekFrom::Start(0)).unwrap();
                let mut read = Vec::new();
                out.read_to_end(&mut read).unwrap();
                let mut said = String::from_utf8_lossy(&read).into_owned();
                if let Some(ended) = ended {
                    said.push_str(&ended);
                }
                return said;
            }
            Err(error) => failed.push(format!("{program}: {error}")),
        }
    }
    failed.join("\n")
}

fn ended_within(program: &str, child: &mut Child) -> Option<String> {
    match seen_within(SAID_WITHIN, || child.try_wait().transpose()) {
        Some(Ok(status)) if status.success() => None,
        Some(Ok(status)) => Some(format!("{program} {status}")),
        Some(Err(error)) => Some(format!("{program}: {error}")),
        None => {
            let killed = child.kill().and_then(|()| child.wait());
            Some(format!(
                "{program} did not end in {SAID_WITHIN:?}, so it was killed: {killed:?}"
            ))
        }
    }
}

const REVIVE: &str = "\x1b[116;10u";

#[test]
fn super_shift_t_in_lune_revives_a_closed_view() {
    let owned = Owned::new();
    let dir = work_in(&owned, "revive");
    let mut window = Window::open(&owned.host, &dir, &[]);
    let first = eventually("lune opens the worktree's first view", || {
        let worktree = shown(&owned, &dir.path)?;
        let terminal = worktree.terminals.first()?;
        key_of(terminal).map(|_| (worktree.id, terminal.id))
    });
    window.seated("revive/main");
    eventually("the view has the keys", || {
        window.cursor().is_some().then_some(())
    });

    window.send(MENU);
    eventually("menu opens in the sidebar", || {
        (window.shows("t  Terminal ▸") && window.shows("w  Worktree ▸")).then_some(())
    });
    window.send("td");
    eventually("closing the last view unviews lune", || {
        (shown(&owned, &dir.path).is_none() && window.shows(UNSHOWN)).then_some(())
    });

    window.send(REVIVE);
    let revived = eventually("Super+Shift+T revives the closed view", || {
        let worktree = shown(&owned, &dir.path)?;
        let terminal = worktree.terminals.first()?;
        (!window.shows(UNSHOWN)).then_some((worktree.id, terminal.id))
    });
    assert_ne!(revived.1, first.1, "revived view gets a fresh view id");
}
