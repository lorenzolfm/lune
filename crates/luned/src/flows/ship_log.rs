use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use lune_domain::flows::{FLOWS_MAX, LOG_LINE_BYTES_MAX, LogLine, LogTone, StepStamp};
use lune_domain::projects::WorktreeId;
use serde::{Deserialize, Serialize};

use super::{ops, store};
use crate::state;

pub const SHIPS_DIR: &str = "flows-ships";

pub const ORDERS_FILE: &str = "orders.json";

pub const NOTES_MAX: usize = 64;

pub const ENV_MAX: usize = 8;

const ESCAPED_BYTES_PER_BYTE: usize = 6;

const STEP_BYTES_MAX: usize = 64 * 1024;

const ORDERS_BYTES_MAX: usize =
    NOTES_MAX * (ESCAPED_BYTES_PER_BYTE * LOG_LINE_BYTES_MAX + 128) + STEP_BYTES_MAX;

const SHIPS_LISTED_MAX: usize = 4 * FLOWS_MAX;

const _: () = assert!(NOTES_MAX > 0);
const _: () = assert!(ORDERS_BYTES_MAX <= 1024 * 1024);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub seq: u64,
    pub tone: LogTone,
    pub said: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOrder {
    pub stamp: String,
    pub run_dir: PathBuf,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ordered {
    pub seq: u64,
    pub step: StepOrder,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Orders {
    last: u64,
    notes: VecDeque<Note>,
    step: Option<Ordered>,
}

impl Orders {
    pub fn read(dir: &Path) -> Result<Option<Orders>, String> {
        let path = dir.join(ORDERS_FILE);
        let Some(text) = store::read_bounded_nofollow(&path, ORDERS_BYTES_MAX)? else {
            return Ok(None);
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| format!("{}: {error}", path.display()))
    }

    fn write(&self, dir: &Path) -> Result<(), String> {
        let encoded = serde_json::to_vec(self).expect("orders are plain data");
        assert!(
            encoded.len() <= ORDERS_BYTES_MAX,
            "orders fit the bound their reader reads to"
        );
        store::check_dir_no_symlink(dir)?;
        let said = |error: std::io::Error| format!("{}: {error}", dir.display());
        fs::create_dir_all(dir).map_err(said)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(said)?;
        temp.write_all(&encoded).map_err(said)?;
        temp.persist(dir.join(ORDERS_FILE))
            .map_err(|error| said(error.error))?;
        Ok(())
    }

    fn next_seq(&mut self) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0));
        let next = self
            .last
            .checked_add(1)
            .expect("a u64 of orders is never used up")
            .max(now);
        assert!(next > self.last, "each order is numbered past the last");
        self.last = next;
        next
    }

    fn repeats_note(&self, line: &LogLine) -> bool {
        self.notes
            .back()
            .is_some_and(|last| last.said == line.said() && last.tone == line.tone())
    }

    fn has_step(&self) -> bool {
        self.step.is_some()
    }

    fn note(&mut self, line: &LogLine) -> bool {
        if self.repeats_note(line) {
            return false;
        }
        let seq = self.next_seq();
        if self.notes.len() == NOTES_MAX {
            self.notes.pop_front();
        }
        self.notes.push_back(Note {
            seq,
            tone: line.tone(),
            said: line.said().to_owned(),
        });
        assert!(self.notes.len() <= NOTES_MAX);
        true
    }

    pub fn notes_past(&self, seen: u64) -> impl Iterator<Item = &Note> {
        self.notes.iter().filter(move |note| note.seq > seen)
    }

    #[must_use]
    pub fn step_past(&self, seen: u64) -> Option<&Ordered> {
        self.step.as_ref().filter(|ordered| ordered.seq > seen)
    }

    #[must_use]
    pub fn wants(&self, stamp: &str) -> bool {
        self.step
            .as_ref()
            .is_some_and(|ordered| ordered.step.stamp == stamp)
    }
}

impl StepOrder {
    pub fn new(
        stamp: &StepStamp,
        run_dir: PathBuf,
        argv: Vec<String>,
        env: Vec<(String, String)>,
    ) -> Result<StepOrder, String> {
        assert!(!argv.is_empty(), "a step runs a program");
        assert!(
            env.len() <= ENV_MAX,
            "a step is told {ENV_MAX} variables at most"
        );
        let words: usize = argv.iter().map(String::len).sum();
        let told: usize = env
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum();
        let bytes = (words + told + run_dir.as_os_str().len()) * ESCAPED_BYTES_PER_BYTE;
        if bytes > STEP_BYTES_MAX / 2 {
            return Err(format!("the step's command is {bytes} bytes long"));
        }
        Ok(StepOrder {
            stamp: stamp.as_str().to_owned(),
            run_dir,
            argv,
            env,
        })
    }
}

#[must_use]
pub fn dir_in(state: &Path, worktree: WorktreeId) -> PathBuf {
    state.join(SHIPS_DIR).join(worktree.get().to_string())
}

pub(crate) fn log_command(worktree: WorktreeId) -> Result<(String, Vec<String>), String> {
    let state =
        state::folder().map_err(|unset| format!("a ship's log is kept nowhere: {unset}"))?;
    let dir = dir_in(&state, worktree);
    let dir = dir
        .to_str()
        .ok_or_else(|| format!("{} is not UTF-8", dir.display()))?;
    Ok((ops::lune_binary(), vec!["_ship".to_owned(), dir.to_owned()]))
}

fn all_done(failed: &[String]) -> Result<(), String> {
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("; "))
    }
}

pub(crate) struct ShipLogs {
    state: Option<PathBuf>,
    held: BTreeMap<WorktreeId, Orders>,
    #[cfg(test)]
    clone_count: usize,
}

impl ShipLogs {
    pub(crate) fn in_state(state: Option<PathBuf>) -> ShipLogs {
        ShipLogs {
            state,
            held: BTreeMap::new(),
            #[cfg(test)]
            clone_count: 0,
        }
    }

    fn changed(
        &mut self,
        worktree: WorktreeId,
        would_change: impl FnOnce(&Orders) -> bool,
        change: impl FnOnce(&mut Orders) -> bool,
    ) -> Result<(), String> {
        let Some(state) = &self.state else {
            return Err("a ship's log is kept nowhere".to_owned());
        };
        if let Some(held) = self.held.get(&worktree)
            && !would_change(held)
        {
            return Ok(());
        }
        let dir = dir_in(state, worktree);
        let mut next = match self.held.get(&worktree) {
            Some(held) => {
                #[cfg(test)]
                {
                    self.clone_count += 1;
                }
                held.clone()
            }
            None => Orders::read(&dir).ok().flatten().unwrap_or_default(),
        };
        if change(&mut next) {
            next.write(&dir)?;
        }
        self.held.insert(worktree, next);
        Ok(())
    }

    pub(crate) fn note(&mut self, worktree: WorktreeId, line: &LogLine) -> Result<(), String> {
        self.changed(
            worktree,
            |orders| !orders.repeats_note(line),
            |orders| orders.note(line),
        )
    }

    pub(crate) fn order(&mut self, worktree: WorktreeId, step: StepOrder) -> Result<(), String> {
        self.changed(
            worktree,
            |_| true,
            |orders| {
                let seq = orders.next_seq();
                orders.step = Some(Ordered { seq, step });
                true
            },
        )
    }

    pub(crate) fn void(&mut self, worktree: WorktreeId) -> Result<(), String> {
        self.changed(worktree, Orders::has_step, |orders| {
            orders.step.take().is_some()
        })
    }

    pub(crate) fn void_all(&mut self) -> Result<(), String> {
        let mut unvoided = Vec::new();
        for worktree in self.kept()? {
            unvoided.extend(self.void(worktree).err());
        }
        all_done(&unvoided)
    }

    pub(crate) fn retain(&mut self, holds: impl Fn(WorktreeId) -> bool) -> Result<(), String> {
        self.held.retain(|worktree, _| holds(*worktree));
        let Some(state) = self.state.clone() else {
            return Ok(());
        };
        let mut stays = Vec::new();
        for worktree in self.kept()? {
            if holds(worktree) {
                continue;
            }
            let dir = dir_in(&state, worktree);
            match fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => stays.push(format!("{}: {error}", dir.display())),
            }
        }
        all_done(&stays)
    }

    fn kept(&self) -> Result<Vec<WorktreeId>, String> {
        let Some(state) = &self.state else {
            return Ok(Vec::new());
        };
        let ships = state.join(SHIPS_DIR);
        let entries = match fs::read_dir(&ships) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("{}: {error}", ships.display())),
        };
        let mut kept = Vec::new();
        for entry in entries.take(SHIPS_LISTED_MAX) {
            let entry = entry.map_err(|error| format!("{}: {error}", ships.display()))?;
            let name = entry.file_name();
            let id = name.to_str().and_then(|name| name.parse::<u64>().ok());
            kept.extend(id.and_then(WorktreeId::of));
        }
        assert!(kept.len() <= SHIPS_LISTED_MAX);
        Ok(kept)
    }

    #[cfg(test)]
    pub(crate) fn orders(&self, worktree: WorktreeId) -> Orders {
        let state = self.state.as_ref().expect("tests keep ships' logs");
        Orders::read(&dir_in(state, worktree))
            .unwrap()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wt(id: u64) -> WorktreeId {
        WorktreeId::of(id).unwrap()
    }

    fn line(said: &str) -> LogLine {
        LogLine::of(LogTone::Waiting, said)
    }

    fn step(opened: u64) -> StepOrder {
        let stamp = StepStamp::for_step(7, wt(1), opened);
        StepOrder::new(
            &stamp,
            PathBuf::from("/run"),
            vec!["lune".to_owned(), "_step".to_owned()],
            Vec::new(),
        )
        .unwrap()
    }

    #[test]
    fn orders_are_read_in_turn_once_each_and_a_repeated_line_is_one() {
        let state = tempfile::tempdir().unwrap();
        let mut logs = ShipLogs::in_state(Some(state.path().to_path_buf()));
        logs.note(wt(1), &line("one")).unwrap();
        logs.note(wt(1), &line("one")).unwrap();
        logs.order(wt(1), step(1)).unwrap();
        logs.note(wt(1), &line("two")).unwrap();

        let mut reopened = ShipLogs::in_state(Some(state.path().to_path_buf()));
        reopened.note(wt(1), &line("two")).unwrap();
        let orders = Orders::read(&dir_in(state.path(), wt(1))).unwrap().unwrap();
        let said: Vec<&str> = orders
            .notes_past(0)
            .map(|note| note.said.as_str())
            .collect();
        assert_eq!(said, ["one", "two"]);
        let first = orders.notes_past(0).next().unwrap().seq;
        let ordered = orders.step_past(first).unwrap();
        assert!(orders.wants("7-1-1") && !orders.wants("7-1-2"));
        let later: Vec<&str> = orders
            .notes_past(ordered.seq)
            .map(|note| note.said.as_str())
            .collect();
        assert_eq!(later, ["two"]);
        assert!(orders.step_past(ordered.seq).is_none(), "a step runs once");

        reopened.void_all().unwrap();
        assert!(!reopened.orders(wt(1)).wants("7-1-1"));
    }

    #[test]
    fn one_ship_s_log_that_cannot_be_written_keeps_no_other_ship_s_order() {
        let state = tempfile::tempdir().unwrap();
        let mut logs = ShipLogs::in_state(Some(state.path().to_path_buf()));
        for id in [1, 2, 3] {
            logs.order(wt(id), step(id)).unwrap();
        }
        let (dir, aside) = (dir_in(state.path(), wt(2)), state.path().join("aside"));
        fs::rename(&dir, &aside).unwrap();
        std::os::unix::fs::symlink(&aside, &dir).unwrap();
        let why = logs.void_all().unwrap_err();
        assert!(why.contains("must not be a symlink"), "{why}");
        for id in [1, 3] {
            assert!(!logs.orders(wt(id)).wants(&format!("7-1-{id}")));
        }
    }

    #[test]
    fn orders_stay_bounded_and_go_with_their_worktree() {
        let state = tempfile::tempdir().unwrap();
        let mut logs = ShipLogs::in_state(Some(state.path().to_path_buf()));
        let long = "\u{1}".repeat(LOG_LINE_BYTES_MAX);
        for said in 0..NOTES_MAX + 3 {
            logs.note(wt(1), &line(&format!("{said}{long}"))).unwrap();
        }
        logs.order(wt(1), step(1)).unwrap();
        assert_eq!(logs.orders(wt(1)).notes_past(0).count(), NOTES_MAX);
        logs.note(wt(2), &line("stays")).unwrap();
        logs.retain(|worktree| worktree == wt(2)).unwrap();
        assert!(!dir_in(state.path(), wt(1)).exists());
        assert_eq!(logs.orders(wt(2)).notes_past(0).count(), 1);
    }

    #[test]
    fn repeated_note_and_empty_void_skip_orders_clone_and_disk_writes() {
        let state = tempfile::tempdir().unwrap();
        let mut logs = ShipLogs::in_state(Some(state.path().to_path_buf()));
        logs.note(wt(1), &line("steady")).unwrap();
        let orders_path = dir_in(state.path(), wt(1)).join(ORDERS_FILE);
        let before_bytes = fs::read(&orders_path).unwrap();
        let clones_before = logs.clone_count;

        for _ in 0..5 {
            logs.note(wt(1), &line("steady")).unwrap();
            logs.void(wt(1)).unwrap();
        }

        assert_eq!(logs.clone_count, clones_before);
        assert_eq!(fs::read(&orders_path).unwrap(), before_bytes);

        logs.order(wt(1), step(1)).unwrap();
        assert_eq!(logs.clone_count, clones_before + 1);
        logs.void(wt(1)).unwrap();
        assert_eq!(logs.clone_count, clones_before + 2);
        logs.void(wt(1)).unwrap();
        assert_eq!(logs.clone_count, clones_before + 2);
    }

    #[test]
    fn write_failure_in_note_or_order_preserves_committed_held_state() {
        let state = tempfile::tempdir().unwrap();
        let mut logs = ShipLogs::in_state(Some(state.path().to_path_buf()));
        logs.note(wt(1), &line("committed")).unwrap();

        let dir = dir_in(state.path(), wt(1));
        let aside = state.path().join("aside");
        fs::rename(&dir, &aside).unwrap();
        std::os::unix::fs::symlink(&aside, &dir).unwrap();

        assert!(logs.note(wt(1), &line("uncommitted")).is_err());
        assert!(logs.order(wt(1), step(1)).is_err());

        fs::remove_file(&dir).unwrap();
        fs::rename(&aside, &dir).unwrap();

        let clones_before = logs.clone_count;
        logs.note(wt(1), &line("committed")).unwrap();
        assert_eq!(logs.clone_count, clones_before);

        logs.note(wt(1), &line("uncommitted")).unwrap();
        assert_eq!(logs.clone_count, clones_before + 1);
        let said: Vec<String> = logs
            .orders(wt(1))
            .notes_past(0)
            .map(|note| note.said.clone())
            .collect();
        assert_eq!(said, ["committed", "uncommitted"]);
        assert!(!logs.orders(wt(1)).wants("7-1-1"));
    }
}
