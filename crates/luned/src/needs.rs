use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::api;
use crate::core;
use crate::journal::{self, Kind, Noted};
use crate::sayings::ToSay;
use crate::state;

pub const NAME: &str = "needs.json";

pub use lune_protocol::needs::{MAIN, OPEN_MAX, TEXT_MAX};

const _: () = assert!(TEXT_MAX == journal::TEXT_MAX);

const VERSION: u32 = 1;

const BYTES_MAX: usize = 1024 * 1024;

const _: () = assert!(OPEN_MAX > 0);
const _: () = assert!(OPEN_MAX * (3 * TEXT_MAX + 256) * 2 < BYTES_MAX);
const _: () = assert!(2 * TEXT_MAX + 32 < crate::sayings::BYTES_MAX);

static HELD: Mutex<()> = Mutex::new(());

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Need {
    pub id: u32,
    pub project: String,
    pub what: String,
    pub action: String,
    pub since_millis: u64,
}

impl Need {
    #[must_use]
    pub fn since(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(self.since_millis)
    }

    #[must_use]
    pub fn to_api(&self) -> api::Need {
        api::Need {
            id: self.id,
            project: self.project.clone(),
            what: self.what.clone(),
            action: self.action.clone(),
            since: Some(prost_types::Timestamp::from(self.since())),
        }
    }

    #[must_use]
    pub fn noted(&self, kind: Kind) -> Noted {
        Noted::of(kind)
            .project(&self.project)
            .need(self.id)
            .detail(&self.what)
            .action(&self.action)
    }

    #[must_use]
    pub fn said(&self) -> String {
        let said = format!("{} needs you: {}", self.project, self.what);
        assert!(said.len() <= 2 * TEXT_MAX + 32);
        said
    }

    fn cause(&self) -> (String, String) {
        (self.project.clone(), cause(&self.what))
    }
}

fn cause(what: &str) -> String {
    let words: Vec<String> = what.split_whitespace().map(str::to_lowercase).collect();
    words.join(" ")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    project: String,
    what: String,
    action: String,
}

impl Asked {
    pub fn of(project: &str, what: &str, action: &str) -> Result<Asked, String> {
        let text = |field: &str, said: &str| -> Result<String, String> {
            let kept: String = said
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .filter(|character| !character.is_control())
                .collect();
            if kept.is_empty() {
                return Err(format!("{field} is blank"));
            }
            if kept.len() > TEXT_MAX {
                return Err(format!(
                    "{field} is {} bytes, over the {TEXT_MAX} a need keeps",
                    kept.len()
                ));
            }
            Ok(kept)
        };
        Ok(Asked {
            project: text("the project", project)?,
            what: text("what is needed", what)?,
            action: text("the action", action)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opened {
    New(Need),
    Already(Need),
}

impl Opened {
    #[must_use]
    pub fn need(&self) -> &Need {
        match self {
            Opened::New(need) | Opened::Already(need) => need,
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    version: u32,
    last: u32,
    open: Vec<Need>,
}

impl Kept {
    fn checked(self, path: &Path) -> Result<Kept, String> {
        let at = path.display();
        if self.version != VERSION {
            return Err(format!(
                "{at} has version {}, and this luned reads {VERSION}",
                self.version
            ));
        }
        if self.open.len() > OPEN_MAX {
            return Err(format!("{at} holds more than {OPEN_MAX} needs"));
        }
        for (index, need) in self.open.iter().enumerate() {
            if need.id == 0 || need.id > self.last {
                return Err(format!("{at}: need {} is past the last id", need.id));
            }
            let again = self.open[..index].iter().any(|other| other.id == need.id);
            if again {
                return Err(format!("{at}: need {} is kept twice", need.id));
            }
            let asked = Asked::of(&need.project, &need.what, &need.action)
                .map_err(|why| format!("{at}: need {}: {why}", need.id))?;
            let kept = Asked {
                project: need.project.clone(),
                what: need.what.clone(),
                action: need.action.clone(),
            };
            if asked != kept {
                return Err(format!(
                    "{at}: need {} holds text lune never keeps",
                    need.id
                ));
            }
        }
        Ok(self)
    }
}

pub fn path() -> Result<PathBuf, String> {
    state::path(NAME).map_err(|unset| format!("needs are kept nowhere: {unset}"))
}

pub fn open_ones() -> Result<Vec<Need>, String> {
    let path = path()?;
    let _held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(read(&path)?.open)
}

pub fn open(
    asked: &Asked,
    at: SystemTime,
    told: impl FnOnce(&Opened, &[Need]),
) -> Result<Opened, String> {
    let path = path()?;
    let _held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    let (opened, open) = open_at(&path, asked, at)?;
    told(&opened, &open);
    Ok(opened)
}

pub fn open_and_notify(
    core: &SyncSender<core::Command>,
    asked: &Asked,
    at: SystemTime,
) -> Result<Opened, String> {
    open(asked, at, |opened, open| {
        let said = match opened {
            Opened::New(need) => {
                journal::note(need.noted(Kind::NeedsYou));
                let utterance = api::Utterance { text: need.said() };
                let said = ToSay::parse(api::say::Does::InTurn(utterance));
                Some(said.expect("a need's line is never blank or too long to say"))
            }
            Opened::Already(_) => None,
        };
        let needs = open.iter().map(Need::to_api).collect();
        let _ = core.send(core::Command::Needs { needs, said, at });
    })
}

pub fn done(id: u32, told: impl FnOnce(&Need, &[Need])) -> Result<Need, String> {
    let path = path()?;
    let _held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    let (need, open) = done_at(&path, id)?;
    told(&need, &open);
    Ok(need)
}

fn open_at(path: &Path, asked: &Asked, at: SystemTime) -> Result<(Opened, Vec<Need>), String> {
    let mut kept = read(path)?;
    let wanted = (asked.project.clone(), cause(&asked.what));
    if let Some(need) = kept.open.iter().find(|need| need.cause() == wanted) {
        return Ok((Opened::Already(need.clone()), kept.open));
    }
    if kept.open.len() >= OPEN_MAX {
        return Err(format!(
            "{OPEN_MAX} needs are open already: clear one with `lune needs --done <id>`"
        ));
    }
    let id = kept
        .last
        .checked_add(1)
        .ok_or_else(|| format!("{} has used every id", path.display()))?;
    let since_millis = at.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    });
    let need = Need {
        id,
        project: asked.project.clone(),
        what: asked.what.clone(),
        action: asked.action.clone(),
        since_millis,
    };
    kept.last = id;
    kept.open.push(need.clone());
    assert!(kept.open.len() <= OPEN_MAX);
    write(path, &kept)?;
    Ok((Opened::New(need), kept.open))
}

fn done_at(path: &Path, id: u32) -> Result<(Need, Vec<Need>), String> {
    let mut kept = read(path)?;
    let Some(at) = kept.open.iter().position(|need| need.id == id) else {
        return Err(format!("no need {id} is open: `lune needs` lists them"));
    };
    let need = kept.open.remove(at);
    write(path, &kept)?;
    Ok((need, kept.open))
}

fn read(path: &Path) -> Result<Kept, String> {
    let at = path.display();
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(Kept {
                version: VERSION,
                ..Kept::default()
            });
        }
        Err(error) => return Err(format!("{at}: {error}")),
    };
    let meta = file.metadata().map_err(|error| format!("{at}: {error}"))?;
    if !meta.is_file() {
        return Err(format!("{at} is not a regular file"));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!("{at} is open to other users"));
    }
    let limit = u64::try_from(BYTES_MAX).expect("BYTES_MAX fits u64") + 1;
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{at}: {error}"))?;
    if bytes.len() > BYTES_MAX {
        return Err(format!("{at} is over {BYTES_MAX} bytes"));
    }
    let kept: Kept = serde_json::from_slice(&bytes).map_err(|error| format!("{at}: {error}"))?;
    kept.checked(path)
}

fn write(path: &Path, kept: &Kept) -> Result<(), String> {
    assert_eq!(kept.version, VERSION);
    assert!(kept.open.len() <= OPEN_MAX);
    let bytes = serde_json::to_vec_pretty(kept).map_err(|error| error.to_string())?;
    assert!(bytes.len() <= BYTES_MAX);
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no folder", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".{NAME}.{}.{seq}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|error| format!("{}: {error}", temp.display()))?;
    if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&temp);
        return Err(format!("{}: {error}", temp.display()));
    }
    drop(file);
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("{} -> {}: {error}", temp.display(), path.display())
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::{Duration, UNIX_EPOCH};

    use super::{Asked, NAME, OPEN_MAX, Opened, done_at, open_at, read};

    fn asked(project: &str, what: &str) -> Asked {
        Asked::of(project, what, "run gh auth refresh -s workflow").unwrap()
    }

    #[test]
    fn a_need_is_opened_once_per_cause_and_kept_across_reads() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let at = UNIX_EPOCH + Duration::from_secs(100);
        let (first, open) = open_at(&path, &asked("elo", "gh's token lacks a scope"), at).unwrap();
        let Opened::New(need) = first else {
            panic!("{first:?}")
        };
        assert_eq!(need.id, 1);
        assert_eq!(open, std::slice::from_ref(&need));
        let later = at + Duration::from_secs(600);
        let again = asked("elo", "  GH's token   lacks a scope ");
        let (second, open) = open_at(&path, &again, later).unwrap();
        assert_eq!(second, Opened::Already(need.clone()));
        assert_eq!(open.len(), 1);
        let (elsewhere, open) =
            open_at(&path, &asked("lune", "gh's token lacks a scope"), later).unwrap();
        assert_eq!(elsewhere.need().id, 2);
        assert_eq!(open.len(), 2);
        assert_eq!(read(&path).unwrap().open, open);
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_need_done_is_closed_and_its_id_is_not_given_again() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let at = UNIX_EPOCH;
        let (opened, _) = open_at(&path, &asked("elo", "a login"), at).unwrap();
        let (done, open) = done_at(&path, opened.need().id).unwrap();
        assert_eq!(&done, opened.need());
        assert_eq!(open, []);
        assert!(
            done_at(&path, done.id)
                .unwrap_err()
                .contains("no need 1 is open")
        );
        let (reopened, _) = open_at(&path, &asked("elo", "a login"), at).unwrap();
        assert_eq!(
            reopened.need().id,
            2,
            "a cause cleared and met again is new"
        );
    }

    #[test]
    fn needs_are_bounded() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        for count in 0..OPEN_MAX {
            open_at(&path, &asked("elo", &format!("need {count}")), UNIX_EPOCH).unwrap();
        }
        let past = open_at(&path, &asked("elo", "one more"), UNIX_EPOCH).unwrap_err();
        assert!(past.contains("lune needs --done"), "{past}");
        let long = "x".repeat(super::TEXT_MAX + 1);
        assert!(Asked::of("elo", &long, "do it").is_err());
        assert!(Asked::of("elo", " \n ", "do it").is_err());
        assert!(Asked::of("elo", "a login", "").is_err());
    }

    #[test]
    fn a_kept_file_that_does_not_hold_together_is_refused_and_left_alone() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(NAME);
        let broken = "{\"version\":1,\"last\":1,\"open\":[{\"id\":2,\"project\":\"p\",\
                      \"what\":\"w\",\"action\":\"a\",\"since_millis\":0}]}";
        fs::write(&path, broken).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let refused = open_at(&path, &asked("elo", "a login"), UNIX_EPOCH).unwrap_err();
        assert!(refused.contains("past the last id"), "{refused}");
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
        fs::write(&path, "{\"version\":2,\"last\":0,\"open\":[]}").unwrap();
        assert!(read(&path).unwrap_err().contains("version 2"));
        let blank = "{\"version\":1,\"last\":1,\"open\":[{\"id\":1,\"project\":\"p\",\
                     \"what\":\" \",\"action\":\"a\",\"since_millis\":0}]}";
        fs::write(&path, blank).unwrap();
        assert!(read(&path).unwrap_err().contains("blank"));
        let tabbed = "{\"version\":1,\"last\":1,\"open\":[{\"id\":1,\"project\":\"p\",\
                      \"what\":\"a\\tlogin\",\"action\":\"a\",\"since_millis\":0}]}";
        fs::write(&path, tabbed).unwrap();
        assert!(read(&path).unwrap_err().contains("never keeps"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(&path).unwrap_err().contains("other users"));
    }
}
