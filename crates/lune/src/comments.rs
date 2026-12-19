use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use lune_diff::patch::FilePath;
use lune_diff::viewer::{
    CommentAnchor, CommentBuffer, CommentSide, ExcerptText, LOCAL_COMMENTS_MAX, LineRange,
};
use lune_domain::projects::WorktreeId;
use luned::{Destination, log};
use serde::{Deserialize, Serialize};

use crate::machines::Machine;
use crate::state;

const FILE: &str = "comments.json";
const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Default)]
pub struct Kept {
    file: Option<Result<PathBuf, state::Unset>>,
    save_failed: bool,
}

#[derive(Serialize, Deserialize)]
struct SavedComments {
    version: u32,
    worktrees: Vec<SavedWorktreeComments>,
}

#[derive(Serialize, Deserialize)]
struct SavedWorktreeComments {
    machine: Option<String>,
    worktree: u64,
    comments: Vec<SavedComment>,
}

#[derive(Serialize, Deserialize)]
struct SavedComment {
    path: String,
    start_line: u32,
    end_line: u32,
    side: SavedSide,
    snippet: String,
    body: String,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SavedSide {
    Left,
    Right,
}

impl From<CommentSide> for SavedSide {
    fn from(side: CommentSide) -> Self {
        match side {
            CommentSide::Left => Self::Left,
            CommentSide::Right => Self::Right,
        }
    }
}

impl From<SavedSide> for CommentSide {
    fn from(side: SavedSide) -> Self {
        match side {
            SavedSide::Left => Self::Left,
            SavedSide::Right => Self::Right,
        }
    }
}

impl Kept {
    #[must_use]
    pub fn unpersisted() -> Self {
        Self {
            file: None,
            save_failed: false,
        }
    }

    #[must_use]
    pub const fn save_failed(&self) -> bool {
        self.save_failed
    }

    pub fn of_state(
        state_folder: &state::Folder,
        max_worktrees: usize,
    ) -> (
        Self,
        HashMap<(Machine, WorktreeId), CommentBuffer>,
        Option<String>,
    ) {
        match state_folder.path(FILE) {
            Ok(file) => Self::within(file, max_worktrees),
            Err(unset) => (
                Self {
                    file: Some(Err(unset)),
                    save_failed: false,
                },
                HashMap::new(),
                None,
            ),
        }
    }

    fn within(
        file: PathBuf,
        max_worktrees: usize,
    ) -> (
        Self,
        HashMap<(Machine, WorktreeId), CommentBuffer>,
        Option<String>,
    ) {
        let loaded = match fs::read_to_string(&file) {
            Ok(text) => parse_saved(&text, max_worktrees),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(HashMap::new()),
            Err(error) => Err(error.to_string()),
        };
        let (comments, warning) = match loaded {
            Ok(comments) => (comments, None),
            Err(why) => {
                let message = format!("{}: {why}", file.display());
                log::say(&format!("saved comments ignored: {message}"));
                (HashMap::new(), Some(message))
            }
        };
        (
            Self {
                file: Some(Ok(file)),
                save_failed: false,
            },
            comments,
            warning,
        )
    }

    pub fn save<'a>(
        &mut self,
        worktrees: impl IntoIterator<Item = (&'a (Machine, WorktreeId), &'a CommentBuffer)>,
    ) -> Result<(), String> {
        let Some(target) = &self.file else {
            self.save_failed = false;
            return Ok(());
        };
        let file = match target.as_ref() {
            Ok(file) => file,
            Err(unset) => {
                self.save_failed = true;
                return Err(unset.to_string());
            }
        };
        let mut entries: Vec<SavedWorktreeComments> = worktrees
            .into_iter()
            .filter(|(_, buffer)| !buffer.is_empty())
            .map(|((machine, worktree), buffer)| SavedWorktreeComments {
                machine: machine.destination().map(ToString::to_string),
                worktree: worktree.get(),
                comments: buffer
                    .comments()
                    .iter()
                    .map(|comment| SavedComment {
                        path: comment.anchor().path().as_str().to_owned(),
                        start_line: comment.anchor().lines().start(),
                        end_line: comment.anchor().lines().end(),
                        side: SavedSide::from(comment.anchor().side()),
                        snippet: comment.anchor().snippet().as_str().to_owned(),
                        body: comment.body().to_owned(),
                    })
                    .collect(),
            })
            .collect();
        entries.sort_by(|left, right| {
            left.machine
                .cmp(&right.machine)
                .then_with(|| left.worktree.cmp(&right.worktree))
        });
        let payload = SavedComments {
            version: FORMAT_VERSION,
            worktrees: entries,
        };
        let encoded = match serde_json::to_string_pretty(&payload) {
            Ok(encoded) => encoded,
            Err(error) => {
                self.save_failed = true;
                return Err(format!("{}: {error}", file.display()));
            }
        };
        let folder = file.parent().expect("a file of the state folder is in it");
        let unfinished = folder.join(format!("{FILE}.{}", state::unfinished()));
        let written = fs::create_dir_all(folder)
            .and_then(|()| fs::write(&unfinished, encoded))
            .and_then(|()| fs::rename(&unfinished, file));
        if let Err(error) = written {
            let _ = fs::remove_file(&unfinished);
            self.save_failed = true;
            return Err(format!("{}: {error}", file.display()));
        }
        self.save_failed = false;
        Ok(())
    }
}

fn parse_saved(
    text: &str,
    max_worktrees: usize,
) -> Result<HashMap<(Machine, WorktreeId), CommentBuffer>, String> {
    let saved: SavedComments = serde_json::from_str(text).map_err(|error| error.to_string())?;
    if saved.version != FORMAT_VERSION {
        return Err(format!("unsupported version {}", saved.version));
    }
    if saved.worktrees.len() > max_worktrees {
        return Err(format!(
            "too many worktrees: {} exceeds {max_worktrees}",
            saved.worktrees.len()
        ));
    }
    let mut restored = HashMap::new();
    for entry in saved.worktrees {
        if entry.comments.len() > LOCAL_COMMENTS_MAX {
            return Err(format!(
                "too many comments in worktree {}: {}",
                entry.worktree,
                entry.comments.len()
            ));
        }
        let machine = match entry.machine {
            None => Machine::Local,
            Some(raw) => {
                let destination = raw
                    .parse::<Destination>()
                    .map_err(|error| format!("invalid machine {raw:?}: {error}"))?;
                Machine::Remote(destination)
            }
        };
        let worktree = WorktreeId::of(entry.worktree)
            .ok_or_else(|| format!("invalid worktree id {}", entry.worktree))?;
        let mut buffer = CommentBuffer::new();
        for item in entry.comments {
            let path = FilePath::parse(&item.path)
                .ok_or_else(|| format!("invalid comment path {:?}", item.path))?;
            let lines = LineRange::new(item.start_line, item.end_line).ok_or_else(|| {
                format!("invalid line range {}-{}", item.start_line, item.end_line)
            })?;
            let snippet = ExcerptText::new(item.snippet).map_err(|error| error.to_string())?;
            let anchor = CommentAnchor::new(path, lines, CommentSide::from(item.side), snippet);
            buffer
                .add(anchor, &item.body)
                .map_err(|error| error.to_string())?;
        }
        if !buffer.is_empty() {
            restored.insert((machine, worktree), buffer);
        }
    }
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_anchor(path: &str, start: u32, end: u32, side: CommentSide) -> CommentAnchor {
        CommentAnchor::new(
            FilePath::parse(path).unwrap(),
            LineRange::new(start, end).unwrap(),
            side,
            ExcerptText::new("let value = 1;".to_owned()).unwrap(),
        )
    }

    #[test]
    fn round_trips_local_and_remote_worktree_comments_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(dir.path().to_path_buf());
        let (mut kept, initial, warning) = Kept::of_state(&folder, 64);
        assert!(initial.is_empty());
        assert!(warning.is_none());

        let mut local_buf = CommentBuffer::new();
        local_buf
            .add(
                sample_anchor("src/lib.rs", 10, 12, CommentSide::Right),
                "check bounds",
            )
            .unwrap();
        let mut remote_buf = CommentBuffer::new();
        remote_buf
            .add(
                sample_anchor("src/old.rs", 4, 4, CommentSide::Left),
                "removed call",
            )
            .unwrap();

        let mut map = HashMap::new();
        let local_key = (Machine::Local, WorktreeId::of(100).unwrap());
        let remote_key = (
            Machine::Remote("dev.example.com".parse::<Destination>().unwrap()),
            WorktreeId::of(200).unwrap(),
        );
        map.insert(local_key.clone(), local_buf);
        map.insert(remote_key.clone(), remote_buf);
        kept.save(&map).unwrap();

        let (_, reloaded, warning) = Kept::of_state(&folder, 64);
        assert!(warning.is_none());
        assert_eq!(reloaded.len(), 2);
        let local = &reloaded[&local_key];
        assert_eq!(local.comments().len(), 1);
        assert_eq!(local.comments()[0].body(), "check bounds");
        assert_eq!(
            local.comments()[0].anchor().lines(),
            LineRange::new(10, 12).unwrap()
        );
        assert_eq!(local.comments()[0].anchor().side(), CommentSide::Right);
        let remote = &reloaded[&remote_key];
        assert_eq!(remote.comments()[0].body(), "removed call");
        assert_eq!(remote.comments()[0].anchor().side(), CommentSide::Left);
    }

    #[test]
    fn corrupt_comments_file_logs_warning_and_recovers_empty() {
        let dir = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(dir.path().to_path_buf());
        fs::write(dir.path().join(FILE), "{not valid json").unwrap();

        let (_, loaded, warning) = Kept::of_state(&folder, 64);
        assert!(loaded.is_empty());
        assert!(warning.is_some());
    }
}
