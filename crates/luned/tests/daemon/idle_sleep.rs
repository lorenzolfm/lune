use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use lune_domain::projects::Opens;
use lune_waits::{Patience, eventually, eventually_or_stalled, eventually_showing};
use luned::api::change_projects_request::{AddProject, Change, CloseView, SleepView, WakeView};
use luned::api::show_request::{self, Event, Hello, Size, open};
use luned::api::show_response::{self, Laid, view::Found};
use luned::api::{
    self, Harness, ListResumeRequest, ListResumeResponse, ReloadResumeRequest, ResumePersistence,
    ShowRequest, ShowResponse, TerminalKey, terminal,
};
use luned::mux::own::api as mux_api;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Streaming;

use crate::agents::file_of_pid;
use crate::host::{Host, PATIENT, folder_in};
use crate::own::Owned;
use crate::projects::asked;
use crate::starts::{
    NORMAL, UNSHOWN, Window, in_sidebar, key_of, mode, projects_of, shown, work_in,
};

pub const CLAUDE_UUID: &str = "015d3962-6f9e-45c3-92bc-c7cef5068215";
const AGY_UUID: &str = "9c696c75-660f-4097-934f-e1cc290e4bd1";
const CODEX_UUID: &str = "01a222f4-cde9-75d3-9267-061cca269c80";

struct Shown<'a> {
    _host: &'a Host,
    runtime: &'a tokio::runtime::Runtime,
    asks: mpsc::Sender<ShowRequest>,
    heard: Streaming<ShowResponse>,
    laid: Option<Laid>,
}

impl<'a> Shown<'a> {
    fn new(host: &'a Host, runtime: &'a tokio::runtime::Runtime, worktree: u64) -> Self {
        let folder = folder_in(host.runtime.path()).unwrap();
        let (asks, asked) = mpsc::channel(16);
        let hello = Hello {
            worktree,
            size: Some(Size {
                columns: 80,
                rows: 24,
            }),
            runs_in: None,
            again: false,
            on: None,
            machine: None,
        };
        asks.try_send(ShowRequest {
            event: Some(Event::Hello(hello)),
            asked: 0,
        })
        .unwrap();
        let heard = runtime.block_on(async move {
            let mut daemon = luned::connect(&folder, PATIENT).await.unwrap();
            daemon
                .show(ReceiverStream::new(asked))
                .await
                .unwrap()
                .into_inner()
        });
        let mut shown = Shown {
            _host: host,
            runtime,
            asks,
            heard,
            laid: None,
        };
        shown.until("first layout", |_| true);
        shown
    }

    fn open_shell(&mut self) -> (u64, TerminalKey) {
        let open = show_request::Open {
            beside: Some(open::Beside::Largest(())),
            opens: Some(Opens::Shell.to_api()),
        };
        self.asks
            .try_send(ShowRequest {
                event: Some(Event::Open(open)),
                asked: 0,
            })
            .unwrap();
        let laid = self.until("shell terminal ready", |l| {
            l.views.len() == 1 && view_key(&l.views[0]).is_some()
        });
        (laid.views[0].id, view_key(&laid.views[0]).unwrap())
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&Laid) -> bool) -> Laid {
        if let Some(laid) = &self.laid
            && done(laid)
        {
            return laid.clone();
        }
        let patience = Patience::begun();
        loop {
            let next = self
                .runtime
                .block_on(patience.awaited(what, self.heard.message()));
            let word = next.unwrap().expect("layout stream went on");
            if let Some(show_response::Event::Laid(laid)) = word.event {
                let matched = done(&laid);
                self.laid = Some(laid.clone());
                if matched {
                    return laid;
                }
            }
        }
    }

    fn close(self) {
        let Shown {
            runtime,
            asks,
            mut heard,
            ..
        } = self;
        drop(asks);
        let patience = Patience::begun();
        runtime.block_on(patience.awaited("show stream closes", async move {
            while matches!(heard.message().await, Ok(Some(_))) {}
        }));
    }
}

fn view_key(view: &show_response::View) -> Option<TerminalKey> {
    match &view.found {
        Some(Found::Key(key)) => Some(*key),
        _ => None,
    }
}

fn view_sleeping(view: &show_response::View) -> Option<Harness> {
    match &view.found {
        Some(Found::Sleeping(sleeping)) => Some(sleeping.harness()),
        _ => None,
    }
}

fn mux_key(key: TerminalKey) -> mux_api::TerminalKey {
    mux_api::TerminalKey {
        id: key.id,
        made_at: key.made_at,
    }
}

fn open_worktree(owned: &Owned, dir: &Path) -> u64 {
    let dir_str = fs::canonicalize(dir).unwrap().to_str().unwrap().to_owned();
    let add = Change::AddProject(AddProject {
        dir: dir_str,
        name: None,
    });
    let project_id = asked(&owned.host, add)
        .unwrap()
        .expect("expected project id");
    let host = owned.host.host();
    let Some(api::projects::Held::Kept(kept)) = host.projects.and_then(|p| p.held) else {
        panic!("no projects kept");
    };
    let project = kept.projects.iter().find(|p| p.id == project_id).unwrap();
    match project.holds.as_ref().unwrap() {
        api::project::Holds::Folder(wt)
        | api::project::Holds::Scratch(wt)
        | api::project::Holds::Visit(wt) => wt.id,
        api::project::Holds::Clone(_) => panic!("expected folder project"),
    }
}

pub fn list_resume(owned: &Owned, terminal_id: Option<u32>) -> ListResumeResponse {
    let folder = folder_in(owned.host.runtime.path()).unwrap();
    owned.block_on(async move {
        let mut daemon = luned::connect(&folder, PATIENT).await.unwrap();
        daemon
            .list_resume(ListResumeRequest {
                on: None,
                terminal_id,
            })
            .await
            .unwrap()
            .into_inner()
    })
}

fn reload_config(owned: &Owned, toml: &str) {
    let path = owned.host.home.path().join(".config/lune/config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, toml).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let folder = folder_in(owned.host.runtime.path()).unwrap();
    owned.block_on(async move {
        let mut daemon = luned::connect(&folder, PATIENT).await.unwrap();
        daemon
            .reload_resume(ReloadResumeRequest { on: None })
            .await
            .unwrap();
    });
}

fn run_in_shell(owned: &Owned, key: TerminalKey, line: &str) {
    let socket = owned.socket();
    let target = mux_key(key);
    let line = line.to_owned();
    owned.block_on(async move {
        let channel = tonic::transport::Endpoint::from_static("http://lune-mux")
            .connect_with_connector(tower::service_fn(move |_: tonic::transport::Uri| {
                let socket = socket.clone();
                async move {
                    let stream = tokio::net::UnixStream::connect(socket).await?;
                    std::io::Result::Ok(hyper_util::rt::TokioIo::new(stream))
                }
            }))
            .await
            .unwrap();
        let mut client = mux_api::mux_client::MuxClient::new(channel);
        let enter = mux_api::Key {
            press: mux_api::Press::Down.into(),
            modifiers: None,
            key: Some(mux_api::key::Key::Named(mux_api::Named::Enter.into())),
            text: String::new(),
        };
        let words = vec![
            mux_api::FromViewer {
                event: Some(mux_api::from_viewer::Event::Hello(
                    mux_api::Greeting::default(),
                )),
            },
            mux_api::FromViewer {
                event: Some(mux_api::from_viewer::Event::Showing(mux_api::Showing {
                    terminals: vec![target],
                })),
            },
            mux_api::FromViewer {
                event: Some(mux_api::from_viewer::Event::Typed(mux_api::Typed {
                    terminal: Some(target),
                    event: Some(mux_api::typed::Event::Paste(mux_api::Paste { text: line })),
                    seq: None,
                })),
            },
            mux_api::FromViewer {
                event: Some(mux_api::from_viewer::Event::Typed(mux_api::Typed {
                    terminal: Some(target),
                    event: Some(mux_api::typed::Event::Key(enter)),
                    seq: None,
                })),
            },
        ];
        let mut stream = client
            .show(tokio_stream::iter(words))
            .await
            .unwrap()
            .into_inner();
        while stream.message().await.unwrap().is_some() {}
    });
}

pub fn enable_esm(bin: &Path) {
    fs::write(bin.join("package.json"), r#"{"type":"module"}"#).unwrap();
}

pub fn installed_node() -> PathBuf {
    let path = std::env::var_os("PATH").expect("tests run with PATH");
    std::env::split_paths(&path)
        .map(|dir| dir.join("node"))
        .find(|candidate| candidate.is_file())
        .expect("node must be on PATH")
}

pub fn trusted_rule(record: &api::ResumeRecordInfo) -> Option<&str> {
    match &record.verdict {
        Some(api::resume_record_info::Verdict::TrustedRule(rule)) => Some(rule.as_str()),
        _ => None,
    }
}

pub fn is_saved(record: &api::ResumeRecordInfo) -> bool {
    matches!(
        record.persistence(),
        ResumePersistence::Saved | ResumePersistence::Tried
    )
}

fn mux_has_no_terminals(owned: &Owned) -> bool {
    let socket = owned.socket();
    owned.block_on(async move {
        let Ok(channel) = tonic::transport::Endpoint::from_static("http://lune-mux")
            .connect_with_connector(tower::service_fn(move |_: tonic::transport::Uri| {
                let socket = socket.clone();
                async move {
                    let stream = tokio::net::UnixStream::connect(socket).await?;
                    std::io::Result::Ok(hyper_util::rt::TokioIo::new(stream))
                }
            }))
            .await
        else {
            return true;
        };
        let mut client = mux_api::mux_client::MuxClient::new(channel);
        match client.list(mux_api::ListRequest {}).await {
            Ok(response) => response.into_inner().terminals.is_empty(),
            Err(_) => true,
        }
    })
}

pub fn sleeping_terminal_in_host(owned: &Owned, view_id: u64) -> Option<terminal::Sleeping> {
    let host = owned.host.host();
    let Some(api::projects::Held::Kept(kept)) = host.projects.and_then(|p| p.held) else {
        return None;
    };
    for project in kept.projects {
        let worktrees = match project.holds {
            Some(
                api::project::Holds::Folder(wt)
                | api::project::Holds::Scratch(wt)
                | api::project::Holds::Visit(wt),
            ) => vec![wt],
            Some(api::project::Holds::Clone(clone)) => clone.worktrees,
            None => Vec::new(),
        };
        for wt in worktrees {
            for term in wt.terminals {
                if term.id == view_id
                    && let Some(terminal::State::Sleeping(sleeping)) = term.state
                {
                    return Some(sleeping);
                }
            }
        }
    }
    None
}

pub fn claude_project_slug(dir: &Path) -> String {
    dir.to_str()
        .unwrap()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

#[test]
fn claude_auto_sleeps_when_out_of_view_and_wakes_with_resume_flags() {
    let owned = Owned::new();
    reload_config(&owned, "[sleep]\nafter_secs = 1\n");

    let work = owned.host.home.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let work_canon = fs::canonicalize(&work).unwrap();

    let first_pid = owned.host.home.path().join("first_pid");
    let resumed_args = owned.host.home.path().join("resumed_args");
    let allow_exit = owned.host.home.path().join("allow_exit");
    let sessions = owned.host.home.path().join(".claude/sessions");
    fs::create_dir_all(&sessions).unwrap();

    let node = installed_node();
    enable_esm(owned.host.bin());
    let fake_claude = owned.host.bin().join("claude");
    let claude_js = format!(
        "#!{node}\n\
         import fs from 'node:fs';\n\
         const args = process.argv.slice(2);\n\
         if (args[0] === '--resume') {{\n\
           fs.writeFileSync('{resumed}.tmp', args.join('\\0') + '\\0');\n\
           fs.renameSync('{resumed}.tmp', '{resumed}');\n\
           setInterval(() => {{\n\
             if (fs.existsSync('{allow_exit}')) process.exit(0);\n\
           }}, 25);\n\
         }} else {{\n\
           fs.writeFileSync('{pid}.tmp', String(process.pid));\n\
           fs.renameSync('{pid}.tmp', '{pid}');\n\
           process.stdout.write('ready\\n');\n\
           setInterval(() => {{}}, 1000);\n\
         }}\n",
        node = node.display(),
        resumed = resumed_args.display(),
        allow_exit = allow_exit.display(),
        pid = first_pid.display(),
    );
    fs::write(&fake_claude, claude_js).unwrap();
    fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755)).unwrap();

    let wt = open_worktree(&owned, &work);
    let mut shown = Shown::new(&owned.host, &owned.runtime, wt);
    let (view_id, key) = shown.open_shell();

    run_in_shell(&owned, key, "claude --continue --model opus --verbose");
    let claude_pid: u32 = eventually("fake claude starts", || fs::read_to_string(&first_pid).ok())
        .parse()
        .unwrap();
    let mut session_file = file_of_pid(CLAUDE_UUID, claude_pid, "idle");
    session_file["cwd"] = serde_json::json!(work_canon.to_str().unwrap());
    session_file["entrypoint"] = serde_json::json!("cli");
    fs::write(
        sessions.join(format!("{claude_pid}.json")),
        session_file.to_string(),
    )
    .unwrap();

    eventually("claude resume record saved", || {
        let listed = list_resume(&owned, Some(key.id));
        let rec = listed.terminals.first()?.records.first()?;
        (trusted_rule(rec) == Some("claude") && is_saved(rec)).then_some(())
    });

    eventually_showing("only the missing session keeps claude awake", || {
        let err = asked(&owned.host, Change::SleepView(SleepView { view: view_id }))
            .expect_err("0-turn claude without transcript cannot sleep");
        let why = err.message().to_owned();
        why.contains("saved session").then_some(()).ok_or(why)
    });

    let transcript_dir = owned
        .host
        .home
        .path()
        .join(".claude/projects")
        .join(claude_project_slug(&work_canon));
    fs::create_dir_all(&transcript_dir).unwrap();
    fs::write(
        transcript_dir.join(format!("{CLAUDE_UUID}.jsonl")),
        "{\"type\":\"user\"}\n",
    )
    .unwrap();

    shown.close();

    let sleeping = eventually("claude auto-sleeps when out of view", || {
        sleeping_terminal_in_host(&owned, view_id)
    });
    assert_eq!(sleeping.harness(), Harness::ClaudeCode);
    eventually("lune-mux stopped sleeping claude terminal", || {
        mux_has_no_terminals(&owned).then_some(())
    });

    let mut shown2 = Shown::new(&owned.host, &owned.runtime, wt);
    let laid2 = shown2.until("opening worktree wakes sleeping claude", |l| {
        l.views.len() == 1 && view_key(&l.views[0]).is_some()
    });
    let woken_key = view_key(&laid2.views[0]).unwrap();
    assert_ne!(woken_key, key);

    let got_args = eventually("claude resumes with kept flags", || {
        fs::read(&resumed_args).ok()
    });
    let expected: Vec<u8> = ["--resume", CLAUDE_UUID, "--model", "opus", "--verbose"]
        .iter()
        .flat_map(|s| s.as_bytes().iter().copied().chain(std::iter::once(0)))
        .collect();
    assert_eq!(got_args, expected);

    fs::write(&allow_exit, "").unwrap();
    let back = owned.host.home.path().join("back_at_shell");
    run_in_shell(
        &owned,
        woken_key,
        &format!("echo SHELL_ALIVE > '{}'", back.display()),
    );
    eventually("exiting woken claude returns to shell", || {
        fs::read_to_string(&back)
            .ok()
            .filter(|s| s.trim() == "SHELL_ALIVE")
    });
}

#[test]
fn pi_auto_sleeps_when_out_of_view_and_wakes_with_session_flags() {
    let owned = Owned::new();
    reload_config(&owned, "[sleep]\nafter_secs = 1\n");

    let pi_dir = owned.host.home.path().join(".pi/agent");
    fs::create_dir_all(&pi_dir).unwrap();
    let ext_path = pi_dir.join("extensions/lune.ts");
    eventually("luned installs pi extension", || {
        ext_path.is_file().then_some(())
    });

    let work = owned.host.home.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let work_canon = fs::canonicalize(&work).unwrap();
    let session_file = pi_dir.join("sessions/pi-sess-1.jsonl");
    fs::create_dir_all(session_file.parent().unwrap()).unwrap();
    fs::write(&session_file, "{}\n").unwrap();
    let resumed_args = owned.host.home.path().join("pi_resumed_args");

    let node = installed_node();
    enable_esm(owned.host.bin());
    let fake_pi = owned.host.bin().join("pi");
    let pi_js = format!(
        "#!{node}\n\
         import fs from 'node:fs';\n\
         import {{ pathToFileURL }} from 'node:url';\n\
         const args = process.argv.slice(2);\n\
         if (args[0] === '--session') {{\n\
           fs.writeFileSync('{resumed}.tmp', args.join('\\0'));\n\
           fs.renameSync('{resumed}.tmp', '{resumed}');\n\
         }}\n\
         const handlers = new Map();\n\
         const mod = await import(pathToFileURL('{ext}').href);\n\
         mod.default({{ on: (name, fn) => handlers.set(name, fn) }});\n\
         const ctx = {{\n\
           cwd: '{cwd}',\n\
           mode: 'tui',\n\
           isIdle: () => true,\n\
           sessionManager: {{\n\
             getSessionId: () => 'pi-sess-1',\n\
             getSessionFile: () => '{session_file}',\n\
           }},\n\
         }};\n\
         handlers.get('session_start')?.({{ reason: 'startup' }}, ctx);\n\
         handlers.get('agent_end')?.({{}}, ctx);\n\
         process.stdout.write('ready\\n');\n\
         setInterval(() => {{}}, 1000);\n",
        node = node.display(),
        resumed = resumed_args.display(),
        ext = ext_path.display(),
        cwd = work_canon.display(),
        session_file = session_file.display(),
    );
    fs::write(&fake_pi, pi_js).unwrap();
    fs::set_permissions(&fake_pi, fs::Permissions::from_mode(0o755)).unwrap();

    let wt = open_worktree(&owned, &work);
    let mut shown = Shown::new(&owned.host, &owned.runtime, wt);
    let (view_id, key) = shown.open_shell();

    run_in_shell(&owned, key, "pi --continue --model sonnet");

    eventually("pi resume record saved", || {
        let listed = list_resume(&owned, Some(key.id));
        let rec = listed.terminals.first()?.records.first()?;
        (trusted_rule(rec) == Some("pi") && is_saved(rec)).then_some(())
    });

    shown.close();

    let sleeping = eventually("pi auto-sleeps when out of view", || {
        sleeping_terminal_in_host(&owned, view_id)
    });
    assert_eq!(sleeping.harness(), Harness::Pi);
    eventually("lune-mux stopped sleeping pi terminal", || {
        mux_has_no_terminals(&owned).then_some(())
    });

    let mut shown2 = Shown::new(&owned.host, &owned.runtime, wt);
    shown2.until("opening worktree wakes sleeping pi", |l| {
        l.views.len() == 1 && view_key(&l.views[0]).is_some()
    });

    let got = eventually("pi resumes with session and kept flags", || {
        fs::read_to_string(&resumed_args).ok()
    });
    assert_eq!(got, "--session\0pi-sess-1\0--model\0sonnet");
}

#[test]
fn agy_auto_sleeps_when_out_of_view_and_wakes_with_resume_flags() {
    let owned = Owned::new();
    reload_config(&owned, "[sleep]\nafter_secs = 1\n");

    let agy_dir = owned.host.home.path().join(".gemini/antigravity-cli");
    fs::create_dir_all(&agy_dir).unwrap();
    let title_script = agy_dir.join("lune-title.sh");
    eventually("luned installs agy title hook", || {
        title_script.is_file().then_some(())
    });

    let work = owned.host.home.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let work_canon = fs::canonicalize(&work).unwrap();
    let resumed_args = owned.host.home.path().join("agy_resumed_args");

    let node = installed_node();
    enable_esm(owned.host.bin());
    let fake_agy = owned.host.bin().join("agy");
    let agy_js = format!(
        "#!{node}\n\
         import fs from 'node:fs';\n\
         import {{ execFileSync }} from 'node:child_process';\n\
         const args = process.argv.slice(2);\n\
         if (args[0] === '--resume') {{\n\
           fs.writeFileSync('{resumed}.tmp', args.join('\\0'));\n\
           fs.renameSync('{resumed}.tmp', '{resumed}');\n\
         }} else {{\n\
           const payload = JSON.stringify({{\n\
             cwd: '{cwd}',\n\
             conversation_id: '{conv}',\n\
             conversation_title: 'Sleep parity',\n\
             agent_state: 'idle',\n\
           }});\n\
           execFileSync('{hook}', [], {{ input: payload }});\n\
         }}\n\
         process.stdout.write('ready\\n');\n\
         setInterval(() => {{}}, 1000);\n",
        node = node.display(),
        resumed = resumed_args.display(),
        cwd = work_canon.display(),
        conv = AGY_UUID,
        hook = title_script.display(),
    );
    fs::write(&fake_agy, agy_js).unwrap();
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let wt = open_worktree(&owned, &work);
    let mut shown = Shown::new(&owned.host, &owned.runtime, wt);
    let (view_id, key) = shown.open_shell();

    run_in_shell(&owned, key, "agy --new-project --model gemini");

    eventually("agy resume record saved", || {
        let listed = list_resume(&owned, Some(key.id));
        let rec = listed.terminals.first()?.records.first()?;
        (trusted_rule(rec) == Some("agy") && is_saved(rec)).then_some(())
    });

    shown.close();

    let sleeping = eventually("agy auto-sleeps when out of view", || {
        sleeping_terminal_in_host(&owned, view_id)
    });
    assert_eq!(sleeping.harness(), Harness::Antigravity);
    assert_eq!(sleeping.topic.as_deref(), Some("Sleep parity"));
    eventually("lune-mux stopped sleeping agy terminal", || {
        mux_has_no_terminals(&owned).then_some(())
    });

    let mut shown2 = Shown::new(&owned.host, &owned.runtime, wt);
    shown2.until("opening worktree wakes sleeping agy", |l| {
        l.views.len() == 1 && view_key(&l.views[0]).is_some()
    });

    let got = eventually("agy resumes with conversation id and kept flags", || {
        fs::read_to_string(&resumed_args).ok()
    });
    assert_eq!(got, format!("--resume\0{AGY_UUID}\0--model\0gemini"));
}

fn install_codex(owned: &Owned) -> PathBuf {
    let locks = owned.host.home.path().join(".codex/thread-writer-locks");
    fs::create_dir_all(&locks).unwrap();
    let lock = locks.join(format!("{CODEX_UUID}.lock"));

    let resumed_args = owned.host.home.path().join("codex_resumed_args");

    let node = installed_node();
    enable_esm(owned.host.bin());
    let fake_codex = owned.host.bin().join("codex");
    let codex_js = format!(
        "#!{node}\n\
         import fs from 'node:fs';\n\
         const args = process.argv.slice(2);\n\
         if (args.includes('resume')) {{\n\
           fs.writeFileSync('{resumed}.tmp', args.join('\\0'));\n\
           fs.renameSync('{resumed}.tmp', '{resumed}');\n\
         }} else {{\n\
           const fd = fs.openSync('{lock}', 'w');\n\
           process.stdout.write('\\x1b]7501;state=idle:app=codex\\x1b\\\\');\n\
           globalThis.__lockFd = fd;\n\
         }}\n\
         setInterval(() => {{}}, 1000);\n",
        node = node.display(),
        resumed = resumed_args.display(),
        lock = lock.display(),
    );
    fs::write(&fake_codex, codex_js).unwrap();
    fs::set_permissions(&fake_codex, fs::Permissions::from_mode(0o755)).unwrap();

    resumed_args
}

fn wait_for_codex_resume(owned: &Owned, key: TerminalKey) {
    eventually("codex resume record saved", || {
        let listed = list_resume(owned, Some(key.id));
        let rec = listed.terminals.first()?.records.first()?;
        (trusted_rule(rec) == Some("codex") && is_saved(rec)).then_some(())
    });
}

#[derive(Clone, Copy)]
enum CloseFrom {
    FoldedWorktree,
    SidebarView,
    Pane,
}

fn close_sleeping_worktree(from: CloseFrom) {
    let owned = Owned::new();
    let resumed_args = install_codex(&owned);
    let dir = work_in(&owned, "work");
    let mut window = Window::open(&owned.host, &dir, &[]);
    window.seated("work/main");
    let work = eventually("first terminal opens", || shown(&owned, &dir.path));
    let [terminal] = work.terminals.as_slice() else {
        panic!("the worktree starts with a single terminal");
    };
    let key = key_of(terminal).expect("the first terminal is live");
    window.send("codex --model o3\r");
    wait_for_codex_resume(&owned, key);
    let sidebar = matches!(from, CloseFrom::FoldedWorktree | CloseFrom::SidebarView);
    if sidebar {
        window.send(NORMAL);
        window.spot_of(&mode("NORMAL"));
    }
    eventually_showing("the agent is put to sleep", || {
        let view = terminal.id;
        asked(&owned.host, Change::SleepView(SleepView { view }))
    });
    window.spot_of("sleeping (codex)");
    eventually("the agent is asleep", || {
        mux_has_no_terminals(&owned).then_some(())
    });

    if sidebar {
        eventually_or_stalled(
            "the sleeping Codex row appears in the sidebar",
            || {
                window.screen().iter().find_map(|line| {
                    let row = in_sidebar(line);
                    (row.contains('☾') && row.contains("codex")).then_some(())
                })
            },
            || window.screen().join("\n"),
        );
    }
    window.send(match from {
        CloseFrom::FoldedWorktree => "Ghdd",
        CloseFrom::SidebarView => "Gdd",
        CloseFrom::Pane => "dd",
    });
    eventually_or_stalled(
        "the sleeping worktree closes",
        || {
            let projects = projects_of(&owned);
            let project = projects.first()?;
            (project.worktrees()?.is_empty() && window.shows(UNSHOWN)).then_some(())
        },
        || window.screen().join("\n"),
    );
    assert!(
        !resumed_args.try_exists().unwrap(),
        "closing must not wake the agent"
    );
}

#[test]
fn d_d_closes_a_folded_worktree_with_a_sleeping_agent() {
    close_sleeping_worktree(CloseFrom::FoldedWorktree);
}

#[test]
fn d_d_closes_a_worktree_from_its_only_sleeping_view() {
    close_sleeping_worktree(CloseFrom::SidebarView);
}

#[test]
fn d_d_closes_the_focused_sleeping_pane() {
    close_sleeping_worktree(CloseFrom::Pane);
}

#[test]
fn codex_auto_sleeps_when_out_of_view_and_wakes_with_resume_flags() {
    let owned = Owned::new();
    reload_config(&owned, "[sleep]\nafter_secs = 1\n");

    let work = owned.host.home.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let resumed_args = install_codex(&owned);

    let wt = open_worktree(&owned, &work);
    let mut shown = Shown::new(&owned.host, &owned.runtime, wt);
    let (view_id, key) = shown.open_shell();

    run_in_shell(&owned, key, "codex --last --model o3 --full-auto");

    wait_for_codex_resume(&owned, key);

    shown.close();

    let sleeping = eventually("codex auto-sleeps when out of view", || {
        sleeping_terminal_in_host(&owned, view_id)
    });
    assert_eq!(sleeping.harness(), Harness::Codex);
    eventually("lune-mux stopped sleeping codex terminal", || {
        mux_has_no_terminals(&owned).then_some(())
    });

    let mut shown2 = Shown::new(&owned.host, &owned.runtime, wt);
    shown2.until("opening worktree wakes sleeping codex", |l| {
        l.views.len() == 1 && view_key(&l.views[0]).is_some()
    });

    let got = eventually("codex resumes with thread id and kept flags", || {
        fs::read_to_string(&resumed_args).ok()
    });
    assert_eq!(
        got,
        format!(
            "-c=projects={{{}={{trust_level=\"trusted\"}}}}\0resume\0{CODEX_UUID}\0--model\0o3\0--full-auto",
            serde_json::to_string(fs::canonicalize(&work).unwrap().to_str().unwrap()).unwrap()
        )
    );
}

#[test]
fn manual_sleep_persists_across_daemon_restart_and_wakes_on_command() {
    let mut owned = Owned::new();
    let work = owned.host.home.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let work_canon = fs::canonicalize(&work).unwrap();

    let first_pid = owned.host.home.path().join("first_pid");
    let resumed_args = owned.host.home.path().join("resumed_args");
    let sessions = owned.host.home.path().join(".claude/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let transcript_dir = owned
        .host
        .home
        .path()
        .join(".claude/projects")
        .join(claude_project_slug(&work_canon));
    fs::create_dir_all(&transcript_dir).unwrap();
    fs::write(
        transcript_dir.join(format!("{CLAUDE_UUID}.jsonl")),
        "{\"type\":\"user\"}\n",
    )
    .unwrap();

    let node = installed_node();
    enable_esm(owned.host.bin());
    let fake_claude = owned.host.bin().join("claude");
    let claude_js = format!(
        "#!{node}\n\
         import fs from 'node:fs';\n\
         const args = process.argv.slice(2);\n\
         if (args[0] === '--resume') {{\n\
           fs.writeFileSync('{resumed}.tmp', args.join('\\0'));\n\
           fs.renameSync('{resumed}.tmp', '{resumed}');\n\
         }} else {{\n\
           fs.writeFileSync('{pid}.tmp', String(process.pid));\n\
           fs.renameSync('{pid}.tmp', '{pid}');\n\
         }}\n\
         process.stdout.write('ready\\n');\n\
         setInterval(() => {{}}, 1000);\n",
        node = node.display(),
        resumed = resumed_args.display(),
        pid = first_pid.display(),
    );
    fs::write(&fake_claude, claude_js).unwrap();
    fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755)).unwrap();

    let wt = open_worktree(&owned, &work);
    let mut shown = Shown::new(&owned.host, &owned.runtime, wt);
    let (view_id, key) = shown.open_shell();

    run_in_shell(&owned, key, "claude --model opus");
    let claude_pid: u32 = eventually("fake claude starts", || fs::read_to_string(&first_pid).ok())
        .parse()
        .unwrap();
    let mut session_file = file_of_pid(CLAUDE_UUID, claude_pid, "idle");
    session_file["cwd"] = serde_json::json!(work_canon.to_str().unwrap());
    session_file["entrypoint"] = serde_json::json!("cli");
    fs::write(
        sessions.join(format!("{claude_pid}.json")),
        session_file.to_string(),
    )
    .unwrap();

    eventually("claude resume record saved", || {
        let listed = list_resume(&owned, Some(key.id));
        let rec = listed.terminals.first()?.records.first()?;
        (trusted_rule(rec) == Some("claude") && is_saved(rec)).then_some(())
    });

    eventually_showing("the agent is put to sleep", || {
        asked(&owned.host, Change::SleepView(SleepView { view: view_id }))
    });

    let laid = shown.until("shown stream reports sleeping view", |l| {
        l.views.len() == 1 && view_sleeping(&l.views[0]) == Some(Harness::ClaudeCode)
    });
    assert_eq!(laid.views[0].id, view_id);
    eventually("lune-mux stopped manually slept terminal", || {
        mux_has_no_terminals(&owned).then_some(())
    });

    shown.close();
    owned.stop_daemon();
    owned.start_daemon();

    let sleeping = eventually("sleeping state persists across daemon restart", || {
        sleeping_terminal_in_host(&owned, view_id)
    });
    assert_eq!(sleeping.harness(), Harness::ClaudeCode);
    assert!(
        mux_has_no_terminals(&owned),
        "daemon restart must not wake sleeping terminals"
    );
    assert!(
        !resumed_args.exists(),
        "sleeping agent must not resume before waking"
    );

    asked(&owned.host, Change::WakeView(WakeView { view: view_id })).unwrap();
    let stale = asked(
        &owned.host,
        Change::CloseView(CloseView {
            terminal: None,
            view: Some(view_id),
        }),
    )
    .unwrap_err();
    assert_eq!(stale.code(), tonic::Code::InvalidArgument, "{stale:?}");
    let got = eventually("manual wake runs resume command", || {
        fs::read_to_string(&resumed_args).ok()
    });
    assert_eq!(got, format!("--resume\0{CLAUDE_UUID}\0--model\0opus"));
}
