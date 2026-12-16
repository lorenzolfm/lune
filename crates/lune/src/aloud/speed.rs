use std::fs;
use std::io::{self, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::state;

const FILE: &str = "reading-speed";
const NORMAL: u8 = 100;
const STEP: u8 = 25;
const MIN: u8 = 75;
const MAX: u8 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Change {
    Faster,
    Slower,
    Normal,
}

#[derive(Clone)]
pub struct Speed(Arc<AtomicU8>);

impl Default for Speed {
    fn default() -> Self {
        Self(Arc::new(AtomicU8::new(NORMAL)))
    }
}

impl Speed {
    pub fn load(&self, folder: &state::Folder) -> Result<(), String> {
        let file = folder.path(FILE).map_err(|why| why.to_string())?;
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(format!("{}: {error}", file.display())),
        };
        let percent = Self::parse(text.trim())
            .ok_or_else(|| format!("invalid reading speed in {}", file.display()))?;
        self.0.store(percent, Ordering::Relaxed);
        Ok(())
    }

    pub fn parse(text: &str) -> Option<u8> {
        let percent = text.parse::<u8>().ok()?;
        ((MIN..=MAX).contains(&percent) && percent.is_multiple_of(STEP)).then_some(percent)
    }

    pub fn factor(&self) -> f32 {
        f32::from(self.0.load(Ordering::Relaxed)) / 100.0
    }

    pub fn change(&self, change: Change) -> u8 {
        let current = self.0.load(Ordering::Relaxed);
        let percent = match change {
            Change::Faster => (current + STEP).min(MAX),
            Change::Slower => (current - STEP).max(MIN),
            Change::Normal => NORMAL,
        };
        self.0.store(percent, Ordering::Relaxed);
        percent
    }

    pub fn keep(folder: &state::Folder, percent: u8) -> Result<(), String> {
        let root = folder.root().map_err(|why| why.to_string())?;
        let file = root.join(FILE);
        let write = || -> io::Result<()> {
            fs::create_dir_all(root)?;
            let mut temp = tempfile::NamedTempFile::new_in(root)?;
            writeln!(temp, "{percent}")?;
            temp.persist(&file)?;
            Ok(())
        };
        write().map_err(|error| format!("{}: {error}", file.display()))
    }

    pub fn notice(percent: u8) -> String {
        format!("Reading speed {}x", f32::from(percent) / 100.0)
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
            assert_eq!(speed.change(change), expected);
            assert!((job.factor() * 100.0 - f32::from(expected)).abs() < f32::EPSILON);
        }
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
        Speed::keep(&folder, 125).unwrap();
        let speed = Speed::default();
        speed.load(&folder).unwrap();
        assert!((speed.factor() - 1.25).abs() < f32::EPSILON);
    }
}
