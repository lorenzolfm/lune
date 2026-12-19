use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read as _};
use std::path::{Path, PathBuf};

use lune_diff::patch::FilePath;
use lune_diff::viewer::{
    CommentAnchor, CommentBuffer, CommentSide, ExcerptText, LOCAL_COMMENTS_MAX, LineRange,
};
use lune_domain::projects::WorktreeId;
use luned::Destination;
use serde::{Deserialize, Serialize};

use crate::machines::Machine;
use crate::state;

const FILE: &str = "comments.json";
const FILE_LOCK: &str = "comments.lock";
const FILE_MALFORMED: &str = "comments.malformed.json";
const FILE_BYTES_MAX: usize = 16 * 1024 * 1024;
const FORMAT_VERSION: u32 = 1;

pub const WORKTREE_COMMENTS_MAX: usize = 64;

pub type Key = (Machine, WorktreeId);
pub type Drafts = HashMap<Key, CommentBuffer>;

#[derive(Debug, Default)]
enum Home {
    #[default]
    Nowhere,
    Unset(state::Unset),
    File(PathBuf),
}

#[derive(Debug, Default)]
pub struct Kept {
    home: Home,
    unsaved: HashSet<Key>,
}

#[derive(Debug)]
enum Unread {
    Failed(io::Error),
    Malformed(String),
}

impl fmt::Display for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unread::Failed(error) => error.fmt(f),
            Unread::Malformed(why) => f.write_str(why),
        }
    }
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
    pub fn of_state(state_folder: &state::Folder) -> (Self, Drafts, Option<String>) {
        let file = match state_folder.path(FILE) {
            Ok(file) => file,
            Err(unset) => return (Self::at(Home::Unset(unset)), Drafts::new(), None),
        };
        let loaded = match read(&file) {
            Err(Unread::Malformed(_)) => set_aside(&file),
            read => read.map_err(|unread| unread.to_string()),
        };
        let (drafts, unread) = match loaded {
            Ok(drafts) => (drafts, None),
            Err(why) => (Drafts::new(), Some(format!("{}: {why}", file.display()))),
        };
        assert!(drafts.len() <= WORKTREE_COMMENTS_MAX);
        (Self::at(Home::File(file)), drafts, unread)
    }

    fn at(home: Home) -> Self {
        Self {
            home,
            unsaved: HashSet::new(),
        }
    }

    #[must_use]
    pub fn has_unsaved(&self) -> bool {
        !self.unsaved.is_empty()
    }

    pub fn change(&mut self, key: Key) {
        self.unsaved.insert(key);
    }

    pub fn save<'a>(
        &mut self,
        draft: impl Fn(&Key) -> Option<&'a CommentBuffer>,
    ) -> Result<(), String> {
        if self.unsaved.is_empty() {
            return Ok(());
        }
        match &self.home {
            Home::Nowhere => {}
            Home::Unset(unset) => return Err(unset.to_string()),
            Home::File(file) => merge(file, &self.unsaved, draft)
                .map_err(|why| format!("{}: {why}", file.display()))?,
        }
        self.unsaved.clear();
        Ok(())
    }
}

fn folder_of(file: &Path) -> &Path {
    file.parent().expect("a file of the state folder is in it")
}

fn locked(folder: &Path) -> io::Result<File> {
    let lock = File::create(folder.join(FILE_LOCK))?;
    lock.lock()?;
    Ok(lock)
}

fn set_aside(file: &Path) -> Result<Drafts, String> {
    let folder = folder_of(file);
    let _held = locked(folder).map_err(|error| error.to_string())?;
    match read(file) {
        Err(Unread::Malformed(why)) => match fs::rename(file, folder.join(FILE_MALFORMED)) {
            Ok(()) => Err(format!("{why}, and so it is now {FILE_MALFORMED}")),
            Err(error) => Err(format!("{why}, and it stays in the way: {error}")),
        },
        read => read.map_err(|unread| unread.to_string()),
    }
}

fn merge<'a>(
    file: &Path,
    changed: &HashSet<Key>,
    draft: impl Fn(&Key) -> Option<&'a CommentBuffer>,
) -> Result<(), String> {
    let folder = folder_of(file);
    fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let _held = locked(folder).map_err(|error| error.to_string())?;
    let mut drafts = read(file).map_err(|unread| unread.to_string())?;
    for key in changed {
        match draft(key) {
            Some(buffer) if !buffer.is_empty() => {
                drafts.insert(key.clone(), buffer.clone());
            }
            Some(_) | None => {
                drafts.remove(key);
            }
        }
    }
    if drafts.len() > WORKTREE_COMMENTS_MAX {
        return Err(format!(
            "{} worktrees have comments, over {WORKTREE_COMMENTS_MAX}",
            drafts.len()
        ));
    }
    let encoded = encode(&drafts)?;
    if encoded.len() > FILE_BYTES_MAX {
        return Err(format!(
            "{} bytes of comments, over {FILE_BYTES_MAX}",
            encoded.len()
        ));
    }
    let unfinished = folder.join(format!("{FILE}.{}", state::unfinished()));
    let written = fs::write(&unfinished, encoded).and_then(|()| fs::rename(&unfinished, file));
    written.map_err(|error| match fs::remove_file(&unfinished) {
        Err(left) if left.kind() != ErrorKind::NotFound => {
            format!("{error}, and {} is left: {left}", unfinished.display())
        }
        Ok(()) | Err(_) => error.to_string(),
    })
}

fn encode(drafts: &Drafts) -> Result<String, String> {
    assert!(drafts.len() <= WORKTREE_COMMENTS_MAX);
    let mut worktrees: Vec<SavedWorktreeComments> = drafts
        .iter()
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
    worktrees.sort_by(|left, right| {
        left.machine
            .cmp(&right.machine)
            .then_with(|| left.worktree.cmp(&right.worktree))
    });
    let saved = SavedComments {
        version: FORMAT_VERSION,
        worktrees,
    };
    serde_json::to_string_pretty(&saved).map_err(|error| error.to_string())
}

fn read(file: &Path) -> Result<Drafts, Unread> {
    let opened = match File::open(file) {
        Ok(opened) => opened,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Drafts::new()),
        Err(error) => return Err(Unread::Failed(error)),
    };
    let limit = u64::try_from(FILE_BYTES_MAX).expect("FILE_BYTES_MAX fits a u64") + 1;
    let mut encoded = Vec::new();
    opened
        .take(limit)
        .read_to_end(&mut encoded)
        .map_err(Unread::Failed)?;
    if encoded.len() > FILE_BYTES_MAX {
        return Err(Unread::Malformed(format!(
            "it is over {FILE_BYTES_MAX} bytes"
        )));
    }
    parse(&encoded).map_err(Unread::Malformed)
}

fn parse(encoded: &[u8]) -> Result<Drafts, String> {
    let saved: SavedComments =
        serde_json::from_slice(encoded).map_err(|error| error.to_string())?;
    if saved.version != FORMAT_VERSION {
        return Err(format!("unsupported version {}", saved.version));
    }
    if saved.worktrees.len() > WORKTREE_COMMENTS_MAX {
        return Err(format!(
            "too many worktrees: {} exceeds {WORKTREE_COMMENTS_MAX}",
            saved.worktrees.len()
        ));
    }
    let mut drafts = Drafts::new();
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
        if buffer.is_empty() {
            continue;
        }
        if drafts.insert((machine, worktree), buffer).is_some() {
            return Err(format!("worktree {worktree} is listed twice"));
        }
    }
    assert!(drafts.len() <= WORKTREE_COMMENTS_MAX);
    Ok(drafts)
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

    fn draft(body: &str) -> CommentBuffer {
        let mut buffer = CommentBuffer::new();
        buffer
            .add(sample_anchor("src/lib.rs", 1, 1, CommentSide::Right), body)
            .unwrap();
        buffer
    }

    fn local(worktree: u64) -> Key {
        (Machine::Local, WorktreeId::of(worktree).unwrap())
    }

    fn keep(kept: &mut Kept, drafts: &mut Drafts, key: Key, buffer: CommentBuffer) {
        drafts.insert(key.clone(), buffer);
        kept.change(key);
        kept.save(|key| drafts.get(key)).unwrap();
        assert!(!kept.has_unsaved());
    }

    fn bodies(drafts: &Drafts) -> Vec<(u64, String)> {
        let mut bodies: Vec<(u64, String)> = drafts
            .iter()
            .flat_map(|((_, worktree), buffer)| {
                let bodies = buffer.comments().iter();
                bodies.map(|comment| (worktree.get(), comment.body().to_owned()))
            })
            .collect();
        bodies.sort();
        bodies
    }

    #[test]
    fn round_trips_local_and_remote_worktree_comments() {
        let dir = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(dir.path().join("lune"));
        let (mut kept, mut drafts, unread) = Kept::of_state(&folder);
        assert!(drafts.is_empty());
        assert_eq!(unread, None);

        let mut here = CommentBuffer::new();
        here.add(
            sample_anchor("src/lib.rs", 10, 12, CommentSide::Right),
            "check bounds",
        )
        .unwrap();
        let mut far = CommentBuffer::new();
        far.add(
            sample_anchor("src/old.rs", 4, 4, CommentSide::Left),
            "removed call",
        )
        .unwrap();
        let far_key = (
            Machine::Remote("dev.example.com".parse::<Destination>().unwrap()),
            WorktreeId::of(u64::MAX).unwrap(),
        );
        keep(&mut kept, &mut drafts, local(100), here);
        keep(&mut kept, &mut drafts, far_key.clone(), far);

        let (_, reloaded, unread) = Kept::of_state(&folder);
        assert_eq!(unread, None);
        assert_eq!(reloaded.len(), 2);
        let here = &reloaded[&local(100)].comments()[0];
        assert_eq!(here.body(), "check bounds");
        assert_eq!(here.anchor().lines(), LineRange::new(10, 12).unwrap());
        assert_eq!(here.anchor().side(), CommentSide::Right);
        let far = &reloaded[&far_key].comments()[0];
        assert_eq!(far.body(), "removed call");
        assert_eq!(far.anchor().side(), CommentSide::Left);
    }

    #[test]
    fn two_lunes_keep_each_others_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(dir.path().to_path_buf());
        let (mut one, mut ones, _) = Kept::of_state(&folder);
        let (mut two, mut twos, _) = Kept::of_state(&folder);

        keep(&mut one, &mut ones, local(1), draft("from one"));
        keep(&mut two, &mut twos, local(2), draft("from two"));
        let (_, drafts, _) = Kept::of_state(&folder);
        let both = [(1, "from one".to_owned()), (2, "from two".to_owned())];
        assert_eq!(bodies(&drafts), both);

        ones.clear();
        one.change(local(1));
        one.save(|key| ones.get(key)).unwrap();
        let (_, drafts, _) = Kept::of_state(&folder);
        assert_eq!(bodies(&drafts), [(2, "from two".to_owned())]);
    }

    #[test]
    fn a_failed_save_stays_unsaved_until_one_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(dir.path().to_path_buf());
        let (mut kept, _, _) = Kept::of_state(&folder);
        let drafts = Drafts::from([(local(1), draft("first")), (local(2), draft("second"))]);

        fs::create_dir(dir.path().join(FILE)).unwrap();
        kept.change(local(1));
        assert!(kept.save(|key| drafts.get(key)).is_err());
        assert!(kept.has_unsaved());

        fs::remove_dir(dir.path().join(FILE)).unwrap();
        kept.change(local(2));
        kept.save(|key| drafts.get(key)).unwrap();
        assert!(!kept.has_unsaved());
        let (_, reloaded, _) = Kept::of_state(&folder);
        assert_eq!(bodies(&reloaded), bodies(&drafts));
    }

    #[test]
    fn a_save_over_the_worktree_limit_is_refused_and_leaves_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(dir.path().to_path_buf());
        let (mut kept, _, _) = Kept::of_state(&folder);
        let limit = u64::try_from(WORKTREE_COMMENTS_MAX).unwrap();
        let drafts: Drafts = (1..=limit + 1)
            .map(|id| (local(id), draft("note")))
            .collect();
        for id in 1..=limit {
            kept.change(local(id));
        }
        kept.save(|key| drafts.get(key)).unwrap();

        kept.change(local(limit + 1));
        assert!(kept.save(|key| drafts.get(key)).is_err());
        assert!(kept.has_unsaved());
        let (_, reloaded, unread) = Kept::of_state(&folder);
        assert_eq!(unread, None);
        assert_eq!(reloaded.len(), WORKTREE_COMMENTS_MAX);
    }

    #[test]
    fn a_malformed_file_is_set_aside_and_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(dir.path().to_path_buf());
        let newer = br#"{"version": 2, "worktrees": []}"#;
        for malformed in [b"{not valid json".as_slice(), b"\xff\xfe", newer] {
            fs::write(dir.path().join(FILE), malformed).unwrap();
            let (mut kept, mut drafts, unread) = Kept::of_state(&folder);
            assert!(drafts.is_empty());
            assert!(unread.unwrap().contains(FILE_MALFORMED));

            keep(&mut kept, &mut drafts, local(1), draft("after"));
            let aside = fs::read(dir.path().join(FILE_MALFORMED)).unwrap();
            assert_eq!(aside, malformed);
            let (_, reloaded, unread) = Kept::of_state(&folder);
            assert_eq!(unread, None);
            assert_eq!(bodies(&reloaded), [(1, "after".to_owned())]);
        }
    }

    #[test]
    fn a_file_that_turns_malformed_while_lune_runs_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(dir.path().to_path_buf());
        let (mut kept, _, _) = Kept::of_state(&folder);
        let drafts = Drafts::from([(local(1), draft("note"))]);
        fs::write(dir.path().join(FILE), "{not valid json").unwrap();
        kept.change(local(1));
        assert!(kept.save(|key| drafts.get(key)).is_err());
        assert!(kept.has_unsaved());
        let left = fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(left, "{not valid json");
    }
}
