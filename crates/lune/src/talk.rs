use std::io::{self, Read as _};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::SystemTime;

use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Dir, Opens, ProjectId, ViewId, WorktreeId};
use lune_domain::rows;
use lune_protocol::telemetry::UsedPermille;
use luned::asks::CommandHarness;
use luned::changes::Unchanged;
use luned::log;
use luned::sayings::BYTES_MAX;
#[cfg(test)]
use luned::talk::{AWAY, BRIEF, SKILL, Session, Starts, pi_transcript_in, resolved, transcript_in};
pub use luned::talk::{Asked, FOLDER, Folder, dir, folder, harness_for, transcript_for};
use serde::Deserialize;

use crate::aloud;
use crate::machines::Machine;
use crate::sidebar::Reorder;
use crate::worktrees::{self, Landed, Landing};

pub const FULL: UsedPermille = UsedPermille::try_new(700).expect("700 permille is a share");

#[cfg(test)]
const LAST_TALK: &str = "last-talk";

const ANSWERED_BYTES_MAX: u64 = 4 * 1024 * 1024;

const HEARD_CHARS_PER_SEC: usize = 15;

const HEARD_SECS_MAX: usize = 55;

pub const HEARD_BYTES_MAX: usize = HEARD_CHARS_PER_SEC * HEARD_SECS_MAX;

pub const HEARD: &str = "\
Talk speaks this answer aloud, and the user hears it rather than reads it. \
Answer for listening, as the lune-talk skill says under \"When heard\": the most \
important thing first, one item per sentence, no tables, lists of links or ids, \
things named the way they sound, and at most one question, at the end.";

const _: () = assert!(ANSWERED_BYTES_MAX as usize > BYTES_MAX);
const _: () = assert!(HEARD_BYTES_MAX <= BYTES_MAX);
const _: () = assert!(HEARD_BYTES_MAX > 2 * aloud::REST_ON_SCREEN.len());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub worktree: WorktreeId,
    pub closing: Vec<TerminalKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Shown { worktree: WorktreeId, view: ViewId },
    Opens(Option<Held>),
}

#[must_use]
pub fn found(projects: &[rows::Project], at: &Dir, asked: Asked) -> Found {
    let project = projects.iter().find(|project| project.dir() == at);
    let Some(worktree) = project.and_then(|project| project.worktrees().first()) else {
        return Found::Opens(None);
    };
    let live = |terminal: &&rows::Terminal| match terminal.found() {
        rows::Found::Running { .. } | rows::Found::Sleeping { .. } | rows::Found::Looking => true,
        rows::Found::Ended { .. } | rows::Found::Unlisted(_) | rows::Found::Lost => false,
    };
    let shown = worktree.terminals().find(live).map(rows::Terminal::id);
    if let (Asked::Open, Some(view)) = (asked, shown) {
        return Found::Shown {
            worktree: worktree.id(),
            view,
        };
    }
    let closing = worktree.terminals().filter(|terminal| match asked {
        Asked::Fresh => true,
        Asked::Open => !live(terminal),
    });
    Found::Opens(Some(Held {
        worktree: worktree.id(),
        closing: closing.filter_map(rows::Terminal::key).collect(),
    }))
}

pub fn opened(
    luned: &Path,
    at: &Dir,
    asked: Asked,
    held: Option<&Held>,
    harness: CommandHarness,
    now: SystemTime,
) -> Result<Landing, String> {
    let folder = Folder::at(PathBuf::from(at.as_str()));
    let failed = |error: io::Error| format!("Talk's folder {at}: {error}");
    folder.prepare().map_err(failed)?;
    let opening = folder
        .opening(asked, now, |session| transcript_for(harness, session))
        .map_err(failed)?;
    let opens = Opens::Command(opening.argv(harness));
    let Some(held) = held else {
        let landed = worktrees::joined_as(luned, at, FOLDER, &opens)?;
        if let Landed::Made(_) = landed
            && let Err(why) = listed_first(luned, at)
        {
            log::say(&format!("talk: {why}"));
        }
        return Ok(Landing::Worktree(landed));
    };
    worktrees::opened_in_tab(luned, held.worktree, opens)?;
    for closing in &held.closing {
        worktrees::closed_view(luned, &Machine::Local, *closing).map_err(|unchanged| {
            let why = match unchanged {
                Unchanged::Refused(why) | Unchanged::InDoubt(why) => why,
            };
            format!("Talk's session is open, and an older view of Talk may still be: {why}")
        })?;
    }
    Ok(Landing::Worktree(Landed::Found(held.worktree)))
}

fn listed_first(luned: &Path, at: &Dir) -> Result<(), String> {
    let projects = worktrees::kept(luned)?;
    let seen: Vec<ProjectId> = projects.iter().map(rows::Project::id).collect();
    let talk = projects.iter().find(|project| project.dir() == at);
    let talk = talk.ok_or_else(|| format!("luned keeps no project at {at}"))?;
    let Some(wanted) = first(&seen, talk.id()) else {
        return Ok(());
    };
    let order = Reorder::Projects { seen, wanted };
    let reordered = worktrees::reordered(luned, &Machine::Local, &order);
    reordered
        .map(drop)
        .map_err(|unchanged| unchanged.said("Talk is not listed first", "Talk may be listed first"))
}

fn first(order: &[ProjectId], talk: ProjectId) -> Option<Vec<ProjectId>> {
    let at = order.iter().position(|id| *id == talk)?;
    if at == 0 {
        return None;
    }
    let mut wanted = Vec::with_capacity(order.len());
    wanted.push(talk);
    wanted.extend(order.iter().copied().filter(|id| *id != talk));
    assert_eq!(wanted.len(), order.len(), "a reorder keeps every project");
    Some(wanted)
}

#[derive(clap::Subcommand)]
pub enum Action {
    #[command(about = "List or edit Talk's overnight ship queue on this machine")]
    Queue {
        #[command(subcommand)]
        change: Option<QueueChange>,
    },
}

#[derive(clap::Subcommand)]
pub enum QueueChange {
    #[command(about = "Ship these GitHub issue numbers tonight, subject to quota and disk limits")]
    Add {
        #[arg(
            long,
            value_name = "WORKTREE",
            help = "Absolute path of the repository's main worktree (defaults to the current repository's)"
        )]
        repo: Option<String>,
        #[arg(required = true, value_name = "NUMBER")]
        issues: Vec<NonZeroU32>,
    },
    #[command(about = "Remove orders by issue URL or number without stopping any flow")]
    Remove {
        #[arg(required = true, value_name = "ISSUE")]
        issues: Vec<String>,
    },
    #[command(about = "Clear every order that needs you from the overnight queue")]
    Prune,
}

impl Action {
    pub fn run(&self, path: &Path) -> ExitCode {
        use luned::talk::queue;
        let Self::Queue { change } = self;
        let result = match change {
            None => queue::list(),
            Some(QueueChange::Add { repo, issues }) => {
                match luned::tasks::shared().block_on(crate::daemon::running(path)) {
                    Ok(_daemon) => queue::add(repo.as_deref(), issues),
                    Err(why) => Err(why.to_string()),
                }
            }
            Some(QueueChange::Remove { issues }) => queue::remove(issues),
            Some(QueueChange::Prune) => queue::prune(),
        };
        match result {
            Ok(lines) => {
                println!("{lines}");
                ExitCode::SUCCESS
            }
            Err(why) => {
                eprintln!("lune: talk queue: {why}");
                ExitCode::FAILURE
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    Last,
    Briefed,
    Opened(Asked),
    Asked,
    Answered,
}

pub fn run(said: Said, path: &Path) -> ExitCode {
    let went = match said {
        Said::Asked => return asked(),
        Said::Answered => return answered(path),
        Said::Last | Said::Briefed => Ok(true),
        Said::Opened(asked) => cli_opened(asked, path),
    };
    let went = match went {
        Ok(went) => went,
        Err(why) => {
            eprintln!("lune: talk: {why}");
            return ExitCode::FAILURE;
        }
    };
    match lines(said == Said::Briefed) {
        Ok(lines) => println!("{lines}"),
        Err(why) => {
            eprintln!("lune: talk: {why}");
            return ExitCode::FAILURE;
        }
    }
    if went {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(crate::start::UNFINISHED)
    }
}

#[derive(Debug, Deserialize)]
struct Stopped {
    last_assistant_message: Option<String>,
}

fn answered(path: &Path) -> ExitCode {
    let spoken = folder().and_then(|root| {
        let folder = Folder::at(root);
        let failed = |error: io::Error| format!("{}: {error}", folder.root().display());
        if !folder.speaks().map_err(failed)? {
            return Ok(None);
        }
        let mut read = Vec::new();
        let stdin = io::stdin().take(ANSWERED_BYTES_MAX).read_to_end(&mut read);
        stdin.map_err(|error| format!("the Stop hook's JSON does not read: {error}"))?;
        let stopped: Stopped = serde_json::from_slice(&read)
            .map_err(|error| format!("the Stop hook's JSON does not parse: {error}"))?;
        let answer = stopped.last_assistant_message.ok_or_else(|| {
            "the Stop hook's JSON holds no last_assistant_message: claude may be too old".to_owned()
        })?;
        Ok(Some(spoken(&answer)))
    });
    match spoken {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(spoken)) if spoken.is_empty() => ExitCode::SUCCESS,
        Ok(Some(spoken)) => crate::commands::say(Some(&spoken), false, false, path),
        Err(why) => {
            eprintln!("lune: talk: {why}");
            ExitCode::FAILURE
        }
    }
}

#[must_use]
pub fn spoken(answer: &str) -> String {
    aloud::heard_first(answer, HEARD_BYTES_MAX)
}

#[must_use]
pub fn hint(speaks: bool) -> Option<String> {
    if !speaks {
        return None;
    }
    let told = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit",
            "additionalContext": HEARD,
        }
    });
    Some(told.to_string())
}

fn asked() -> ExitCode {
    let speaks = folder().and_then(|root| {
        let folder = Folder::at(root);
        let speaks = folder.speaks();
        speaks.map_err(|error| format!("{}: {error}", folder.root().display()))
    });
    match speaks {
        Ok(speaks) => {
            if let Some(hint) = hint(speaks) {
                println!("{hint}");
            }
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("lune: talk: {why}");
            ExitCode::FAILURE
        }
    }
}

fn cli_opened(asked: Asked, path: &Path) -> Result<bool, String> {
    let at = dir()?;
    let projects = worktrees::kept(path)?;
    let worktree = match found(&projects, &at, asked) {
        Found::Shown { worktree, .. } => worktree,
        Found::Opens(held) => {
            let defaults = luned::agent_defaults::load();
            for warning in &defaults.warnings {
                eprintln!("lune: config.toml: {warning}");
            }
            let harness = harness_for(defaults.prompt_runner)?;
            let opened = opened(path, &at, asked, held.as_ref(), harness, SystemTime::now())?;
            let Landing::Worktree(landed) = opened else {
                return Err(format!(
                    "luned made a project of {at}, and opened no Talk in it"
                ));
            };
            landed.worktree()
        }
    };
    Ok(crate::start::went(path, worktree))
}

fn lines(briefed: bool) -> Result<String, String> {
    let folder = Folder::at(folder()?);
    let failed = |error: io::Error| format!("{}: {error}", folder.root().display());
    let last = if briefed {
        folder.briefed(SystemTime::now()).map_err(failed)?
    } else {
        folder
            .last_talk()
            .map_err(failed)?
            .map_or_else(|| "never".to_owned(), log::utc)
    };
    let session = folder.session().map_err(failed)?;
    let session = session.map_or_else(|| "none yet".to_owned(), |it| it.to_string());
    let said = |yes: bool| if yes { "yes" } else { "no" };
    let speaks = said(folder.speaks().map_err(failed)?);
    let interrupts = said(
        folder
            .interrupts(crate::voiced::ECHO_CANCELLATION)
            .map_err(failed)?,
    );
    Ok(format!(
        "last talk: {last}\nsession: {session}\nspeaks answers: {speaks}\ninterrupt reading: \
         {interrupts}\nfolder: {}",
        folder.root().display()
    ))
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::fs;
    use std::time::Duration;

    use super::*;

    fn scratch() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn a_session_is_a_lowercase_v4_uuid() {
        let drawn = Session::of_bytes([0xab; 16]);
        assert_eq!(drawn.as_str(), "abababab-abab-4bab-abab-abababababab");
        assert!(Session::parse("abababab-abab-4bab-abab-abababababab").is_some());
        for bad in [
            "",
            "abababab-abab-4bab-abab-ababababab",
            "ABABABAB-abab-4bab-abab-abababababab",
            "abababab_abab-4bab-abab-abababababab",
            "--resume-abab-4bab-abab-abababababab",
        ] {
            assert_eq!(Session::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn talk_resumes_the_kept_session_while_its_transcript_is_there() {
        let root = scratch();
        let folder = Folder::at(root.path().to_owned());
        let now = SystemTime::now();
        folder.briefed(now).unwrap();
        let first = folder.opening(Asked::Open, now, |_| None).unwrap();
        let Starts::Fresh {
            session,
            before: None,
        } = &first.starts
        else {
            panic!("a first Talk starts a session: {first:?}");
        };
        assert_eq!(folder.session().unwrap().as_ref(), Some(session));
        let there = |_: &Session| Some(PathBuf::from("/t.jsonl"));
        let again = folder.opening(Asked::Open, now, there).unwrap();
        assert_eq!(again.starts, Starts::Resumed(session.clone()));
        assert_eq!(
            again.argv(CommandHarness::ClaudeCode).words(),
            ["claude", "--resume", session.as_str()]
        );
        assert_eq!(
            again.argv(CommandHarness::Pi).words(),
            ["pi", "--session", session.as_str()]
        );
        let later = folder.opening(Asked::Open, now, there).unwrap();
        assert_eq!(
            later.starts, again.starts,
            "every open resumes the one session"
        );
    }

    #[test]
    fn a_fresh_talk_draws_a_session_and_is_seeded_with_the_last_one() {
        let root = scratch();
        let folder = Folder::at(root.path().to_owned());
        let now = SystemTime::now();
        folder.briefed(now).unwrap();
        let first = folder.opening(Asked::Open, now, |_| None).unwrap();
        let Starts::Fresh { session: old, .. } = first.starts else {
            panic!("a first Talk starts a session");
        };
        let path = PathBuf::from("/claude/projects/talk/old.jsonl");
        let fresh = folder
            .opening(Asked::Fresh, now, |_| Some(path.clone()))
            .unwrap();
        let Starts::Fresh {
            session,
            before: Some(seed),
        } = &fresh.starts
        else {
            panic!("a fresh Talk after one is seeded: {fresh:?}");
        };
        assert_ne!(*session, old);
        assert_eq!(seed.session, old);
        assert_eq!(folder.session().unwrap().as_ref(), Some(session));
        let words = fresh.argv(CommandHarness::ClaudeCode);
        let words = words.words();
        assert_eq!(&words[..3], ["claude", "--session-id", session.as_str()]);
        assert_eq!(words[3], "--");
        assert!(
            words[4].contains("/claude/projects/talk/old.jsonl"),
            "{words:?}"
        );
        assert!(
            !words[4].contains(BRIEF),
            "no brief an hour after the last: {words:?}"
        );
        let pi_words = fresh.argv(CommandHarness::Pi);
        let pi_words = pi_words.words();
        assert_eq!(&pi_words[..3], ["pi", "--session-id", session.as_str()]);
        assert_eq!(pi_words[3], "--");
        assert!(
            pi_words[4].contains("/claude/projects/talk/old.jsonl"),
            "{pi_words:?}"
        );
    }

    #[test]
    fn talk_opened_four_hours_after_the_last_brief_asks_for_one() {
        let root = scratch();
        let folder = Folder::at(root.path().to_owned());
        let now = SystemTime::now();
        let never = folder.opening(Asked::Open, now, |_| None).unwrap();
        assert!(never.brief, "a Talk never briefed briefs");
        assert_eq!(
            never
                .argv(CommandHarness::ClaudeCode)
                .words()
                .last()
                .map(String::as_str),
            Some(BRIEF)
        );
        let there = |_: &Session| Some(PathBuf::from("/t.jsonl"));
        folder
            .briefed(now - AWAY + Duration::from_secs(60))
            .unwrap();
        assert!(!folder.opening(Asked::Open, now, there).unwrap().brief);
        folder.briefed(now - AWAY).unwrap();
        let away = folder.opening(Asked::Open, now, there).unwrap();
        assert!(away.brief);
        let words = away.argv(CommandHarness::ClaudeCode);
        assert_eq!(&words.words()[3..], ["--", BRIEF]);
        let pi_words = away.argv(CommandHarness::Pi);
        assert_eq!(&pi_words.words()[3..], ["--", BRIEF]);
    }

    #[test]
    fn the_folder_holds_the_skills_settings_and_memory_and_keeps_a_stamp() {
        let root = scratch();
        let folder = Folder::at(root.path().join("Talk"));
        folder.prepare().unwrap();
        folder.prepare().unwrap();
        let read = |path: &str| fs::read_to_string(folder.root().join(path)).unwrap();
        assert_eq!(read(".claude/skills/lune-talk/SKILL.md"), SKILL);
        assert_eq!(read(".claude/skills/lune/SKILL.md"), luned::asks::SKILL);
        let settings: serde_json::Value =
            serde_json::from_str(&read(".claude/settings.json")).unwrap();
        assert!(settings["permissions"]["allow"].is_array());
        assert_eq!(
            settings["hooks"]["Stop"][0]["hooks"][0]["command"], "lune talk --answered",
            "every finished answer goes to lune, which reads it where Talk speaks"
        );
        assert_eq!(
            settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
            "lune talk --asked || true",
            "every turn asks lune whether its answer will be heard, and a lune too old to know \
             --asked, whose usage error exits 2, does not block the prompt"
        );
        assert!(read("CLAUDE.md").contains("lune-talk"));
        assert_eq!(read(".pi/skills/lune-talk/SKILL.md"), SKILL);
        assert_eq!(read(".pi/skills/lune/SKILL.md"), luned::asks::SKILL);
        assert!(read("AGENTS.md").contains("lune-talk"));
        assert!(SKILL.starts_with("---\nname: lune-talk\n"));
        assert_eq!(folder.last_talk().unwrap(), None);
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_000_000);
        let stamp = folder.briefed(at).unwrap();
        assert_eq!(folder.last_talk().unwrap(), Some(at));
        assert_eq!(read(LAST_TALK).trim(), stamp);
    }

    #[test]
    fn talk_speaks_its_answers_once_told_to_and_keeps_it() {
        let root = scratch();
        let folder = Folder::at(root.path().join("Talk"));
        assert!(!folder.speaks().unwrap(), "a new Talk is quiet");
        assert!(folder.speak_otherwise().unwrap());
        assert!(Folder::at(root.path().join("Talk")).speaks().unwrap());
        folder.prepare().unwrap();
        assert!(folder.speaks().unwrap(), "opening Talk keeps the choice");
        assert!(!folder.speak_otherwise().unwrap());
        assert!(!folder.speaks().unwrap());
        folder.speak(false).unwrap();
        assert!(!folder.speaks().unwrap());
    }

    #[test]
    fn the_agent_is_told_to_answer_for_listening_only_where_talk_speaks() {
        assert_eq!(hint(false), None, "a quiet Talk's turns are unchanged");
        let told: serde_json::Value = serde_json::from_str(&hint(true).unwrap()).unwrap();
        let output = &told["hookSpecificOutput"];
        assert_eq!(output["hookEventName"], "UserPromptSubmit");
        assert_eq!(output["additionalContext"], HEARD);
        assert!(
            SKILL.contains("## When heard"),
            "the hint points at a part of the skill that is there"
        );
    }

    #[test]
    fn a_long_night_s_brief_is_heard_in_under_a_minute() {
        let mut brief = String::from("## Done\n77 pull requests merged across 4 repositories.\n");
        for number in 1100..1177 {
            writeln!(
                brief,
                "- [#{number}](https://github.com/o/lune/pull/{number}) makes the sidebar \
                 show one more thing the user asked for, merged as f3ba9a55."
            )
            .unwrap();
        }
        brief.push_str("\n## Needs you\n");
        for project in ["elo", "lune", "site"] {
            writeln!(
                brief,
                "- **{project}** is paused: run `gh auth refresh -s workflow`, then say resume."
            )
            .unwrap();
        }
        brief.push_str("\n## Next\n- Start #1176 on agy.\n");
        let said = spoken(&brief);
        assert!(said.len() <= HEARD_BYTES_MAX, "{said}");
        let secs = said.chars().count() / HEARD_CHARS_PER_SEC;
        assert!(secs < 60, "{secs}s aloud: {said}");
        assert!(said.starts_with("Done. 77 pull requests merged"), "{said}");
        assert!(said.ends_with(aloud::REST_ON_SCREEN), "{said}");
        let quick = "## Done\nNothing merged.\n## Needs you\nNothing.\n";
        assert_eq!(spoken(quick), "Done. Nothing merged. Needs you. Nothing.");
    }

    #[test]
    fn interrupt_reading_defaults_to_echo_cancellation_and_keeps_explicit_choice() {
        let root = scratch();
        let folder = Folder::at(root.path().join("Talk"));
        assert!(folder.interrupts(true).unwrap());
        assert!(!folder.interrupts(false).unwrap());

        assert!(!folder.interrupt_otherwise(true).unwrap());
        assert!(!folder.interrupts(true).unwrap());
        assert!(!folder.interrupts(false).unwrap());

        assert!(folder.interrupt_otherwise(true).unwrap());
        assert!(folder.interrupts(true).unwrap());
        assert!(folder.interrupts(false).unwrap());

        folder.prepare().unwrap();
        assert!(folder.interrupts(false).unwrap());
    }

    #[test]
    fn talk_is_moved_first_in_the_order_luned_keeps() {
        let id = |id: u64| ProjectId::of(id).unwrap();
        let (a, b, talk) = (id(1), id(2), id(3));
        assert_eq!(first(&[a, b, talk], talk), Some(vec![talk, a, b]));
        assert_eq!(first(&[a, talk, b], talk), Some(vec![talk, a, b]));
        assert_eq!(first(&[talk, a, b], talk), None, "Talk first stays put");
        assert_eq!(first(&[a, b], talk), None, "no Talk kept, no move");
    }

    #[test]
    fn the_talk_folder_is_named_as_luned_names_it_through_a_linked_state_folder() {
        let root = scratch();
        let real = root.path().canonicalize().unwrap().join("real");
        fs::create_dir_all(real.join("lune")).unwrap();
        let linked = root.path().join("linked");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        let talk = linked.join("lune").join(FOLDER);
        assert_eq!(resolved(&talk), real.join("lune").join(FOLDER));
        fs::create_dir_all(&talk).unwrap();
        assert_eq!(resolved(&talk), real.join("lune").join(FOLDER));
        assert_eq!(resolved(&real), real, "a real folder is its own name");
    }

    #[test]
    fn a_transcript_is_found_in_any_project_of_claude() {
        let root = scratch();
        let projects = root.path().join("projects");
        let session = Session::of_bytes([7; 16]);
        assert_eq!(transcript_in(&projects, &session), None);
        fs::create_dir_all(projects.join("-elsewhere")).unwrap();
        fs::create_dir_all(projects.join("-state-lune-Talk")).unwrap();
        let path = projects
            .join("-state-lune-Talk")
            .join(format!("{session}.jsonl"));
        assert_eq!(transcript_in(&projects, &session), None);
        fs::write(&path, "{}\n").unwrap();
        assert_eq!(transcript_in(&projects, &session), Some(path));

        let pi_sessions = root.path().join("sessions");
        assert_eq!(pi_transcript_in(&pi_sessions, &session), None);
        fs::create_dir_all(pi_sessions.join("--state-lune-Talk--")).unwrap();
        let pi_path = pi_sessions
            .join("--state-lune-Talk--")
            .join(format!("20261220_{session}.jsonl"));
        fs::write(&pi_path, "{}\n").unwrap();
        assert_eq!(pi_transcript_in(&pi_sessions, &session), Some(pi_path));
    }
}
