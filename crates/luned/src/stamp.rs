use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    dev: u64,
    ino: u64,
    uid: u32,
    mode: u32,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileStamp {
    #[must_use]
    pub fn of(meta: &Metadata) -> FileStamp {
        FileStamp {
            dev: meta.dev(),
            ino: meta.ino(),
            uid: meta.uid(),
            mode: meta.mode(),
            len: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Stamp {
    #[default]
    Unchecked,
    Missing,
    Present(FileStamp),
}

impl Stamp {
    pub fn renew(&mut self, path: &Path) -> bool {
        let next = match fs::metadata(path) {
            Ok(meta) => Stamp::Present(FileStamp::of(&meta)),
            Err(error) if error.kind() == ErrorKind::NotFound => Stamp::Missing,
            Err(_) => Stamp::Unchecked,
        };
        let stale = next == Stamp::Unchecked || next != *self;
        *self = next;
        stale
    }
}

#[cfg(test)]
pub(crate) fn rewritten_with_its_old_times(path: &Path, bytes: &[u8]) {
    let before = fs::metadata(path).unwrap();
    assert_eq!(before.len(), u64::try_from(bytes.len()).unwrap());
    let changed = |meta: &Metadata| (meta.ctime(), meta.ctime_nsec());
    loop {
        fs::write(path, bytes).unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(before.modified().unwrap()).unwrap();
        let after = fs::metadata(path).unwrap();
        assert_eq!(after.ino(), before.ino());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        if changed(&after) != changed(&before) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_is_stale_once_for_each_change_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kept");
        let mut stamp = Stamp::default();

        assert!(stamp.renew(&path), "nothing was looked at yet");
        assert!(!stamp.renew(&path), "still missing");

        fs::write(&path, "one").unwrap();
        assert!(stamp.renew(&path));
        assert!(!stamp.renew(&path));

        rewritten_with_its_old_times(&path, b"two");
        assert!(stamp.renew(&path), "same size, inode and modified time");
        assert!(!stamp.renew(&path));

        fs::remove_file(&path).unwrap();
        assert!(stamp.renew(&path));
        assert_eq!(stamp, Stamp::Missing);
    }

    #[test]
    fn a_path_that_cannot_be_looked_at_is_always_stale() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        let below = file.join("below");
        let mut stamp = Stamp::default();

        assert!(stamp.renew(&below));
        assert!(stamp.renew(&below));
        assert_eq!(stamp, Stamp::Unchecked);
    }
}
