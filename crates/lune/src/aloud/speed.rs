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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    To(Percent),
    AtBound(Bound),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    Minimum,
    Maximum,
}

impl Bound {
    pub fn parse(text: &str) -> Option<Self> {
        match Percent::parse(text)?.value() {
            MIN => Some(Self::Minimum),
            MAX => Some(Self::Maximum),
            _ => None,
        }
    }

    pub fn percent(self) -> Percent {
        match self {
            Self::Minimum => Percent(MIN),
            Self::Maximum => Percent(MAX),
        }
    }

    pub fn notice(self) -> String {
        let limit = match self {
            Self::Minimum => "minimum",
            Self::Maximum => "maximum",
        };
        format!(
            "Reading speed already at {limit} ({})",
            self.percent().label()
        )
    }
}

impl Default for Speed {
    fn default() -> Self {
        Self(Arc::new(AtomicU8::new(Percent::NORMAL.value())))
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

    pub fn current(&self) -> Percent {
        Percent::new(self.0.load(Ordering::Relaxed)).expect("only reading speeds are stored")
    }

    pub fn factor(&self) -> f32 {
        self.current().factor()
    }

    pub fn change(&self, change: Change) -> Changed {
        let current = self.current().0;
        let next = match change {
            Change::Faster if current == MAX => return Changed::AtBound(Bound::Maximum),
            Change::Faster => current + STEP,
            Change::Slower if current == MIN => return Changed::AtBound(Bound::Minimum),
            Change::Slower => current - STEP,
            Change::Normal => NORMAL,
        };
        let percent = Percent::new(next).expect("a step stays on the reading speed scale");
        self.0.store(percent.0, Ordering::Relaxed);
        Changed::To(percent)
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
    pub const NORMAL: Self = Self(NORMAL);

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

    pub fn label(self) -> String {
        format!("{}x", self.factor())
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
        format!("Reading speed {}", self.label())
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
            (Change::Slower, Changed::To(Percent::new(75).unwrap())),
            (Change::Slower, Changed::AtBound(Bound::Minimum)),
            (Change::Faster, Changed::To(Percent::new(100).unwrap())),
            (Change::Faster, Changed::To(Percent::new(125).unwrap())),
            (Change::Faster, Changed::To(Percent::new(150).unwrap())),
            (Change::Faster, Changed::To(Percent::new(175).unwrap())),
            (Change::Faster, Changed::To(Percent::new(200).unwrap())),
            (Change::Faster, Changed::AtBound(Bound::Maximum)),
            (Change::Normal, Changed::To(Percent::NORMAL)),
            (Change::Normal, Changed::To(Percent::NORMAL)),
        ] {
            let changed = speed.change(change);
            assert_eq!(changed, expected);
            let percent = match changed {
                Changed::To(percent) => percent,
                Changed::AtBound(bound) => bound.percent(),
            };
            assert!((job.factor() * 100.0 - f32::from(percent.value())).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn speed_labels_and_bound_notices_report_the_limits() {
        let min = Percent::new(MIN).unwrap();
        let normal = Percent::NORMAL;
        let max = Percent::new(MAX).unwrap();
        assert_eq!(Bound::Minimum.percent(), min);
        assert_eq!(Bound::Maximum.percent(), max);
        assert_eq!(Bound::parse("100"), None);
        assert_eq!(min.label(), "0.75x");
        assert_eq!(normal.label(), "1x");
        assert_eq!(Percent::new(125).unwrap().label(), "1.25x");
        assert_eq!(max.label(), "2x");
        assert_eq!(
            Bound::Minimum.notice(),
            "Reading speed already at minimum (0.75x)"
        );
        assert_eq!(
            Bound::Maximum.notice(),
            "Reading speed already at maximum (2x)"
        );
        assert_eq!(normal.notice(), "Reading speed 1x");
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
