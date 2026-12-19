use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, IsTerminal as _, Read as _, Write};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;
use std::time::Duration;

use clap::Args;
use lune_domain::flows::{
    LogTone, STEP_STAMP_ENV, STEP_SUBJECT_ENV, StepFailure, StepFiles, StepStamp, TerminalExit,
};
use luned::flows::ship_log::{Orders, StepOrder};
use rustix::io::Errno;
use rustix::termios::{LocalModes, OptionalActions, QueueSelector, Termios};
use serde::{Deserialize, Serialize};

use crate::step::{Shown, View, write_atomically};

const LOG_FILE: &str = "log.jsonl";

const EARLIER_LOG_FILE: &str = "log.earlier.jsonl";

const LOG_BYTES_MAX: u64 = 1024 * 1024;

const LOOK: Duration = Duration::from_millis(200);

const STATUS_CLEARED: &str = "\x1b]7501;state=clear\x07";

const UNSTARTED: i32 = 127;

#[derive(Args, Clone, Debug)]
pub(crate) struct ShipArgs {
    dir: PathBuf,
    #[arg(long)]
    continued: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Entry {
    Seen(u64),
    Shown(Shown),
}

pub(crate) struct KeptLog {
    dir: PathBuf,
    file: File,
    bytes: u64,
    seen: u64,
}

struct Reopened {
    log: KeptLog,
    shown: Vec<Shown>,
}

fn appended(path: &Path) -> io::Result<File> {
    let nofollow = rustix::fs::OFlags::NOFOLLOW.bits().cast_signed();
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(nofollow)
        .open(path)
}

fn entries(path: &Path) -> io::Result<Vec<Entry>> {
    let nofollow = rustix::fs::OFlags::NOFOLLOW.bits().cast_signed();
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(nofollow)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(LOG_BYTES_MAX).read_to_end(&mut bytes)?;
    let lines = bytes.split(|byte| *byte == b'\n');
    Ok(lines
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect())
}

impl KeptLog {
    fn reopened(dir: &Path) -> io::Result<Reopened> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let path = dir.join(LOG_FILE);
        let mut kept = entries(&dir.join(EARLIER_LOG_FILE))?;
        kept.extend(entries(&path)?);
        let mut file = appended(&path)?;
        file.write_all(b"\n")?;
        let mut seen = 0;
        let mut shown = Vec::new();
        for entry in kept {
            match entry {
                Entry::Seen(seq) => seen = seen.max(seq),
                Entry::Shown(it) => shown.push(it),
            }
        }
        let log = KeptLog {
            bytes: file.metadata()?.len(),
            dir: dir.to_path_buf(),
            file,
            seen,
        };
        Ok(Reopened { log, shown })
    }

    pub(crate) fn open(dir: &Path) -> io::Result<KeptLog> {
        KeptLog::reopened(dir).map(|reopened| reopened.log)
    }

    fn append(&mut self, entry: &Entry) -> io::Result<()> {
        let mut line = serde_json::to_vec(entry).expect("an entry is plain data");
        line.push(b'\n');
        let added = u64::try_from(line.len()).expect("usize fits u64");
        if added > LOG_BYTES_MAX / 2 {
            return Err(io::Error::other(format!("a line of {added} bytes")));
        }
        if self.bytes + added > LOG_BYTES_MAX {
            self.rotated()?;
        }
        self.file.write_all(&line)?;
        self.bytes += added;
        assert!(self.bytes <= LOG_BYTES_MAX, "a ship's log stays bounded");
        Ok(())
    }

    fn rotated(&mut self) -> io::Result<()> {
        let path = self.dir.join(LOG_FILE);
        fs::rename(&path, self.dir.join(EARLIER_LOG_FILE))?;
        self.file = appended(&path)?;
        let mut seen = serde_json::to_vec(&Entry::Seen(self.seen)).expect("a number is plain data");
        seen.push(b'\n');
        self.file.write_all(&seen)?;
        self.bytes = self.file.metadata()?.len();
        Ok(())
    }

    pub(crate) fn keep(&mut self, shown: &Shown) -> io::Result<()> {
        self.append(&Entry::Shown(shown.clone()))
    }

    fn saw(&mut self, seq: u64) -> io::Result<()> {
        assert!(seq > self.seen, "orders are seen in turn");
        self.seen = seq;
        self.append(&Entry::Seen(seq))
    }
}

struct Quiet {
    before: Termios,
}

impl Quiet {
    fn taken() -> Option<Quiet> {
        let stdin = io::stdin();
        let before = rustix::termios::tcgetattr(&stdin).ok()?;
        let mut quiet = before.clone();
        quiet.local_modes -= LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG;
        rustix::termios::tcsetattr(&stdin, OptionalActions::Now, &quiet).ok()?;
        Some(Quiet { before })
    }

    fn drop_typed() -> bool {
        match rustix::termios::tcflush(io::stdin(), QueueSelector::IFlush) {
            Err(Errno::IO) => false,
            Ok(()) | Err(_) => true,
        }
    }

    fn given_back(&self) {
        let _terminal_gone =
            rustix::termios::tcsetattr(io::stdin(), OptionalActions::Now, &self.before);
    }
}

struct Ship<W: Write> {
    out: W,
    view: View,
    log: KeptLog,
    read: Option<(u64, i64, i64)>,
    unread: Option<String>,
}

impl<W: Write> Ship<W> {
    fn print(&mut self, shown: &Shown) -> io::Result<()> {
        let text = self.view.shown(shown);
        self.out.write_all(text.as_bytes())?;
        self.out.flush()
    }

    fn say(&mut self, tone: LogTone, said: &str) -> io::Result<()> {
        let said = said.to_owned();
        let shown = Shown::Said { tone, said };
        self.print(&shown)?;
        self.log.keep(&shown)
    }

    fn orders(&mut self) -> Option<Orders> {
        let path = self.log.dir.join(luned::flows::ship_log::ORDERS_FILE);
        let found = fs::symlink_metadata(&path).ok()?;
        let read = (found.ino(), found.mtime(), found.mtime_nsec());
        if self.read == Some(read) {
            return None;
        }
        self.read = Some(read);
        match Orders::read(&self.log.dir) {
            Ok(orders) => {
                self.unread = None;
                orders
            }
            Err(why) => {
                if self.unread.as_ref() != Some(&why) {
                    let _terminal_gone = self.print(&Shown::Plain(format!("lune _ship: {why}")));
                }
                self.unread = Some(why);
                self.read = None;
                None
            }
        }
    }

    fn obeyed(&mut self, orders: &Orders) -> io::Result<Option<StepOrder>> {
        self.view.check_width();
        let step = orders.step_past(self.log.seen);
        let until = step.map_or(u64::MAX, |ordered| ordered.seq);
        let notes: Vec<_> = orders
            .notes_past(self.log.seen)
            .filter(|note| note.seq < until)
            .cloned()
            .collect();
        for note in notes {
            self.say(note.tone, &note.said)?;
            self.log.saw(note.seq)?;
        }
        let Some(ordered) = step else {
            return Ok(None);
        };
        self.log.saw(ordered.seq)?;
        Ok(Some(ordered.step.clone()))
    }
}

pub(crate) fn run(args: &ShipArgs) -> ExitCode {
    match shown(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("lune _ship: {}: {error}", args.dir.display());
            ExitCode::FAILURE
        }
    }
}

fn shown(args: &ShipArgs) -> io::Result<()> {
    let Reopened { log, shown } = KeptLog::reopened(&args.dir)?;
    let mut view = View::new();
    if io::stdout().is_terminal() {
        view.terminal_here();
    }
    let mut ship = Ship {
        out: io::stdout(),
        view,
        log,
        read: None,
        unread: None,
    };
    let quiet = Quiet::taken();
    ship.out.write_all(STATUS_CLEARED.as_bytes())?;
    if !args.continued {
        for it in &shown {
            ship.print(it)?;
        }
    }
    let mut orders = ship.orders();
    let silent = orders
        .as_ref()
        .is_none_or(|it| it.notes_past(0).next().is_none());
    if shown.is_empty() && silent {
        ship.say(LogTone::Working, "The ship is starting")?;
    }
    loop {
        if let Some(orders) = orders.take()
            && let Some(step) = ship.obeyed(&orders)?
        {
            if let Some(quiet) = &quiet {
                quiet.given_back();
            }
            let error = started(&step, &args.dir);
            let quiet = Quiet::taken();
            assert_eq!(quiet.is_some(), io::stdin().is_terminal());
            let why = format!("The step could not be started · {error}");
            ship.say(LogTone::NeedsYou, &why)?;
            unstarted(&step, &why);
        }
        if quiet.is_some() && !Quiet::drop_typed() {
            return Ok(());
        }
        thread::sleep(LOOK);
        orders = ship.orders();
    }
}

fn started(step: &StepOrder, dir: &Path) -> io::Error {
    let Some((program, args)) = step.argv.split_first() else {
        return io::Error::other("it says no program");
    };
    Command::new(program)
        .args(args)
        .arg("--ship-log")
        .arg(dir)
        .envs(step.env.iter().map(|(name, value)| (name, value)))
        .exec()
}

fn unstarted(step: &StepOrder, why: &str) {
    let stamp = match StepStamp::parse(&step.stamp) {
        Ok(stamp) => stamp,
        Err(why) => {
            eprintln!("lune _ship: {why}");
            return;
        }
    };
    let files = StepFiles::in_run_dir(&step.run_dir, &stamp, false);
    let failure = StepFailure::said(why).encoded();
    let told = write_atomically(&files.failure_out, &failure)
        .and_then(|()| left_exit(&files.exit, TerminalExit::Code(UNSTARTED)));
    if let Err(why) = told {
        eprintln!("lune _ship: luned will not hear that the step did not start: {why}");
    }
}

fn left_exit(path: &Path, exit: TerminalExit) -> Result<(), String> {
    let said = serde_json::to_string(&exit).expect("an exit is plain data");
    write_atomically(path, &said)
}

pub(crate) fn resumed(dir: &Path, exit_file: &Path, ended_well: bool) -> ExitCode {
    let exit = TerminalExit::Code(i32::from(!ended_well));
    if let Err(why) = left_exit(exit_file, exit) {
        eprintln!("lune _step: luned will not hear that the step ended: {why}");
        return ExitCode::FAILURE;
    }
    let lune = std::env::args_os().next().unwrap_or_else(|| "lune".into());
    let error = Command::new(lune)
        .arg("_ship")
        .arg("--continued")
        .arg(dir)
        .env_remove(STEP_STAMP_ENV)
        .env_remove(STEP_SUBJECT_ENV)
        .exec();
    eprintln!("lune _step: the ship's log did not come back: {error}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Shown {
        Shown::Plain(text.to_owned())
    }

    #[test]
    fn a_log_comes_back_whole_past_a_line_cut_short() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = KeptLog::open(dir.path()).unwrap();
        log.keep(&plain("one")).unwrap();
        log.saw(7).unwrap();
        log.file.write_all(br#"{"shown":{"plain":"cut"#).unwrap();
        let mut log = KeptLog::open(dir.path()).unwrap();
        assert_eq!(log.seen, 7);
        log.keep(&plain("two")).unwrap();
        let reopened = KeptLog::reopened(dir.path()).unwrap();
        assert_eq!(reopened.shown, [plain("one"), plain("two")]);
        assert_eq!(reopened.log.seen, 7);
    }

    #[test]
    fn a_log_keeps_its_latest_lines_within_its_bound_and_what_it_saw() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = KeptLog::open(dir.path()).unwrap();
        log.saw(9).unwrap();
        let padding = "x".repeat(64 * 1024);
        for line in 0..80 {
            log.keep(&plain(&format!("{line} {padding}"))).unwrap();
        }
        let reopened = KeptLog::reopened(dir.path()).unwrap();
        assert_eq!(reopened.log.seen, 9);
        assert!(reopened.shown.len() < 40, "{}", reopened.shown.len());
        let last = plain(&format!("79 {padding}"));
        assert_eq!(reopened.shown.last(), Some(&last));
        let bytes: u64 = fs::read_dir(dir.path())
            .unwrap()
            .map(|file| file.unwrap().metadata().unwrap().len())
            .sum();
        assert!(bytes <= 2 * LOG_BYTES_MAX, "{bytes}");
        assert!(log.keep(&plain(&"y".repeat(1024 * 1024))).is_err());
    }

    #[test]
    fn a_kept_line_is_shown_without_the_escapes_an_agent_hid_in_it() {
        let view = View::new();
        let hidden = "a\x1b]52;c;evil\x07b\nc".to_owned();
        let said = Shown::Said {
            tone: LogTone::NeedsYou,
            said: hidden.clone(),
        };
        for shown in [plain(&hidden), Shown::Message(hidden), said] {
            let text = view.shown(&shown);
            assert!(!text.contains(['\x1b', '\x07']), "{text:?}");
        }
    }
}
