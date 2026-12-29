use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::num::NonZeroU32;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use lune_protocol::copy::{CatalogEntry, ServiceState, format as copy_format};
use lune_protocol::watch::{HostVersion, LocalVersion, WatchedAfter};
use lune_waits::{Began, Span, eventually};
use luned::api::daemon_server::{Daemon, DaemonServer};
use luned::api::{
    self, AnswerRequest, AskRequest, AskResponse, AskReviewRequest, ClientWaiter, FileIssueRequest,
    FileIssueResponse, InfoResponse, IssueRepositoriesRequest, IssueRepositoriesResponse,
    KeepChecksRequest, KeepChecksResponse, KeepHandoffRequest, KeepHandoffResponse,
    KeepImageRequest, KeepImageResponse, KeepPrintedRequest, KeepPrintedResponse,
    ListAgentsResponse, ListContentsRequest, ListContentsResponse, ListRepositoriesRequest,
    ListRepositoriesResponse, ListSessionsRequest, ListSessionsResponse, ListSkillsRequest,
    ListSkillsResponse, PasteRequest, PasteResponse, PruneRequest, PruneResponse, PrunesRequest,
    PrunesResponse, RebaseRequest, RebaseResponse, SearchSessionsRequest, SearchSessionsResponse,
    TranscriptEndsRequest, TranscriptEndsResponse, WaitingRequest, WaitingResponse,
    WatchChangesRequest, WatchLocalChangesRequest, WatchRequest,
};
use luned::program;
use luned::{ALONE, Claim, DRAIN, SWEEP, folder, release};
use prost::Message as _;
use rustix::process::{Pid, Signal};
use tokio_stream::wrappers::UnixListenerStream;
use tokio_stream::{StreamExt as _, pending};
use tonic::{Request, Response, Status, Streaming};

use crate::host::{
    Host, LUNE, LUNED, PATIENT, Running, SOCKET, Slot, Vars, Waits, answered, folder_in, info,
    install, script, shared_script, side_by_side, start, start_as,
};
use crate::rebase::Repository;
use crate::terminate::gone;

const OLDER: &str = "0.0.1";

const NEWER: &str = "99.0.0";

const NONE_RUNS: i32 = 5;

const STAND_IN: &str = "LUNE_TEST_STAND_IN_FOLDER";

const STAND_IN_VERSION: &str = "LUNE_TEST_STAND_IN_VERSION";

const STAND_IN_PID: &str = "LUNE_TEST_STAND_IN_PID";

const STAND_IN_BRIDGED: &str = "LUNE_TEST_STAND_IN_BRIDGED_VERSION";

const BRIDGED_FD: &str = "/dev/fd/3";

fn watch(host: &Host, lune: &Path) -> api::Host {
    written(
        host.vars()
            .command(&lune.display().to_string())
            .arg("watch"),
    )
}

fn refused(host: &Host, lune: &Path) -> String {
    refused_with(host, lune, &["watch"])
}

fn refused_verbose(host: &Host, lune: &Path) -> String {
    refused_with(host, lune, &["--verbose", "watch"])
}

fn refused_with(host: &Host, lune: &Path, args: &[&str]) -> String {
    let output = answered(host.vars().command(&lune.display().to_string()).args(args));
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !output.status.success(),
        "lune watch was not refused: {said}"
    );
    said
}

fn written(command: &mut Command) -> api::Host {
    let output = answered(command);
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "lune watch failed: {said}");
    api::Host::decode(output.stdout.as_slice()).unwrap()
}

fn pid(host: &api::Host) -> u32 {
    host.version.unwrap().pid
}

pub fn answering(host: &Host) -> Option<u32> {
    told(host).map(|info| info.pid)
}

fn told(host: &Host) -> Option<InfoResponse> {
    let folder = folder_in(host.runtime.path())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut daemon = luned::connect(&folder, PATIENT).await.ok()?;
        Some(daemon.info(()).await.ok()?.into_inner())
    })
}

fn held(host: &Host) -> bool {
    folder_in(host.runtime.path())
        .is_some_and(|folder| folder::claimed(&folder).unwrap() == folder::Claimed::Held)
}

pub fn stop(pid: u32) {
    let pid = Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    rustix::process::kill_process(pid, Signal::TERM).unwrap();
}

fn log(host: &Host) -> String {
    fs::read_to_string(host.folder().join(folder::LOG)).unwrap()
}

pub fn moved() -> tempfile::TempDir {
    let elsewhere = tempfile::tempdir().unwrap();
    install(Path::new(LUNE.as_str()), &elsewhere.path().join("lune"));
    elsewhere
}

pub struct Detached<'a> {
    pub host: &'a Host,
    pub pid: u32,
}

impl Drop for Detached<'_> {
    fn drop(&mut self) {
        if answering(self.host) == Some(self.pid) {
            stop(self.pid);
        }
    }
}

#[test]
fn lune_watch_starts_a_detached_daemon_where_none_runs() {
    let host = Host::new();
    let mut handed = host.vars().command("sh");
    handed.args(["-c", "exec \"$0\" watch 7>&1", LUNE.as_str()]);
    let first = written(&mut handed);
    let daemon = Detached {
        host: &host,
        pid: pid(&first),
    };

    let leader = Pid::from_raw(i32::try_from(daemon.pid).unwrap());
    assert_eq!(rustix::process::getsid(leader).unwrap(), leader.unwrap());
    let log = log(&host);
    assert!(log.contains("luned: listening on "), "{log}");
    assert_eq!(pid(&watch(&host, Path::new(LUNE.as_str()))), daemon.pid);
}

#[test]
fn luned_says_in_lunes_log_when_and_which_daemon() {
    let host = Host::new();
    let daemon = start(host.vars()).unwrap();
    let log = fs::read_to_string(host.home.path().join(".local/state/lune/lune.log")).unwrap();
    let listening = format!("luned[{}] listening on ", daemon.pid());
    let line = log
        .lines()
        .find(|line| line.contains(&listening))
        .expect(&log);
    let (when, said) = line.split_once(' ').unwrap();
    assert!(said.starts_with(&listening), "{line}");
    let date = |at: usize| when.as_bytes().get(at).copied();
    assert_eq!(
        (when.len(), date(10), date(23)),
        (24, Some(b'T'), Some(b'Z')),
        "{when}"
    );
}

#[test]
fn luned_with_no_log_says_first_why_it_does_not_start() {
    let root = tempfile::tempdir().unwrap();
    let runtime = root.path().join("r".repeat(110));
    fs::create_dir(&runtime).unwrap();
    let (ended, said) = start(Vars::runtime(&runtime)).err().unwrap();
    assert!(!ended.success());
    let socket = runtime.join(SOCKET);
    let first = said.lines().next().unwrap_or_default();
    assert!(
        first.starts_with(&format!("luned: {}: ", socket.display())),
        "{said}"
    );
}

#[test]
fn the_cli_says_that_no_daemon_runs_and_starts_none() {
    let host = Host::new();
    let none_runs = |host: &Host| {
        let plain = format!(
            "lune: {}",
            copy_format(CatalogEntry::Service(ServiceState::NotRunning)).render()
        );
        for command in ["info", "agents"] {
            let output = answered(host.vars().command(&LUNE).arg(command));
            let said = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(NONE_RUNS), "{command}: {said}");
            assert!(said.contains(&plain), "{command}: {said}");
        }
        let verbose = answered(host.vars().command(&LUNE).args(["--verbose", "info"]));
        let said = String::from_utf8_lossy(&verbose.stderr);
        assert_eq!(verbose.status.code(), Some(NONE_RUNS), "verbose: {said}");
        let detail = format!("no luned runs in {}", host.folder().display());
        assert!(said.contains(&detail), "verbose: {said}");
        assert_eq!(answering(host), None);
        assert!(!held(host));
    };
    none_runs(&host);

    drop(start(host.vars()).unwrap());
    assert!(
        host.runtime.path().join(SOCKET).exists(),
        "a crash leaves the socket behind"
    );
    host.until_the_folder_is_let_go();
    none_runs(&host);
}

#[test]
fn lune_info_says_luned_runs_older_than_installed_and_lune_update_restarts_it_onto_that() {
    let host = Host::new();
    let installed = host.bin().join("luned");
    let says = format!(
        "if [ \"$1\" = --version ]; then echo 'luned 99.0.0'; exit 0; fi\n\
         echo \"$@\" >> '{}'\nexec '{luned}' \"$@\"\n",
        host.bin().join("started").display(),
        luned = LUNED.as_str()
    );
    shared_script(&installed, &says);
    let first = watch(&host, Path::new(LUNE.as_str()));
    let daemon = Detached {
        host: &host,
        pid: pid(&first),
    };

    let output = answered(host.vars().command(&LUNE).arg("info"));
    let out = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{out}");
    let behind = format!(
        "luned {} runs older than the 99.0.0 installed: `lune update` restarts it, and \
         terminals keep running",
        release::said()
    );
    assert!(out.lines().any(|line| line == behind), "{out}");

    let output = answered(host.vars().command(&LUNE).arg("update"));
    let out = String::from_utf8_lossy(&output.stdout);
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    assert_eq!(out.trim(), format!("luned {} → 99.0.0", release::said()));
    let now = answering(&host).expect("a luned runs after the update");
    assert_ne!(now, daemon.pid, "the luned that ran was stopped");
    let _restarted = Detached {
        host: &host,
        pid: now,
    };
    let started = fs::read_to_string(host.bin().join("started")).unwrap();
    assert_eq!(
        started, "--detached\n",
        "the installed luned took its place"
    );
}

#[test]
fn lune_starts_a_fresh_daemon_in_the_place_of_one_that_aborted() {
    let host = Host::new();
    let mut undumped = host.vars().command("sh");
    undumped.args(["-c", "ulimit -c 0 && exec \"$0\"", &LUNED]);
    let mut aborted = start_as(undumped).unwrap();
    let aborting = Pid::from_raw(i32::try_from(aborted.pid()).unwrap()).unwrap();
    rustix::process::kill_process(aborting, Signal::ABORT).unwrap();
    let ended = aborted.ended("luned aborts");
    assert_eq!(ended.signal(), Some(Signal::ABORT.as_raw()), "{ended}");
    assert!(
        host.runtime.path().join(SOCKET).exists(),
        "an abort leaves the socket behind"
    );

    let fresh = pid(&watch(&host, Path::new(LUNE.as_str())));
    let _fresh = Detached {
        host: &host,
        pid: fresh,
    };
    assert_ne!(fresh, aborted.pid());
    assert_eq!(answering(&host), Some(fresh));
}

#[test]
fn lunes_that_start_a_daemon_at_once_reach_the_same_one() {
    const LUNES: usize = 12;
    let host = Host::new();
    let elsewhere = moved();
    let spawned = elsewhere.path().join("spawned");
    let stand_in = format!(
        "echo >> '{spawned}'\n\
         waited=0\n\
         while [ $(wc -l < '{spawned}') -lt {LUNES} ] && [ $waited -lt 300 ]; do\n\
         \x20   sleep 0.01\n\
         \x20   waited=$((waited + 1))\n\
         done\n\
         exec '{luned}' \"$@\"\n",
        spawned = spawned.display(),
        luned = LUNED.as_str()
    );
    script(&elsewhere.path().join("luned"), &stand_in);
    let lune = elsewhere.path().join("lune");
    let pids: Vec<u32> = thread::scope(|scope| {
        let asking: Vec<_> = (0..LUNES)
            .map(|_| scope.spawn(|| pid(&watch(&host, &lune))))
            .collect();
        asking
            .into_iter()
            .map(|asked| asked.join().unwrap())
            .collect()
    });
    let _daemon = Detached {
        host: &host,
        pid: pids[0],
    };
    assert!(pids.iter().all(|pid| *pid == pids[0]), "{pids:?}");
    assert_eq!(fs::read_to_string(&spawned).unwrap().lines().count(), LUNES);
    let lost = || log(&host).matches("another luned already runs").count();
    eventually("the other luneds lose", || {
        (lost() == LUNES - 1).then_some(())
    });
    let log = log(&host);
    assert_eq!(log.matches("luned: listening on ").count(), 1, "{log}");
}

#[test]
fn a_lune_whose_daemon_finds_the_folder_held_waits_for_it() {
    let host = Host::new();
    let elsewhere = moved();
    let (hold, spawned) = (
        elsewhere.path().join("hold"),
        elsewhere.path().join("spawned"),
    );
    let stand_in = format!(
        "echo >> '{}'\nwhile [ -e '{}' ]; do sleep 0.01; done\nexec '{luned}' \"$@\"\n",
        spawned.display(),
        hold.display(),
        luned = LUNED.as_str()
    );
    script(&elsewhere.path().join("luned"), &stand_in);
    fs::write(&hold, "").unwrap();
    let lune = elsewhere.path().join("lune");

    let answer = thread::scope(|scope| {
        let asking = scope.spawn(|| watch(&host, &lune));
        eventually("lune starts a luned", || spawned.exists().then_some(()));
        let claim = Claim::take(&host.folder()).unwrap();
        fs::remove_file(&hold).unwrap();
        eventually("the luned finds the folder held", || {
            log(&host)
                .contains("another luned already runs")
                .then_some(())
        });
        drop(claim);
        asking.join().unwrap()
    });
    let _daemon = Detached {
        host: &host,
        pid: pid(&answer),
    };
    assert_eq!(fs::read_to_string(&spawned).unwrap().lines().count(), 2);
}

#[test]
fn a_lune_reaches_a_fresh_daemon_while_the_old_one_drains_a_stream() {
    let host = Host::new();
    let mut old = start(host.vars()).unwrap();
    let folder = folder_in(host.runtime.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut showing = runtime.block_on(luned::connect(&folder, PATIENT)).unwrap();
    let mut asking = showing.clone();
    let mut unanswered =
        Box::pin(async move { showing.show(pending::<api::ShowRequest>()).await.err() });
    runtime.block_on(async {
        tokio::select! {
            biased;
            refused = &mut unanswered => panic!("a show that says no hello is answered: {refused:?}"),
            told = asking.info(()) => drop(told.unwrap()),
        }
    });

    fs::remove_file(host.runtime.path().join(SOCKET)).unwrap();
    old.says("the old daemon ends once its socket is gone", |line| {
        line.contains(": luned ends")
    });
    let fresh = pid(&watch(&host, Path::new(LUNE.as_str())));
    let _fresh = Detached {
        host: &host,
        pid: fresh,
    };

    assert_ne!(fresh, old.pid());
    let left = format!(
        "clients still connected after {}s are left",
        DRAIN.as_secs()
    );
    old.says("the old daemon drained the open show", |line| {
        line.contains(&left)
    });
    let ended = old.ended("the old daemon ends after it drains");
    assert!(ended.success(), "{ended}");
}

#[test]
fn a_lune_reaches_a_fresh_daemon_while_the_old_one_is_left_with_a_hung_rebase() {
    let host = Host::new();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = fs::canonicalize(scratch.path()).unwrap();
    let repository = Repository::new(&scratch);
    let hung = HungFetch::new(host.bin());
    let mut old = start(host.vars()).unwrap();
    let folder = folder_in(host.runtime.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let request = RebaseRequest {
        on: None,
        dir: repository.fix.display().to_string(),
        branch: None,
    };
    let _rebasing = runtime.block_on(async {
        let mut daemon = luned::connect(&folder, PATIENT).await.unwrap();
        daemon.rebase(request).await.unwrap().into_inner()
    });
    eventually("the old daemon's rebase fetches", || {
        hung.fetching.exists().then_some(())
    });

    fs::remove_file(host.runtime.path().join(SOCKET)).unwrap();
    old.says("the old daemon ends once its socket is gone", |line| {
        line.contains(": luned ends")
    });
    let fresh = pid(&watch(&host, Path::new(LUNE.as_str())));
    let _fresh = Detached {
        host: &host,
        pid: fresh,
    };

    assert_ne!(fresh, old.pid());
    let ended = old.ended("the old daemon ends while its rebase still fetches");
    assert!(ended.success(), "{ended}");
}

struct HungFetch {
    fetching: PathBuf,
}

impl HungFetch {
    fn new(bin: &Path) -> Self {
        let path = env::var_os("PATH").unwrap_or_default();
        let git = env::split_paths(&path)
            .map(|dir| dir.join("git"))
            .find(|it| it.is_file())
            .expect("git is on the PATH");
        let text = format!(
            r#"for arg; do
    if [ "$arg" = fetch ]; then
        : > "${{0%/*}}/fetching"
        while [ -d "${{0%/*}}" ]; do sleep 0.05; done
        exit 1
    fi
done
exec "{git}" "$@"
"#,
            git = git.display()
        );
        shared_script(&bin.join("git"), &text);
        HungFetch {
            fetching: bin.join("fetching"),
        }
    }
}

fn stopped_as_it_starts(elsewhere: &tempfile::TempDir) -> PathBuf {
    let spawned = elsewhere.path().join("spawned");
    let stand_in = format!(
        "echo $$ >> '{}'\necho 'luned: listening on it' >&2\nkill -TERM $$\n",
        spawned.display()
    );
    script(&elsewhere.path().join("luned"), &stand_in);
    spawned
}

#[test]
fn a_lune_whose_luned_is_stopped_as_it_starts_reaches_the_one_started_in_its_place() {
    let host = Host::new();
    let elsewhere = moved();
    let spawned = stopped_as_it_starts(&elsewhere);
    let lune = elsewhere.path().join("lune");

    thread::scope(|scope| {
        let asking = scope.spawn(|| watch(&host, &lune));
        let stopped = eventually("lune starts a luned", || {
            fs::read_to_string(&spawned)
                .ok()?
                .lines()
                .next()?
                .parse::<u32>()
                .ok()
        });
        eventually("lune sees its luned stopped", || {
            gone(stopped).then_some(())
        });
        let next = start(host.vars()).unwrap();
        assert_eq!(pid(&asking.join().unwrap()), next.pid());
    });
}

#[test]
fn a_lune_whose_luned_is_stopped_with_none_in_its_place_starts_another() {
    let host = Host::new();
    let elsewhere = moved();
    let spawned = elsewhere.path().join("spawned");
    let stand_in = format!(
        "echo $$ >> '{0}'\n\
         [ $(wc -l < '{0}') -gt 1 ] && exec '{luned}' \"$@\"\n\
         echo 'luned: listening on it' >&2\nkill -TERM $$\n",
        spawned.display(),
        luned = LUNED.as_str()
    );
    script(&elsewhere.path().join("luned"), &stand_in);
    let lune = elsewhere.path().join("lune");

    let answer = pid(&watch(&host, &lune));
    let _daemon = Detached {
        host: &host,
        pid: answer,
    };
    let pids = fs::read_to_string(&spawned).unwrap();
    let pids: Vec<u32> = pids.lines().map(|it| it.parse().unwrap()).collect();
    assert_eq!(pids.len(), 2, "{pids:?}");
    assert_eq!(answer, pids[1]);
}

#[test]
fn a_lune_whose_luned_is_stopped_as_it_starts_says_it_was_stopped() {
    let host = Host::new();
    let elsewhere = moved();
    let spawned = stopped_as_it_starts(&elsewhere);
    let lune = elsewhere.path().join("lune");

    let output = answered(
        host.vars()
            .command(&lune.display().to_string())
            .args(["--verbose", "watch"]),
    );
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{said}");
    let timed_out =
        copy_format(CatalogEntry::Service(ServiceState::TimedOut { secs: 15 })).render();
    assert!(said.contains(&timed_out), "{said}");
    assert!(
        said.contains("the luned lune started was stopped"),
        "{said}"
    );
    assert!(!said.contains("did not start"), "{said}");
    assert!(
        fs::read_to_string(&spawned).unwrap().lines().count() > 1,
        "{said}"
    );
}

#[test]
fn lune_starts_the_luned_beside_it_or_else_the_one_on_the_path() {
    let host = Host::new();
    let elsewhere = moved();
    let started = elsewhere.path().join("started");
    let stand_in = |name: &str| {
        format!(
            "echo {name} >> '{}'\nexec '{luned}' \"$@\"\n",
            started.display(),
            luned = LUNED.as_str()
        )
    };
    script(&elsewhere.path().join("luned"), &stand_in("beside"));
    script(&host.bin().join("luned"), &stand_in("path"));
    let lune = elsewhere.path().join("lune");

    stop(pid(&watch(&host, &lune)));
    eventually("the daemon beside lune ends", || {
        (!held(&host)).then_some(())
    });
    fs::remove_file(elsewhere.path().join("luned")).unwrap();
    let _daemon = Detached {
        host: &host,
        pid: pid(&watch(&host, &lune)),
    };
    assert_eq!(fs::read_to_string(&started).unwrap(), "beside\npath\n");
}

#[test]
fn lune_watch_starts_a_daemon_of_its_version_in_the_place_of_an_older_one() {
    let host = Host::new();
    let mut older = stand_in(&host, OLDER, None);
    let said = info(host.vars());
    assert!(
        said.starts_with(&format!("luned {OLDER} (pid {})", older.pid())),
        "{said}"
    );

    let elsewhere = moved();
    let other = "if [ \"$1\" = --version ]; then echo 'luned 0.0.0'; exit; fi\nexit 1\n";
    let beside = elsewhere.path().join("luned");
    script(&beside, other);
    let said = refused(&host, &elsewhere.path().join("lune"));
    let mismatch = copy_format(CatalogEntry::Service(ServiceState::VersionMismatch)).render();
    assert!(said.contains(&mismatch), "{said}");
    assert!(!said.contains("luned"), "{said}");
    let verbose = refused_verbose(&host, &elsewhere.path().join("lune"));
    let real = beside.canonicalize().unwrap();
    let kept = format!("{} is 0.0.0, not newer", real.display());
    assert!(
        verbose.contains(&format!("luned {OLDER} (pid {}; ", older.pid())),
        "{verbose}"
    );
    assert!(verbose.contains(&kept), "{verbose}");
    assert_eq!(older.exit_status(), None);

    let current = watch(&host, Path::new(LUNE.as_str()));
    let _daemon = Detached {
        host: &host,
        pid: pid(&current),
    };
    let ended = older.ended("lune stops the older daemon");
    assert_eq!(ended.signal(), Some(Signal::TERM.as_raw()));
    assert_ne!(pid(&current), older.pid());
    let said = info(host.vars());
    let current = release::spelled(release::VERSION, release::built());
    assert!(said.starts_with(&format!("luned {current} ")), "{said}");
}

#[test]
fn lune_watch_replaces_a_daemon_of_no_level_only_with_a_newer_stamp() {
    let stamped = |built| release::spelled(release::VERSION, Some(built));

    let later = Host::new();
    let mut after = stand_in(&later, &stamped(u64::MAX), None);
    let said = refused(&later, Path::new(LUNE.as_str()));
    let mismatch = copy_format(CatalogEntry::Service(ServiceState::VersionMismatch)).render();
    assert!(said.contains(&mismatch), "{said}");
    let verbose = refused_verbose(&later, Path::new(LUNE.as_str()));
    assert!(verbose.contains("not newer"), "{verbose}");
    assert_eq!(after.exit_status(), None);

    let host = Host::new();
    let mut before = stand_in(&host, &stamped(0), None);
    if release::built().is_some() {
        let reached = pid(&watch(&host, Path::new(LUNE.as_str())));
        let _daemon = Detached {
            host: &host,
            pid: reached,
        };
        before.ended("lune stops the stamped daemon");
        assert_ne!(reached, before.pid());
    } else {
        let said = refused(&host, Path::new(LUNE.as_str()));
        assert!(said.contains(&mismatch), "{said}");
        let verbose = refused_verbose(&host, Path::new(LUNE.as_str()));
        assert!(
            verbose.contains(&format!("luned {} (pid ", stamped(0))),
            "{verbose}"
        );
        assert_eq!(before.exit_status(), None);
    }
}

#[test]
fn lune_and_luned_say_their_build_alike() {
    lune_protocol::stamp!();
    for (program, name) in [(LUNE.as_str(), "lune"), (LUNED.as_str(), "luned")] {
        let said = program::output(Command::new(program).arg("--version")).unwrap();
        assert!(said.status.success(), "{name} --version failed");
        assert_eq!(
            String::from_utf8_lossy(&said.stdout),
            format!("{name} {}\n", release::said())
        );
    }
}

#[test]
fn lunes_that_find_an_older_daemon_at_once_reach_the_one_in_its_place() {
    const LUNES: usize = 8;
    let host = Host::new();
    let mut older = stand_in(&host, OLDER, None);
    let pids: Vec<u32> = thread::scope(|scope| {
        let asking: Vec<_> = (0..LUNES)
            .map(|_| scope.spawn(|| pid(&watch(&host, Path::new(LUNE.as_str())))))
            .collect();
        asking
            .into_iter()
            .map(|asked| asked.join().unwrap())
            .collect()
    });
    let _daemon = Detached {
        host: &host,
        pid: pids[0],
    };
    older.ended("lune stops the older daemon");
    assert!(
        pids.iter()
            .all(|pid| *pid == pids[0] && *pid != older.pid()),
        "{pids:?}"
    );
}

#[test]
fn lune_watch_refuses_a_daemon_of_a_newer_protocol_and_leaves_it_be() {
    let host = Host::new();
    let mut newer = stand_in(&host, &ahead(NEWER), None);
    let said = refused(&host, Path::new(LUNE.as_str()));
    let ahead = copy_format(CatalogEntry::Service(ServiceState::VersionAhead)).render();
    assert!(said.contains(&ahead), "{said}");
    let verbose = refused_verbose(&host, Path::new(LUNE.as_str()));
    let pid = newer.pid();
    let next = lune_protocol::PROTOCOL + 1;
    let both = format!(
        "luned {NEWER} (pid {pid}; protocol {next}, talks to {next} and up) can't talk with this {}: \
         update this lune",
        release::own_named("lune")
    );
    assert!(verbose.contains(&both), "{verbose}");
    assert!(verbose.contains(&format!("`kill {pid}`")), "{verbose}");
    assert_eq!(newer.exit_status(), None);
}

#[test]
fn the_cli_asks_no_incompatible_daemon_and_info_says_it_is_one() {
    for (says, state) in [
        (OLDER.to_owned(), ServiceState::VersionMismatch),
        (ahead(NEWER), ServiceState::VersionAhead),
    ] {
        let incompatible = copy_format(CatalogEntry::Service(state)).render();
        let host = Host::new();
        let mut other = stand_in(&host, &says, None);
        let build = says.split('/').next().unwrap();
        let output = answered(host.vars().command(&LUNE).arg("agents"));
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{said}");
        assert!(said.contains(&incompatible), "{said}");
        let log = fs::read_to_string(host.home.path().join(".local/state/lune/lune.log")).unwrap();
        assert!(log.contains(build), "{log}");
        let theirs = format!("luned {build} (pid {}", other.pid());
        let verbose = answered(host.vars().command(&LUNE).args(["--verbose", "agents"]));
        let verbose_said = String::from_utf8_lossy(&verbose.stderr);
        assert!(!verbose.status.success(), "{verbose_said}");
        assert!(verbose_said.contains(&theirs), "{verbose_said}");
        assert!(
            verbose_said.contains(&release::own_named("lune")),
            "{verbose_said}"
        );

        let output = answered(host.vars().command(&LUNE).arg("info"));
        let out = String::from_utf8_lossy(&output.stdout);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}");
        assert!(out.starts_with(&format!("{theirs}), ")), "{out}");
        assert!(
            said.contains(&theirs) && said.contains(&release::own_named("lune")),
            "{said}"
        );
        assert_eq!(other.exit_status(), None);
    }
}

#[test]
fn lune_works_with_a_daemon_of_another_build_at_a_compatible_level() {
    for build in [OLDER, NEWER] {
        let host = Host::new();
        let mut other = stand_in(&host, &compatible(build), None);
        let output = answered(host.vars().command(&LUNE).arg("agents"));
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{build}: {said}");

        assert_eq!(pid(&watch(&host, Path::new(LUNE.as_str()))), other.pid());

        let output = answered(host.vars().command(&LUNE).arg("info"));
        let out = String::from_utf8_lossy(&output.stdout);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}");
        assert!(said.is_empty(), "{build}: {said}");
        let levels = lune_protocol::level::Levels::OWN;
        let luned = format!("luned {build} (pid {}), {levels}\n", other.pid());
        let lune = format!("lune {}, {levels}\n", release::said());
        assert_eq!(out, format!("{luned}{lune}"));
        assert_eq!(other.exit_status(), None, "lune leaves {build} running");
    }
}

#[test]
fn lune_watch_stops_no_process_but_the_one_the_kernel_says_listens() {
    let host = Host::new();
    let mut decoy = Running::spawn(Command::new("sleep").arg("60"));
    let mut older = stand_in(&host, OLDER, Some(decoy.pid()));
    let said = refused(&host, Path::new(LUNE.as_str()));
    let mismatch = copy_format(CatalogEntry::Service(ServiceState::VersionMismatch)).render();
    assert!(said.contains(&mismatch), "{said}");
    let verbose = refused_verbose(&host, Path::new(LUNE.as_str()));
    let listens = "kernel reports another process listens on its socket";
    assert!(verbose.contains(listens), "{verbose}");
    assert_eq!(decoy.exit_status(), None);
    assert_eq!(older.exit_status(), None);
}

#[test]
fn the_daemon_says_the_folder_it_reads_claude_code_s_sessions_in() {
    let host = Host::new();
    let home = tempfile::tempdir().unwrap();
    let claude = home.path().join(".claude");
    fs::create_dir_all(claude.join("sessions")).unwrap();
    let _daemon = start(Vars {
        home: Some(home.path()),
        ..host.vars()
    })
    .unwrap();
    let reads = told(&host).and_then(|info| info.claude_folder);
    assert_eq!(reads.as_deref(), Some(claude.as_os_str().as_bytes()));
}

pub fn stand_in(host: &Host, version: &str, says: Option<u32>) -> Running {
    let mut command = stand_in_command(host, version);
    if let Some(pid) = says {
        command.env(STAND_IN_PID, pid.to_string());
    }
    let stand_in = Running::spawn(&mut command);
    let said = says.unwrap_or(stand_in.pid());
    eventually("the stand-in answers", || {
        (answering(host)? == said).then_some(())
    });
    stand_in
}

fn stand_in_command(host: &Host, version: &str) -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["demand::stand_in_luned", "--exact", "--ignored"])
        .env(STAND_IN, host.folder())
        .env(STAND_IN_VERSION, version)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[test]
#[ignore = "the stand-in for a daemon of another version, which a test runs as a process"]
fn stand_in_luned() {
    let Some(folder) = env::var_os(STAND_IN) else {
        return;
    };
    let says = says(&env::var(STAND_IN_VERSION).unwrap());
    let pid = env::var(STAND_IN_PID).map_or(std::process::id(), |pid| pid.parse().unwrap());
    let claim = Claim::take(Path::new(&folder)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let listener = tokio::net::UnixListener::bind(claim.socket()).unwrap();
        tonic::transport::Server::builder()
            .add_service(DaemonServer::new(StandIn { says, pid }))
            .serve_with_incoming(UnixListenerStream::new(listener))
            .await
            .unwrap();
    });
}

#[derive(Clone)]
pub struct Says {
    pub version: String,
    pub built: Option<u64>,
    pub protocol: Option<u32>,
    pub protocol_min: Option<u32>,
}

pub fn says(said: &str) -> Says {
    let (spelled, levels) = match said.split_once('/') {
        Some((spelled, levels)) => {
            let (level, min) = levels.split_once('/').unwrap();
            (
                spelled,
                Some((level.parse().unwrap(), min.parse().unwrap())),
            )
        }
        None => (said, None),
    };
    let (version, built) = match spelled.split_once('+') {
        Some((version, stamp)) => (version.to_owned(), Some(stamp.parse().unwrap())),
        None => (spelled.to_owned(), None),
    };
    Says {
        version,
        built,
        protocol: levels.map(|(level, _)| level),
        protocol_min: levels.map(|(_, min)| min),
    }
}

pub fn at_levels(build: &str, level: u32, min: u32) -> String {
    format!("{build}/{level}/{min}")
}

pub fn ahead(build: &str) -> String {
    let next = lune_protocol::PROTOCOL + 1;
    at_levels(build, next, next)
}

pub fn compatible(build: &str) -> String {
    at_levels(build, lune_protocol::PROTOCOL, lune_protocol::PROTOCOL_MIN)
}

pub fn bridged_stand_in(version: &str) -> String {
    let program = env::current_exe().unwrap();
    let test = "demand::stand_in_bridged_luned --exact --ignored";
    let to = "3>&1 1>/dev/null 2>/dev/null";
    format!(
        "exec env {STAND_IN_BRIDGED}='{version}' '{}' {test} {to}\n",
        program.display()
    )
}

#[test]
#[ignore = "the stand-in for a daemon of another version that lune bridge hands on, which a test \
            runs as a process"]
fn stand_in_bridged_luned() {
    let Ok(said) = env::var(STAND_IN_BRIDGED) else {
        return;
    };
    let says = says(&said);
    let mut out = OpenOptions::new().write(true).open(BRIDGED_FD).unwrap();
    out.write_all(luned::BRIDGED).unwrap();
    let (served, relayed) = UnixStream::pair().unwrap();
    let mut up = relayed.try_clone().unwrap();
    let mut down = relayed;
    thread::spawn(move || {
        relay(&mut io::stdin(), &mut up);
        std::process::exit(0);
    });
    thread::spawn(move || relay(&mut down, &mut out));
    served.set_nonblocking(true).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let served = tokio::net::UnixStream::from_std(served).unwrap();
        let pid = std::process::id();
        let stand_in = StandIn { says, pid };
        tonic::transport::Server::builder()
            .add_service(DaemonServer::new(stand_in))
            .serve_with_incoming(tokio_stream::once(Ok::<_, io::Error>(served)).chain(pending()))
            .await
            .unwrap();
    });
}

fn relay(from: &mut impl Read, to: &mut impl Write) {
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(read) = from.read(&mut buffer) {
        if read == 0 || to.write_all(&buffer[..read]).is_err() {
            return;
        }
    }
}

struct StandIn {
    says: Says,
    pid: u32,
}

#[tonic::async_trait]
impl Daemon for StandIn {
    async fn info(&self, _: Request<()>) -> Result<Response<InfoResponse>, Status> {
        let Says {
            version,
            built,
            protocol,
            protocol_min,
        } = self.says.clone();
        let info = InfoResponse {
            version,
            built,
            pid: self.pid,
            protocol,
            protocol_min,
            ..InfoResponse::default()
        };
        Ok(Response::new(info))
    }

    async fn list_agents(&self, _: Request<()>) -> Result<Response<ListAgentsResponse>, Status> {
        Ok(Response::new(ListAgentsResponse::default()))
    }

    async fn register_push_device(
        &self,
        _: Request<api::RegisterPushDeviceRequest>,
    ) -> Result<Response<api::RegisterPushDeviceResponse>, Status> {
        Err(Status::unimplemented(
            "StandIn does not register push devices",
        ))
    }

    async fn unregister_push_device(
        &self,
        _: Request<api::UnregisterPushDeviceRequest>,
    ) -> Result<Response<api::UnregisterPushDeviceResponse>, Status> {
        Err(Status::unimplemented(
            "StandIn does not unregister push devices",
        ))
    }

    type StartPairingStream =
        tokio_stream::wrappers::ReceiverStream<Result<api::StartPairingResponse, Status>>;

    async fn start_pairing(
        &self,
        _: Request<api::StartPairingRequest>,
    ) -> Result<Response<Self::StartPairingStream>, Status> {
        Err(Status::unimplemented("StandIn does not start pairing"))
    }

    async fn list_devices(
        &self,
        _: Request<api::ListDevicesRequest>,
    ) -> Result<Response<api::ListDevicesResponse>, Status> {
        Err(Status::unimplemented("StandIn does not list devices"))
    }

    async fn revoke_device(
        &self,
        _: Request<api::RevokeDeviceRequest>,
    ) -> Result<Response<api::RevokeDeviceResponse>, Status> {
        Err(Status::unimplemented("StandIn does not revoke devices"))
    }

    async fn claim_pairing(
        &self,
        _: Request<api::ClaimPairingRequest>,
    ) -> Result<Response<api::ClaimPairingResponse>, Status> {
        Err(Status::unimplemented("StandIn does not claim pairing"))
    }

    async fn list_worktree_files(
        &self,
        _: Request<api::ListWorktreeFilesRequest>,
    ) -> Result<Response<api::ListWorktreeFilesResponse>, Status> {
        Err(Status::unimplemented(
            "StandIn does not list worktree files",
        ))
    }

    async fn read_worktree_file(
        &self,
        _: Request<api::ReadWorktreeFileRequest>,
    ) -> Result<Response<api::ReadWorktreeFileResponse>, Status> {
        Err(Status::unimplemented(
            "StandIn does not read worktree files",
        ))
    }

    async fn list_scratch(
        &self,
        _: Request<api::ListScratchRequest>,
    ) -> Result<Response<api::ListScratchResponse>, Status> {
        Err(Status::unimplemented("StandIn does not list scratch"))
    }

    async fn start_scratch(
        &self,
        _: Request<api::StartScratchRequest>,
    ) -> Result<Response<api::StartScratchResponse>, Status> {
        Err(Status::unimplemented("StandIn does not start scratch"))
    }

    type PromoteScratchStream = tokio_stream::Empty<Result<api::PromoteScratchResponse, Status>>;

    async fn promote_scratch(
        &self,
        _: Request<api::PromoteScratchRequest>,
    ) -> Result<Response<Self::PromoteScratchStream>, Status> {
        Err(Status::unimplemented("StandIn does not promote scratch"))
    }

    async fn watch(&self, _: Request<WatchRequest>) -> Result<Response<api::Host>, Status> {
        Err(Status::unimplemented("Watch is retired"))
    }

    async fn watch_changes(
        &self,
        _: Request<WatchChangesRequest>,
    ) -> Result<Response<api::WatchResponse>, Status> {
        let version = HostVersion::new(NonZeroU32::new(self.pid).unwrap(), 0);
        Ok(Response::new(api::WatchResponse::host(
            version,
            api::Host::default(),
        )))
    }

    async fn watch_local_changes(
        &self,
        _: Request<WatchLocalChangesRequest>,
    ) -> Result<Response<api::WatchLocalResponse>, Status> {
        let version = LocalVersion::new(NonZeroU32::new(self.pid).unwrap(), 0);
        Ok(Response::new(api::WatchLocalResponse::host(
            version,
            api::remote::Host::default(),
        )))
    }

    type KeepChecksStream = tokio_stream::Empty<Result<KeepChecksResponse, Status>>;

    async fn keep_checks(
        &self,
        _: Request<KeepChecksRequest>,
    ) -> Result<Response<Self::KeepChecksStream>, Status> {
        Err(Status::unimplemented("a stand-in asks gh nothing"))
    }

    type FileIssueStream = tokio_stream::Empty<Result<FileIssueResponse, Status>>;

    async fn file_issue(
        &self,
        _: Request<FileIssueRequest>,
    ) -> Result<Response<Self::FileIssueStream>, Status> {
        Err(Status::unimplemented("a stand-in asks gh nothing"))
    }

    type DraftIssueStream = tokio_stream::Empty<Result<api::DraftIssueResponse, Status>>;

    async fn draft_issue(
        &self,
        _: Request<api::DraftIssueRequest>,
    ) -> Result<Response<Self::DraftIssueStream>, Status> {
        Err(Status::unimplemented("a stand-in asks gh nothing"))
    }

    type CreateIssueStream = tokio_stream::Empty<Result<FileIssueResponse, Status>>;

    async fn create_issue(
        &self,
        _: Request<api::CreateIssueRequest>,
    ) -> Result<Response<Self::CreateIssueStream>, Status> {
        Err(Status::unimplemented("a stand-in asks gh nothing"))
    }

    async fn issue_repositories(
        &self,
        _: Request<IssueRepositoriesRequest>,
    ) -> Result<Response<IssueRepositoriesResponse>, Status> {
        Err(Status::unimplemented("a stand-in reads no remotes"))
    }

    type InspectPullAckStream = tokio_stream::Empty<Result<api::InspectPullAckResponse, Status>>;

    async fn inspect_pull_ack(
        &self,
        _: Request<api::InspectPullAckRequest>,
    ) -> Result<Response<Self::InspectPullAckStream>, Status> {
        Err(Status::unimplemented("a stand-in asks gh nothing"))
    }

    type PostPullAckStream = tokio_stream::Empty<Result<api::PostPullAckResponse, Status>>;

    async fn post_pull_ack(
        &self,
        _: Request<api::PostPullAckRequest>,
    ) -> Result<Response<Self::PostPullAckStream>, Status> {
        Err(Status::unimplemented("a stand-in asks gh nothing"))
    }

    type InspectReviewPostStream =
        tokio_stream::Empty<Result<api::InspectReviewPostResponse, Status>>;

    async fn inspect_review_post(
        &self,
        _: Request<api::InspectReviewPostRequest>,
    ) -> Result<Response<Self::InspectReviewPostStream>, Status> {
        Err(Status::unimplemented("a stand-in posts no review comments"))
    }

    type PostReviewCommentsStream =
        tokio_stream::Empty<Result<api::PostReviewCommentsResponse, Status>>;

    async fn post_review_comments(
        &self,
        _: Request<api::PostReviewCommentsRequest>,
    ) -> Result<Response<Self::PostReviewCommentsStream>, Status> {
        Err(Status::unimplemented("a stand-in posts no review comments"))
    }

    async fn watch_review(
        &self,
        _: Request<api::WatchReviewRequest>,
    ) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("a stand-in watches no reviews"))
    }

    async fn unwatch_review(
        &self,
        _: Request<api::UnwatchReviewRequest>,
    ) -> Result<Response<api::UnwatchReviewResponse>, Status> {
        Err(Status::unimplemented("a stand-in watches no reviews"))
    }

    async fn set_review_hidden(
        &self,
        _: Request<api::SetReviewHiddenRequest>,
    ) -> Result<Response<api::SetReviewHiddenResponse>, Status> {
        Err(Status::unimplemented("a stand-in watches no reviews"))
    }

    async fn start_orchestrator(
        &self,
        _: Request<api::StartOrchestratorRequest>,
    ) -> Result<Response<api::StartOrchestratorResponse>, Status> {
        Err(Status::unimplemented("a stand-in starts no orchestrators"))
    }

    async fn stop_orchestrator(
        &self,
        _: Request<api::StopOrchestratorRequest>,
    ) -> Result<Response<api::StopOrchestratorResponse>, Status> {
        Err(Status::unimplemented("a stand-in stops no orchestrators"))
    }

    async fn list_orchestrators(
        &self,
        _: Request<api::ListOrchestratorsRequest>,
    ) -> Result<Response<api::ListOrchestratorsResponse>, Status> {
        Err(Status::unimplemented("a stand-in lists no orchestrators"))
    }

    async fn note_journal(
        &self,
        _: Request<api::NoteJournalRequest>,
    ) -> Result<Response<api::NoteJournalResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no needs"))
    }

    async fn need_you(
        &self,
        _: Request<api::NeedYouRequest>,
    ) -> Result<Response<api::NeedYouResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no needs"))
    }

    async fn need_done(
        &self,
        _: Request<api::NeedDoneRequest>,
    ) -> Result<Response<api::NeedDoneResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no needs"))
    }

    async fn list_needs(
        &self,
        _: Request<api::ListNeedsRequest>,
    ) -> Result<Response<api::ListNeedsResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no needs"))
    }

    async fn talk_brief(
        &self,
        _: Request<api::TalkBriefRequest>,
    ) -> Result<Response<api::TalkBriefResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no talk brief"))
    }

    async fn note_input(&self, _: Request<api::NoteInputRequest>) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("a stand-in notes no input"))
    }

    async fn open_terminal(
        &self,
        _: Request<api::OpenTerminalRequest>,
    ) -> Result<Response<api::OpenTerminalResponse>, Status> {
        Err(Status::unimplemented("a stand-in opens no terminal"))
    }

    async fn update_ask_view(
        &self,
        _: Request<api::UpdateAskViewRequest>,
    ) -> Result<Response<api::UpdateAskViewResponse>, Status> {
        Err(Status::unimplemented("a stand-in updates no ask view"))
    }

    async fn focus_view(&self, _: Request<api::FocusViewRequest>) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("a stand-in focuses no view"))
    }

    async fn send_input(&self, _: Request<api::SendInputRequest>) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("a stand-in sends no input"))
    }

    async fn dump_terminal(
        &self,
        _: Request<api::DumpTerminalRequest>,
    ) -> Result<Response<api::DumpTerminalResponse>, Status> {
        Err(Status::unimplemented("a stand-in dumps no terminal"))
    }

    async fn read_review_findings(
        &self,
        _: Request<api::ReadReviewFindingsRequest>,
    ) -> Result<Response<api::ReadReviewFindingsResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn update_review_findings(
        &self,
        _: Request<api::UpdateReviewFindingsRequest>,
    ) -> Result<Response<api::UpdateReviewFindingsResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn record_review_finding_issue(
        &self,
        _: Request<api::RecordReviewFindingIssueRequest>,
    ) -> Result<Response<api::RecordReviewFindingIssueResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn list_saved_reviews(
        &self,
        _: Request<api::ListSavedReviewsRequest>,
    ) -> Result<Response<api::ListSavedReviewsResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn create_automation(
        &self,
        _: Request<api::CreateAutomationRequest>,
    ) -> Result<Response<api::CreateAutomationResponse>, Status> {
        Err(Status::unimplemented("a stand-in creates no automation"))
    }

    async fn list_automations(
        &self,
        _: Request<api::ListAutomationsRequest>,
    ) -> Result<Response<api::ListAutomationsResponse>, Status> {
        Err(Status::unimplemented("a stand-in lists no automations"))
    }

    async fn show_automation(
        &self,
        _: Request<api::ShowAutomationRequest>,
    ) -> Result<Response<api::ShowAutomationResponse>, Status> {
        Err(Status::unimplemented("a stand-in shows no automation"))
    }

    async fn update_automation(
        &self,
        _: Request<api::UpdateAutomationRequest>,
    ) -> Result<Response<api::UpdateAutomationResponse>, Status> {
        Err(Status::unimplemented("a stand-in updates no automation"))
    }

    async fn remove_automation(
        &self,
        _: Request<api::RemoveAutomationRequest>,
    ) -> Result<Response<api::RemoveAutomationResponse>, Status> {
        Err(Status::unimplemented("a stand-in removes no automation"))
    }

    async fn run_automation_now(
        &self,
        _: Request<api::RunAutomationNowRequest>,
    ) -> Result<Response<api::RunAutomationNowResponse>, Status> {
        Err(Status::unimplemented("a stand-in runs no automation"))
    }

    async fn list_automation_runs(
        &self,
        _: Request<api::ListAutomationRunsRequest>,
    ) -> Result<Response<api::ListAutomationRunsResponse>, Status> {
        Err(Status::unimplemented("a stand-in lists no automation runs"))
    }

    async fn show_automation_run(
        &self,
        _: Request<api::ShowAutomationRunRequest>,
    ) -> Result<Response<api::ShowAutomationRunResponse>, Status> {
        Err(Status::unimplemented("a stand-in shows no automation run"))
    }

    async fn change_projects(
        &self,
        _: Request<api::ChangeProjectsRequest>,
    ) -> Result<Response<api::ChangeProjectsResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no projects"))
    }

    type MakeWorktreeStream = tokio_stream::Empty<Result<api::MakeWorktreeResponse, Status>>;

    async fn make_worktree(
        &self,
        _: Request<api::MakeWorktreeRequest>,
    ) -> Result<Response<Self::MakeWorktreeStream>, Status> {
        Err(Status::unimplemented("a stand-in makes no worktree"))
    }

    type ListWorkStream = tokio_stream::Empty<Result<api::ListWorkResponse, Status>>;

    async fn list_work(
        &self,
        _: Request<api::ListWorkRequest>,
    ) -> Result<Response<Self::ListWorkStream>, Status> {
        Err(Status::unimplemented("a stand-in lists no work"))
    }

    type ReadDiffStream = tokio_stream::Empty<Result<api::ReadDiffResponse, Status>>;

    async fn read_diff(
        &self,
        _: Request<api::ReadDiffRequest>,
    ) -> Result<Response<Self::ReadDiffStream>, Status> {
        Err(Status::unimplemented("a stand-in reads no diff"))
    }

    async fn list_skills(
        &self,
        _: Request<ListSkillsRequest>,
    ) -> Result<Response<ListSkillsResponse>, Status> {
        Err(Status::unimplemented("a stand-in finds no skills"))
    }

    async fn list_quick_commands(
        &self,
        _: Request<api::ListQuickCommandsRequest>,
    ) -> Result<Response<api::ListQuickCommandsResponse>, Status> {
        Err(Status::unimplemented("a stand-in finds no quick commands"))
    }

    async fn list_repositories(
        &self,
        _: Request<ListRepositoriesRequest>,
    ) -> Result<Response<ListRepositoriesResponse>, Status> {
        Err(Status::unimplemented("a stand-in knows no repository"))
    }

    type ListGithubRepositoriesStream =
        tokio_stream::Empty<Result<api::ListGithubRepositoriesResponse, Status>>;

    async fn list_github_repositories(
        &self,
        _: Request<api::ListGithubRepositoriesRequest>,
    ) -> Result<Response<Self::ListGithubRepositoriesStream>, Status> {
        Err(Status::unimplemented("a stand-in asks gh nothing"))
    }

    type CloneRepositoryStream = tokio_stream::Empty<Result<api::CloneRepositoryResponse, Status>>;

    async fn clone_repository(
        &self,
        _: Request<api::CloneRepositoryRequest>,
    ) -> Result<Response<Self::CloneRepositoryStream>, Status> {
        Err(Status::unimplemented("a stand-in clones nothing"))
    }

    type NewProjectStream = tokio_stream::Empty<Result<api::NewProjectResponse, Status>>;

    async fn new_project(
        &self,
        _: Request<api::NewProjectRequest>,
    ) -> Result<Response<Self::NewProjectStream>, Status> {
        Err(Status::unimplemented("a stand-in makes nothing"))
    }

    async fn keep_printed(
        &self,
        _: Request<KeepPrintedRequest>,
    ) -> Result<Response<KeepPrintedResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps nothing printed"))
    }

    async fn keep_handoff(
        &self,
        _: Request<KeepHandoffRequest>,
    ) -> Result<Response<KeepHandoffResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no handoff"))
    }

    async fn list_contents(
        &self,
        _: Request<ListContentsRequest>,
    ) -> Result<Response<ListContentsResponse>, Status> {
        Err(Status::unimplemented("a stand-in lists nothing"))
    }

    async fn transcript_ends(
        &self,
        _: Request<TranscriptEndsRequest>,
    ) -> Result<Response<TranscriptEndsResponse>, Status> {
        Err(Status::unimplemented("a stand-in reads no transcripts"))
    }

    async fn list_sessions(
        &self,
        _: Request<ListSessionsRequest>,
    ) -> Result<Response<ListSessionsResponse>, Status> {
        Err(Status::unimplemented("a stand-in lists no sessions"))
    }

    async fn search_sessions(
        &self,
        _: Request<SearchSessionsRequest>,
    ) -> Result<Response<SearchSessionsResponse>, Status> {
        Err(Status::unimplemented("a stand-in searches no sessions"))
    }

    async fn waiting(
        &self,
        _: Request<WaitingRequest>,
    ) -> Result<Response<WaitingResponse>, Status> {
        Err(Status::unimplemented("a stand-in shows no screen"))
    }

    async fn answer(&self, _: Request<AnswerRequest>) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("a stand-in answers no agent"))
    }

    type AskStream = tokio_stream::Empty<Result<AskResponse, Status>>;

    async fn ask(&self, _: Request<AskRequest>) -> Result<Response<Self::AskStream>, Status> {
        Err(Status::unimplemented("a stand-in runs no agent"))
    }

    type AskReviewStream = tokio_stream::Empty<Result<AskResponse, Status>>;

    async fn ask_review(
        &self,
        _: Request<AskReviewRequest>,
    ) -> Result<Response<Self::AskReviewStream>, Status> {
        Err(Status::unimplemented("a stand-in runs no review agent"))
    }

    type PasteStream = tokio_stream::Empty<Result<PasteResponse, Status>>;

    async fn paste(&self, _: Request<PasteRequest>) -> Result<Response<Self::PasteStream>, Status> {
        Err(Status::unimplemented("a stand-in makes no worktree"))
    }

    async fn start_flow(
        &self,
        _: Request<api::StartFlowRequest>,
    ) -> Result<Response<api::FlowStateResponse>, Status> {
        Err(Status::unimplemented("a stand-in runs no flows"))
    }

    async fn start_review_flow(
        &self,
        _: Request<api::StartReviewFlowRequest>,
    ) -> Result<Response<api::FlowStateResponse>, Status> {
        Err(Status::unimplemented("a stand-in runs no flows"))
    }

    async fn start_review_fix_flow(
        &self,
        _: Request<api::StartReviewFixFlowRequest>,
    ) -> Result<Response<api::FlowStateResponse>, Status> {
        Err(Status::unimplemented("a stand-in runs no flows"))
    }

    async fn control_flow(
        &self,
        _: Request<api::ControlFlowRequest>,
    ) -> Result<Response<api::FlowStateResponse>, Status> {
        Err(Status::unimplemented("a stand-in runs no flows"))
    }

    async fn set_flow_limits(
        &self,
        _: Request<api::SetFlowLimitsRequest>,
    ) -> Result<Response<api::SetFlowLimitsResponse>, Status> {
        Err(Status::unimplemented("a stand-in runs no flows"))
    }

    async fn set_flow_hold(
        &self,
        _: Request<api::SetFlowHoldRequest>,
    ) -> Result<Response<api::SetFlowHoldResponse>, Status> {
        Err(Status::unimplemented("a stand-in runs no flows"))
    }

    async fn move_flow(
        &self,
        _: Request<api::MoveFlowRequest>,
    ) -> Result<Response<api::MoveFlowResponse>, Status> {
        Err(Status::unimplemented("a stand-in runs no flows"))
    }

    async fn report_flow_step(
        &self,
        _: Request<api::ReportFlowStepRequest>,
    ) -> Result<Response<api::ReportFlowStepResponse>, Status> {
        Err(Status::unimplemented("a stand-in runs no flows"))
    }

    async fn list_flows(
        &self,
        _: Request<api::ListFlowsRequest>,
    ) -> Result<Response<api::ListFlowsResponse>, Status> {
        Err(Status::unimplemented("a stand-in lists no flows"))
    }

    async fn list_overnight_queue(
        &self,
        _: Request<api::ListOvernightQueueRequest>,
    ) -> Result<Response<api::ListOvernightQueueResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no overnight queue"))
    }

    async fn add_overnight_queue(
        &self,
        _: Request<api::AddOvernightQueueRequest>,
    ) -> Result<Response<api::AddOvernightQueueResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no overnight queue"))
    }

    async fn remove_overnight_queue(
        &self,
        _: Request<api::RemoveOvernightQueueRequest>,
    ) -> Result<Response<api::RemoveOvernightQueueResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no overnight queue"))
    }

    async fn prune_overnight_queue(
        &self,
        _: Request<api::PruneOvernightQueueRequest>,
    ) -> Result<Response<api::PruneOvernightQueueResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no overnight queue"))
    }

    async fn hardware(
        &self,
        _: Request<api::HardwareRequest>,
    ) -> Result<Response<api::HardwareResponse>, Status> {
        Err(Status::unimplemented("a stand-in reads no hardware"))
    }

    async fn builds(
        &self,
        _: Request<api::BuildsRequest>,
    ) -> Result<Response<api::BuildsResponse>, Status> {
        Err(Status::unimplemented("a stand-in says no builds"))
    }

    async fn update_mux(
        &self,
        _: Request<api::UpdateMuxRequest>,
    ) -> Result<Response<api::UpdateMuxResponse>, Status> {
        Err(Status::unimplemented("a stand-in says no builds"))
    }

    async fn journal(
        &self,
        _: Request<api::JournalRequest>,
    ) -> Result<Response<api::JournalResponse>, Status> {
        Err(Status::unimplemented("a stand-in keeps no journal"))
    }

    async fn list_listening_ports(
        &self,
        _: Request<api::ListListeningPortsRequest>,
    ) -> Result<Response<api::ListListeningPortsResponse>, Status> {
        Err(Status::unimplemented("a stand-in lists no ports"))
    }

    async fn open_forward(
        &self,
        _: Request<api::OpenForwardRequest>,
    ) -> Result<Response<api::OpenForwardResponse>, Status> {
        Err(Status::unimplemented("a stand-in opens no forward"))
    }

    async fn close_forward(
        &self,
        _: Request<api::CloseForwardRequest>,
    ) -> Result<Response<api::CloseForwardResponse>, Status> {
        Err(Status::unimplemented("a stand-in closes no forward"))
    }

    async fn list_forwards(
        &self,
        _: Request<api::ListForwardsRequest>,
    ) -> Result<Response<api::ListForwardsResponse>, Status> {
        Err(Status::unimplemented("a stand-in lists no forwards"))
    }

    type TunnelStream = tokio_stream::Empty<Result<api::TunnelFromServer, Status>>;

    async fn tunnel(
        &self,
        _: Request<Streaming<api::TunnelFromClient>>,
    ) -> Result<Response<Self::TunnelStream>, Status> {
        Err(Status::unimplemented("a stand-in tunnels nothing"))
    }

    type PrunesStream = tokio_stream::Empty<Result<PrunesResponse, Status>>;

    async fn prunes(
        &self,
        _: Request<PrunesRequest>,
    ) -> Result<Response<Self::PrunesStream>, Status> {
        Err(Status::unimplemented("a stand-in deletes no worktree"))
    }

    type PruneStream = tokio_stream::Empty<Result<PruneResponse, Status>>;

    async fn prune(&self, _: Request<PruneRequest>) -> Result<Response<Self::PruneStream>, Status> {
        Err(Status::unimplemented("a stand-in deletes no worktree"))
    }

    type RebaseStream = tokio_stream::Empty<Result<RebaseResponse, Status>>;

    async fn rebase(
        &self,
        _: Request<RebaseRequest>,
    ) -> Result<Response<Self::RebaseStream>, Status> {
        Err(Status::unimplemented("a stand-in rebases no branch"))
    }

    async fn git_status(
        &self,
        _: Request<api::GitStatusRequest>,
    ) -> Result<Response<api::GitStatusResponse>, Status> {
        Err(Status::unimplemented("a stand-in reads no git status"))
    }

    async fn git_stage(
        &self,
        _: Request<api::GitStageRequest>,
    ) -> Result<Response<api::GitStageResponse>, Status> {
        Err(Status::unimplemented("a stand-in stages no files"))
    }

    type GitCommitStream = tokio_stream::Empty<Result<api::GitCommitResponse, Status>>;

    async fn git_commit(
        &self,
        _: Request<api::GitCommitRequest>,
    ) -> Result<Response<Self::GitCommitStream>, Status> {
        Err(Status::unimplemented("a stand-in makes no commits"))
    }

    type GitPushStream = tokio_stream::Empty<Result<api::GitPushResponse, Status>>;

    async fn git_push(
        &self,
        _: Request<api::GitPushRequest>,
    ) -> Result<Response<Self::GitPushStream>, Status> {
        Err(Status::unimplemented("a stand-in pushes no branch"))
    }

    type CreatePullRequestStream =
        tokio_stream::Empty<Result<api::CreatePullRequestResponse, Status>>;

    async fn create_pull_request(
        &self,
        _: Request<api::CreatePullRequestRequest>,
    ) -> Result<Response<Self::CreatePullRequestStream>, Status> {
        Err(Status::unimplemented("a stand-in opens no pull request"))
    }

    type DraftSourceControlStream =
        tokio_stream::Empty<Result<api::DraftSourceControlResponse, Status>>;

    async fn draft_source_control(
        &self,
        _: Request<api::DraftSourceControlRequest>,
    ) -> Result<Response<Self::DraftSourceControlStream>, Status> {
        Err(Status::unimplemented("a stand-in drafts nothing"))
    }

    type KeepImageStream = tokio_stream::Empty<Result<KeepImageResponse, Status>>;

    async fn keep_image(
        &self,
        _: Request<Streaming<KeepImageRequest>>,
    ) -> Result<Response<Self::KeepImageStream>, Status> {
        Err(Status::unimplemented("a stand-in keeps no image"))
    }

    async fn say(&self, _: Request<api::SayRequest>) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("a stand-in reads nothing aloud"))
    }

    type ShowStream = tokio_stream::Empty<Result<api::ShowResponse, Status>>;

    async fn show(
        &self,
        _: Request<Streaming<api::ShowRequest>>,
    ) -> Result<Response<Self::ShowStream>, Status> {
        Err(Status::unimplemented("a stand-in shows no layout"))
    }

    type FramesStream = tokio_stream::Empty<Result<luned::mux::own::api::ToViewer, Status>>;

    async fn frames(
        &self,
        _: Request<Streaming<api::FramesRequest>>,
    ) -> Result<Response<Self::FramesStream>, Status> {
        Err(Status::unimplemented("a stand-in shows no terminal"))
    }

    type HoldSizeStream = tokio_stream::Empty<Result<api::HoldSizeResponse, Status>>;

    async fn hold_size(
        &self,
        _: Request<Streaming<api::HoldSizeRequest>>,
    ) -> Result<Response<Self::HoldSizeStream>, Status> {
        Err(Status::unimplemented("a stand-in holds no terminal size"))
    }

    async fn list_resume(
        &self,
        _: Request<api::ListResumeRequest>,
    ) -> Result<Response<api::ListResumeResponse>, Status> {
        Err(Status::unimplemented("a stand-in lists no resume records"))
    }

    async fn reload_resume(
        &self,
        _: Request<api::ReloadResumeRequest>,
    ) -> Result<Response<api::ReloadResumeResponse>, Status> {
        Err(Status::unimplemented("a stand-in reloads no resume rules"))
    }
}

#[test]
fn the_waits_of_half_a_minute_hold_side_by_side() {
    side_by_side(
        const {
            Waits::of([
                (
                    "the daemon ends alone",
                    the_daemon_ends_once_nothing_has_kept_it_for_a_while,
                ),
                (
                    "a terminal keeps the daemon",
                    crate::own::the_daemon_runs_on_while_a_terminal_does,
                ),
                (
                    "a client keeps the daemon",
                    the_daemon_runs_on_while_a_client_watches_it,
                ),
                (
                    "a client keeps the machines it watches",
                    crate::remote::a_daemon_a_client_keeps_keeps_the_machines_it_watches_running,
                ),
                (
                    "two daemons that watch each other end",
                    crate::remote::two_daemons_that_watch_each_other_and_nothing_else_end,
                ),
            ])
        },
    );
}

fn the_daemon_ends_once_nothing_has_kept_it_for_a_while(_: Slot) {
    let host = Host::new();
    let mut daemon = start(host.vars()).unwrap();
    host.host();
    let _silent = UnixStream::connect(host.runtime.path().join(SOCKET)).unwrap();
    let alone = Began::now();
    let early = const { Span::of(ALONE.saturating_sub(SWEEP)) };
    daemon.runs_through(early, "the daemon ends before it is alone long enough");
    let ended = daemon.ended("the daemon ends once alone");
    let lasted = alone.lasted();

    assert!(ended.success(), "{ended}");
    lasted.at_least(ALONE, "the daemon ends only once alone that long");
    assert!(!host.runtime.path().join(SOCKET).exists());
    let none = format!("no terminal for {}s", ALONE.as_secs());
    daemon.says("the daemon says why it ends", |line| line.contains(&none));
}

fn the_daemon_runs_on_while_a_client_watches_it(_: Slot) {
    let host = Host::new();
    let mut daemon = start(host.vars()).unwrap();
    let folder = folder_in(host.runtime.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut watching = luned::connect(&folder, PATIENT).await.unwrap();
        let mut after: Option<HostVersion> = None;
        let watched = const { Span::of(ALONE.saturating_add(SWEEP.saturating_mul(3))) };
        lune_waits::repeated_through(watched, "the daemon answers a watch", async || {
            let asked = watching
                .watch_changes(WatchChangesRequest {
                    after: after.map(HostVersion::to_api),
                    waiter: ClientWaiter::Client.into(),
                })
                .await;
            let response = asked.expect("the daemon ended").into_inner();
            after = Some(match after {
                None => response.read_host().unwrap().version(),
                Some(seen) => match response.read_after(seen).unwrap() {
                    WatchedAfter::Host(host) => host.version(),
                    WatchedAfter::Unchanged => seen,
                },
            });
        })
        .await;
    });
    assert_eq!(daemon.exit_status(), None);
}
