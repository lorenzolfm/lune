use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use rustix::fs::{Mode, OFlags};

use crate::state;

const FILE: &str = "reading-speed";
const FILE_BYTES_MAX: u64 = 64;
const NORMAL: u8 = 100;
const STEP: u8 = 25;
const MIN: u8 = 75;
const MAX: u8 = 200;

const _: () = {
    assert!(MIN >= STEP);
    assert!(MAX <= u8::MAX - STEP);
    assert!(Percent::new(NORMAL).is_some());
    assert!(Percent::new(MIN).is_some());
    assert!(Percent::new(MAX).is_some());
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Change {
    Faster,
    Slower,
    Normal,
}

#[derive(Clone)]
pub struct Speed(Arc<AtomicU8>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Percent(u8);

impl Default for Speed {
    fn default() -> Self {
        Self(Arc::new(AtomicU8::new(NORMAL)))
    }
}

impl Speed {
    pub fn load(&self, folder: &state::Folder) -> Result<(), String> {
        let file = folder.path(FILE).map_err(|why| why.to_string())?;
        let text = match read_bounded(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(format!("{}: {error}", file.display())),
        };
        let percent = Percent::parse(text.trim())
            .ok_or_else(|| format!("invalid reading speed in {}", file.display()))?;
        self.0.store(percent.0, Ordering::Relaxed);
        Ok(())
    }

    fn current(&self) -> Percent {
        Percent::new(self.0.load(Ordering::Relaxed)).expect("only reading speeds are stored")
    }

    pub fn factor(&self) -> f32 {
        self.current().factor()
    }

    pub fn change(&self, change: Change) -> Percent {
        let current = self.current().0;
        let percent = match change {
            Change::Faster => (current + STEP).min(MAX),
            Change::Slower => (current - STEP).max(MIN),
            Change::Normal => NORMAL,
        };
        let percent = Percent::new(percent).expect("a step stays on the reading speed scale");
        self.0.store(percent.0, Ordering::Relaxed);
        percent
    }
}

fn read_bounded(path: &Path) -> io::Result<String> {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(rustix::fs::open(path, flags, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a file",
        ));
    }
    let mut text = String::new();
    file.take(FILE_BYTES_MAX + 1).read_to_string(&mut text)?;
    if text.len() as u64 > FILE_BYTES_MAX {
        return Err(io::Error::from(io::ErrorKind::FileTooLarge));
    }
    Ok(text)
}

impl Percent {
    const fn new(value: u8) -> Option<Self> {
        if value >= MIN && value <= MAX && value.is_multiple_of(STEP) {
            Some(Self(value))
        } else {
            None
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::new(text.parse().ok()?)
    }

    pub fn value(self) -> u8 {
        self.0
    }

    fn factor(self) -> f32 {
        f32::from(self.0) / f32::from(NORMAL)
    }

    pub fn keep(self, folder: &state::Folder) -> Result<(), String> {
        let root = folder.root().map_err(|why| why.to_string())?;
        let file = root.join(FILE);
        let write = || -> io::Result<()> {
            fs::create_dir_all(root)?;
            let mut temp = tempfile::NamedTempFile::new_in(root)?;
            writeln!(temp, "{}", self.0)?;
            temp.persist(&file)?;
            Ok(())
        };
        write().map_err(|error| format!("{}: {error}", file.display()))
    }

    pub fn notice(self) -> String {
        format!("Reading speed {}x", self.factor())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reader_and_the_current_job_share_bounded_quarter_steps() {
        let speed = Speed::default();
        let job = speed.clone();
        for (change, expected) in [
            (Change::Slower, 75),
            (Change::Slower, 75),
            (Change::Faster, 100),
            (Change::Faster, 125),
            (Change::Faster, 150),
            (Change::Faster, 175),
            (Change::Faster, 200),
            (Change::Faster, 200),
            (Change::Normal, 100),
        ] {
            assert_eq!(speed.change(change).value(), expected);
            assert!((job.factor() * 100.0 - f32::from(expected)).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn only_the_six_speeds_round_trip_through_the_state_file() {
        let scratch = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(scratch.path().to_owned());
        let speed = Speed::default();
        speed.load(&folder).unwrap();
        assert_eq!(speed.current().value(), 100);
        for value in u8::MIN..=u8::MAX {
            let percent = Percent::parse(&value.to_string());
            assert_eq!(
                percent.is_some(),
                matches!(value, 75 | 100 | 125 | 150 | 175 | 200)
            );
            if let Some(percent) = percent {
                percent.keep(&folder).unwrap();
                speed.load(&folder).unwrap();
                assert_eq!(speed.current(), percent);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn opening_the_speed_file_never_waits_for_a_pipe_writer() {
        let scratch = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(scratch.path().to_owned());
        let path = folder.path(FILE).unwrap();
        rustix::fs::mkfifoat(rustix::fs::CWD, &path, Mode::RUSR).unwrap();
        assert_eq!(
            read_bounded(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn a_bad_speed_leaves_the_default_and_can_be_replaced() {
        let scratch = tempfile::tempdir().unwrap();
        let folder = state::Folder::at(scratch.path().to_owned());
        for bad in ["", "0", "80", "225", "fast"] {
            fs::write(folder.path(FILE).unwrap(), bad).unwrap();
            let speed = Speed::default();
            assert!(speed.load(&folder).is_err());
            assert!((speed.factor() - 1.0).abs() < f32::EPSILON);
        }
        let at_limit = format!("125{}", " ".repeat(FILE_BYTES_MAX as usize - 3));
        fs::write(folder.path(FILE).unwrap(), &at_limit).unwrap();
        Speed::default().load(&folder).unwrap();
        fs::write(folder.path(FILE).unwrap(), format!("{at_limit} ")).unwrap();
        assert!(Speed::default().load(&folder).is_err());
        Percent::new(125).unwrap().keep(&folder).unwrap();
        let speed = Speed::default();
        speed.load(&folder).unwrap();
        assert!((speed.factor() - 1.25).abs() < f32::EPSILON);
    }
}
