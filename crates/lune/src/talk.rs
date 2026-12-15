use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use lune_domain::mux::TerminalKey;
use lune_domain::projects::{Argv, Dir, Opens, ProjectId, ViewId, WorktreeId};
use lune_domain::rows;
use lune_protocol::telemetry::{UsedPermille, parse_rfc3339_utc};
use luned::changes::Unchanged;
use luned::sayings::BYTES_MAX;
use luned::{log, state};
use serde::Deserialize;

use crate::aloud;
use crate::machines::Machine;
use crate::sidebar::Reorder;
use crate::worktrees::{self, Landed, Landing};

pub const FOLDER: &str = "Talk";

pub const AWAY: Duration = Duration::from_hours(4);

pub const FULL: UsedPermille = UsedPermille::try_new(700).expect("700 permille is a share");

pub const SKILL: &str = include_str!("../../../skills/lune-talk/SKILL.md");

pub const BRIEF: &str = "brief me";

const SESSION: &str = "session";

const LAST_TALK: &str = "last-talk";

const SPEAKS: &str = "speaks";

const HANDS_FREE: &str = "hands-free";

const INTERRUPTS: &str = "interrupt";

const ANSWERED_BYTES_MAX: u64 = 4 * 1024 * 1024;

const HEARD_CHARS_PER_SEC: usize = 15;

const HEARD_SECS_MAX: usize = 55;

pub const HEARD_BYTES_MAX: usize = HEARD_CHARS_PER_SEC * HEARD_SECS_MAX;

pub const HEARD: &str = "\
Talk speaks this answer aloud, and the user hears it rather than reads it. \
Answer for listening, as the lune-talk skill says under \"When heard\": the most \
important thing first, one item per sentence, no tables, lists of links or ids, \
things named the way they sound, and at most one question, at the end.";

const KEPT_BYTES_MAX: u64 = 128;

const PROJECTS_LOOKED_MAX: usize = 4096;

const UUID_BYTES: usize = 36;

const DIGITS: &[u8; 16] = b"0123456789abcdef";

const MEMORY: &str = "\
# Talk

This is lune's Talk: one lasting conversation with the user about the work lune
runs for them. lune made this folder and keeps it: it holds no project.

Follow the lune-talk skill on every turn, and the lune skill for the `lune`
commands. When the user's first words are \"brief me\", give the brief as the
lune-talk skill says.
";

const SETTINGS: &str = r#"{
  "permissions": {
    "allow": [
      "Bash(lune talk)",
      "Bash(lune talk --briefed)",
      "Bash(lune journal:*)",
      "Bash(lune needs)",
      "Bash(lune needs --json)",
      "Bash(lune flow list:*)",
      "Bash(lune flow status:*)",
      "Bash(lune agents:*)",
      "Bash(gh pr list:*)",
      "Bash(gh pr view:*)",
      "Bash(gh pr checks:*)",
      "Bash(gh search prs:*)",
      "Bash(gh search issues:*)",
      "Bash(gh issue view:*)",
      "Bash(gh issue list:*)",
      "Bash(timeout 60 agy usage:*)",
      "Bash(agy usage:*)",
      "Bash(df:*)"
    ]
  },
  "hooks": {
    "UserPromptSubmit": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "lune talk --asked || true"
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "lune talk --answered"
          }
        ]
      }
    ]
  }
}
"#;

const _: () = assert!(AWAY.as_secs() > 0);
const _: () = assert!(KEPT_BYTES_MAX as usize > UUID_BYTES);
const _: () = assert!(PROJECTS_LOOKED_MAX > 0);
const _: () = assert!(ANSWERED_BYTES_MAX as usize > BYTES_MAX);
const _: () = assert!(HEARD_BYTES_MAX <= BYTES_MAX);
const _: () = assert!(HEARD_BYTES_MAX > 2 * aloud::REST_ON_SCREEN.len());
const _: () = assert!(SKILL.len() > "---\nname: lune-talk\n".len());

fn marked(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn mark(root: &Path, name: &str, marked: bool) -> io::Result<()> {
    let path = root.join(name);
    if marked {
        fs::create_dir_all(root)?;
        return fs::write(path, "");
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn folder() -> Result<PathBuf, String> {
    let folder =
        state::path(FOLDER).map_err(|unset| format!("lune has no Talk folder: {unset}"))?;
    Ok(resolved(&folder))
}

fn resolved(folder: &Path) -> PathBuf {
    assert!(folder.is_absolute(), "lune's state folder is absolute");
    for there in folder.ancestors() {
        let Ok(real) = fs::canonicalize(there) else {
            continue;
        };
        let below = folder
            .strip_prefix(there)
            .expect("an ancestor of a path begins it");
        if below.as_os_str().is_empty() {
            return real;
        }
        return real.join(below);
    }
    folder.to_owned()
}

pub fn dir() -> Result<Dir, String> {
    let folder = folder()?;
    let utf8 = folder
        .to_str()
        .ok_or_else(|| format!("the Talk folder {} is not UTF-8", folder.display()))?;
    Dir::parse(utf8)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session(String);

impl Session {
    #[must_use]
    pub fn parse(text: &str) -> Option<Session> {
        let bytes = text.as_bytes();
        if bytes.len() != UUID_BYTES {
            return None;
        }
        let dashed = |at: usize| matches!(at, 8 | 13 | 18 | 23);
        let fits = bytes.iter().enumerate().all(|(at, byte)| {
            if dashed(at) {
                *byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)
            }
        });
        fits.then(|| Session(text.to_owned()))
    }

    #[must_use]
    pub fn of_bytes(mut bytes: [u8; 16]) -> Session {
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let hex: String = bytes
            .iter()
            .flat_map(|byte| {
                [
                    DIGITS[usize::from(byte >> 4)],
                    DIGITS[usize::from(byte & 0x0f)],
                ]
            })
            .map(char::from)
            .collect();
        let text = format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        );
        let session = Session::parse(&text).expect("a v4 uuid spelled in hex parses");
        assert_eq!(session.0.len(), UUID_BYTES);
        session
    }

    fn drawn() -> io::Result<Session> {
        let mut bytes = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(Session::of_bytes(bytes))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Open,
    Fresh,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Starts {
    Resumed(Session),
    Fresh {
        session: Session,
        before: Option<Seed>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seed {
    pub session: Session,
    pub transcript: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opening {
    pub starts: Starts,
    pub brief: bool,
}

impl Opening {
    #[must_use]
    pub fn argv(&self) -> Argv {
        let mut words = vec!["claude".to_owned()];
        match &self.starts {
            Starts::Resumed(session) => {
                words.extend(["--resume".to_owned(), session.to_string()]);
            }
            Starts::Fresh { session, .. } => {
                words.extend(["--session-id".to_owned(), session.to_string()]);
            }
        }
        if let Some(prompt) = self.prompt() {
            words.extend(["--".to_owned(), prompt]);
        }
        Argv::parse(words).expect("Talk's claude command is a command line")
    }

    fn prompt(&self) -> Option<String> {
        let seed = match &self.starts {
            Starts::Fresh {
                before: Some(seed), ..
            } => Some(format!(
                "Talk starts afresh. The last session's transcript is {}: read its last \
                 400 lines, and say in a few lines what was still open there.",
                seed.transcript.display()
            )),
            Starts::Fresh { before: None, .. } | Starts::Resumed(_) => None,
        };
        match (seed, self.brief) {
            (None, false) => None,
            (None, true) => Some(BRIEF.to_owned()),
            (Some(seed), false) => Some(seed),
            (Some(seed), true) => Some(format!("{seed} Then {BRIEF}.")),
        }
    }
}

pub struct Folder {
    root: PathBuf,
}

impl Folder {
    #[must_use]
    pub fn at(root: PathBuf) -> Folder {
        Folder { root }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn prepare(&self) -> io::Result<()> {
        let skills = self.root.join(".claude").join("skills");
        written(&skills.join("lune-talk").join("SKILL.md"), SKILL)?;
        written(&skills.join("lune").join("SKILL.md"), luned::asks::SKILL)?;
        written(&self.root.join(".claude").join("settings.json"), SETTINGS)?;
        written(&self.root.join("CLAUDE.md"), MEMORY)?;
        Ok(())
    }

    pub fn session(&self) -> io::Result<Option<Session>> {
        Ok(kept(&self.root.join(SESSION))?.and_then(|text| Session::parse(&text)))
    }

    pub fn last_talk(&self) -> io::Result<Option<SystemTime>> {
        Ok(kept(&self.root.join(LAST_TALK))?.and_then(|text| parse_rfc3339_utc(&text)))
    }

    pub fn briefed(&self, at: SystemTime) -> io::Result<String> {
        let stamp = log::utc(at);
        fs::create_dir_all(&self.root)?;
        fs::write(self.root.join(LAST_TALK), format!("{stamp}\n"))?;
        Ok(stamp)
    }

    pub fn speaks(&self) -> io::Result<bool> {
        marked(&self.root.join(SPEAKS))
    }

    pub fn speak(&self, speaks: bool) -> io::Result<()> {
        mark(&self.root, SPEAKS, speaks)
    }

    pub fn speak_otherwise(&self) -> io::Result<bool> {
        let speaks = !self.speaks()?;
        self.speak(speaks)?;
        Ok(speaks)
    }

    pub fn hands_free(&self) -> io::Result<bool> {
        marked(&self.root.join(HANDS_FREE))
    }

    pub fn free_hands(&self, free: bool) -> io::Result<()> {
        if free {
            self.speak(true)?;
        }
        mark(&self.root, HANDS_FREE, free)?;
        assert!(
            !free || self.speaks()?,
            "hands-free Talk speaks its answers"
        );
        Ok(())
    }

    pub fn free_hands_otherwise(&self) -> io::Result<bool> {
        let free = !self.hands_free()?;
        self.free_hands(free)?;
        Ok(free)
    }

    pub fn interrupts(&self, default: bool) -> io::Result<bool> {
        match kept(&self.root.join(INTERRUPTS))?.as_deref() {
            Some("yes") => Ok(true),
            Some("no") => Ok(false),
            _ => Ok(default),
        }
    }

    pub fn set_interrupts(&self, interrupts: bool) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let value = if interrupts { "yes\n" } else { "no\n" };
        fs::write(self.root.join(INTERRUPTS), value)
    }

    pub fn interrupt_otherwise(&self, default: bool) -> io::Result<bool> {
        let interrupts = !self.interrupts(default)?;
        self.set_interrupts(interrupts)?;
        Ok(interrupts)
    }

    pub fn away(&self, now: SystemTime) -> io::Result<bool> {
        let last = self.last_talk()?;
        Ok(last.is_none_or(|at| now.duration_since(at).is_ok_and(|away| away >= AWAY)))
    }

    pub fn opening(
        &self,
        asked: Asked,
        now: SystemTime,
        transcript: impl Fn(&Session) -> Option<PathBuf>,
    ) -> io::Result<Opening> {
        let brief = self.away(now)?;
        let kept = self.session()?;
        if asked == Asked::Open
            && let Some(session) = kept.as_ref().filter(|it| transcript(it).is_some())
        {
            return Ok(Opening {
                starts: Starts::Resumed(session.clone()),
                brief,
            });
        }
        let before = match asked {
            Asked::Fresh => kept.and_then(|session| {
                let transcript = transcript(&session)?;
                Some(Seed {
                    session,
                    transcript,
                })
            }),
            Asked::Open => None,
        };
        let session = Session::drawn()?;
        fs::create_dir_all(&self.root)?;
        fs::write(self.root.join(SESSION), format!("{session}\n"))?;
        Ok(Opening {
            starts: Starts::Fresh { session, before },
            brief,
        })
    }
}

fn written(path: &Path, text: &str) -> io::Result<()> {
    match fs::read_to_string(path) {
        Ok(there) if there == text => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)
}

fn kept(path: &Path) -> io::Result<Option<String>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut text = String::new();
    file.take(KEPT_BYTES_MAX).read_to_string(&mut text)?;
    Ok(Some(text.trim().to_owned()))
}

#[must_use]
pub fn transcript(session: &Session) -> Option<PathBuf> {
    let claude = luned::claude_folder()?;
    transcript_in(&claude.as_path().join("projects"), session)
}

fn transcript_in(projects: &Path, session: &Session) -> Option<PathBuf> {
    let file = format!("{session}.jsonl");
    let entries = fs::read_dir(projects).ok()?;
    entries
        .take(PROJECTS_LOOKED_MAX)
        .filter_map(Result::ok)
        .map(|entry| entry.path().join(&file))
        .find(|path| path.is_file())
}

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
    let project = projects.iter().find(|project| project.dir == *at);
    let Some(worktree) = project.and_then(|project| project.worktrees().first()) else {
        return Found::Opens(None);
    };
    let live = |terminal: &&rows::Terminal| match terminal.found {
        rows::Found::Running { .. } | rows::Found::Sleeping { .. } | rows::Found::Looking => true,
        rows::Found::Ended { .. } | rows::Found::Unlisted(_) | rows::Found::Lost => false,
    };
    let shown = worktree.terminals().find(live).map(|terminal| terminal.id);
    if let (Asked::Open, Some(view)) = (asked, shown) {
        return Found::Shown {
            worktree: worktree.id,
            view,
        };
    }
    let closing = worktree.terminals().filter(|terminal| match asked {
        Asked::Fresh => true,
        Asked::Open => !live(terminal),
    });
    Found::Opens(Some(Held {
        worktree: worktree.id,
        closing: closing.filter_map(rows::Terminal::key).collect(),
    }))
}

pub fn opened(
    luned: &Path,
    at: &Dir,
    asked: Asked,
    held: Option<&Held>,
    now: SystemTime,
) -> Result<Landing, String> {
    let folder = Folder::at(PathBuf::from(at.as_str()));
    let failed = |error: io::Error| format!("Talk's folder {at}: {error}");
    folder.prepare().map_err(failed)?;
    let opening = folder.opening(asked, now, transcript).map_err(failed)?;
    let opens = Opens::Command(opening.argv());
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
    let seen: Vec<ProjectId> = projects.iter().map(|project| project.id).collect();
    let talk = projects.iter().find(|project| project.dir == *at);
    let talk = talk.ok_or_else(|| format!("luned keeps no project at {at}"))?;
    let Some(wanted) = first(&seen, talk.id) else {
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
            let opened = opened(path, &at, asked, held.as_ref(), SystemTime::now())?;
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
    let hands_free = said(folder.hands_free().map_err(failed)?);
    let interrupts = said(
        folder
            .interrupts(crate::voiced::ECHO_CANCELLATION)
            .map_err(failed)?,
    );
    Ok(format!(
        "last talk: {last}\nsession: {session}\nspeaks answers: {speaks}\nhands-free: \
         {hands_free}\ninterrupt reading: {interrupts}\nfolder: {}",
        folder.root().display()
    ))
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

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
            again.argv().words(),
            ["claude", "--resume", session.as_str()]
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
        let words = fresh.argv();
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
    }

    #[test]
    fn talk_opened_four_hours_after_the_last_brief_asks_for_one() {
        let root = scratch();
        let folder = Folder::at(root.path().to_owned());
        let now = SystemTime::now();
        let never = folder.opening(Asked::Open, now, |_| None).unwrap();
        assert!(never.brief, "a Talk never briefed briefs");
        assert_eq!(never.argv().words().last().map(String::as_str), Some(BRIEF));
        let there = |_: &Session| Some(PathBuf::from("/t.jsonl"));
        folder
            .briefed(now - AWAY + Duration::from_secs(60))
            .unwrap();
        assert!(!folder.opening(Asked::Open, now, there).unwrap().brief);
        folder.briefed(now - AWAY).unwrap();
        let away = folder.opening(Asked::Open, now, there).unwrap();
        assert!(away.brief);
        let words = away.argv();
        assert_eq!(&words.words()[3..], ["--", BRIEF]);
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
    fn hands_free_talk_speaks_and_keeps_both_choices() {
        let root = scratch();
        let folder = Folder::at(root.path().join("Talk"));
        assert!(!folder.hands_free().unwrap(), "a new Talk waits on keys");
        assert!(folder.free_hands_otherwise().unwrap());
        let again = Folder::at(root.path().join("Talk"));
        assert!(again.hands_free().unwrap());
        assert!(again.speaks().unwrap(), "hands-free turns on Speak answers");
        folder.prepare().unwrap();
        assert!(
            folder.hands_free().unwrap(),
            "opening Talk keeps the choice"
        );
        assert!(!folder.free_hands_otherwise().unwrap());
        assert!(!folder.hands_free().unwrap());
        assert!(
            folder.speaks().unwrap(),
            "turning it off leaves Speak answers be"
        );
        folder.free_hands(false).unwrap();
        assert!(!folder.hands_free().unwrap());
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
    }
}
