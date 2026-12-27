use std::fs::{self, File};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::path::Path;

use lune_protocol::machine::MachineId;

use crate::{projects, state};

pub const FILE: &str = "machine";

const UNWRITTEN: &str = "machine.new";

const TEXT_BYTES_MAX: u64 = 64;

pub fn kept() -> Result<MachineId, String> {
    let file = state::path(FILE).map_err(|unset| unset.to_string())?;
    kept_at(&file).map_err(|why| format!("{}: {why}", file.display()))
}

pub(crate) fn kept_in(dir: &Path) -> Result<MachineId, String> {
    let file = dir.join(FILE);
    kept_at(&file).map_err(|why| format!("{}: {why}", file.display()))
}

fn kept_at(file: &Path) -> Result<MachineId, String> {
    let opened = match File::open(file) {
        Ok(opened) => opened,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return made_at(file).map_err(|error| format!("unwritten: {error}"));
        }
        Err(error) => return Err(error.to_string()),
    };
    let mut text = String::new();
    opened
        .take(TEXT_BYTES_MAX)
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    text.strip_suffix('\n').unwrap_or(&text).parse()
}

fn made_at(file: &Path) -> io::Result<MachineId> {
    let folder = file
        .parent()
        .expect("a file of `state::path` is in a folder");
    fs::create_dir_all(folder)?;
    let id = projects::random(MachineId::of)?;
    let unwritten = folder.join(UNWRITTEN);
    let mut written = File::create(&unwritten)?;
    written.write_all(format!("{id}\n").as_bytes())?;
    written.sync_all()?;
    fs::rename(&unwritten, file)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_makes_its_id_once_and_reads_the_same_one_after() {
        let state = tempfile::tempdir().unwrap();
        let file = state.path().join("lune").join(FILE);
        let made = kept_at(&file).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), format!("{made}\n"));
        assert_eq!(kept_at(&file), Ok(made));
        assert!(!file.with_file_name(UNWRITTEN).exists());

        let other = tempfile::tempdir().unwrap();
        let another = kept_at(&other.path().join("lune").join(FILE)).unwrap();
        assert_ne!(made, another, "two state folders are two machines");
    }

    #[test]
    fn an_id_that_does_not_read_is_left_as_it_is_and_none_is_told() {
        let state = tempfile::tempdir().unwrap();
        let file = state.path().join(FILE);
        for unread in ["", "nixos\n", "0000000000000000\n", "00abcdef01234567\n\n"] {
            fs::write(&file, unread).unwrap();
            assert!(kept_at(&file).is_err(), "{unread:?}");
            assert_eq!(fs::read_to_string(&file).unwrap(), unread);
        }
        fs::write(&file, "00abcdef01234567").unwrap();
        assert_eq!(kept_at(&file).unwrap().to_string(), "00abcdef01234567");
    }
}
