use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use lune_domain::projects::{Dir, GIT, NAME_CHARS_MAX, ProjectName};

use super::OWNED_FOLDER;
use super::github::owned_root_dir;

pub const SCRATCH_FOLDER: &str = ".scratch";

pub const SCRATCH_FOLDERS_MAX: usize = 256;

const SLUG_CHARS_MAX: usize = 48;

const COLLISION_TRIES_MAX: u32 = 256;

const SECONDS_PER_DAY: u64 = 86_400;

const _: () = assert!(SLUG_CHARS_MAX <= NAME_CHARS_MAX);
const _: () = assert!(SCRATCH_FOLDERS_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScratchFolder {
    pub path: Dir,
    pub name: String,
    pub modified_at: Option<SystemTime>,
}

#[must_use]
pub(crate) fn is_scratch_folder(name: &str) -> bool {
    name.eq_ignore_ascii_case(SCRATCH_FOLDER)
}

#[must_use]
pub fn scratch_root_dir() -> Option<Dir> {
    let owned = owned_root_dir()?;
    Dir::parse(&format!("{}/{SCRATCH_FOLDER}", owned.as_str())).ok()
}

pub fn create_scratch_folder(prompt: &str) -> Result<(Dir, ProjectName), String> {
    let Some(root) = scratch_root_dir() else {
        return Err(format!(
            "HOME is not set to an absolute path, so lune cannot make ~/{OWNED_FOLDER}/{SCRATCH_FOLDER}"
        ));
    };
    let date = utc_date_today(SystemTime::now());
    create_scratch_folder_in(root.as_path(), prompt, &date)
}

pub(crate) fn create_scratch_folder_in(
    root: &Path,
    prompt: &str,
    date: &str,
) -> Result<(Dir, ProjectName), String> {
    fs::create_dir_all(root).map_err(|error| format!("{}: {error}", root.display()))?;
    let slug = prompt_slug(prompt);
    let base = format!("{date}-{slug}");
    let created = create_unique_dir(root, &base)?;
    let canonical = fs::canonicalize(&created).unwrap_or(created);
    let text = canonical
        .to_str()
        .ok_or_else(|| format!("{} is not UTF-8", canonical.display()))?;
    let dir = Dir::parse(text)?;
    let display = scratch_display_name(prompt, dir.last());
    let name = ProjectName::parse(&display).or_else(|_| ProjectName::of_folder(&dir))?;
    Ok((dir, name))
}

#[must_use]
pub fn list_recent_scratch() -> Vec<ScratchFolder> {
    let Some(root) = scratch_root_dir() else {
        return Vec::new();
    };
    list_recent_scratch_in(root.as_path())
}

#[must_use]
pub(crate) fn list_recent_scratch_in(root: &Path) -> Vec<ScratchFolder> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut folders = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if is_dir_empty(&path).unwrap_or(true) {
            continue;
        }
        let canonical = fs::canonicalize(&path).unwrap_or(path);
        let Some(dir) = canonical.to_str().and_then(|s| Dir::parse(s).ok()) else {
            continue;
        };
        let modified_at = entry.metadata().ok().and_then(|meta| meta.modified().ok());
        let name = display_from_folder_name(dir.last());
        folders.push(ScratchFolder {
            path: dir,
            name,
            modified_at,
        });
    }
    folders.sort_by(|one, other| {
        other
            .modified_at
            .cmp(&one.modified_at)
            .then_with(|| other.path.as_str().cmp(one.path.as_str()))
    });
    folders.truncate(SCRATCH_FOLDERS_MAX);
    folders
}

#[must_use]
pub fn cleanup_if_empty(dir: &Dir) -> bool {
    let Some(root) = scratch_root_dir() else {
        return false;
    };
    cleanup_if_empty_in(root.as_path(), dir.as_path())
}

pub(crate) fn cleanup_if_empty_in(root: &Path, dir: &Path) -> bool {
    let Ok(canonical_root) = fs::canonicalize(root) else {
        return false;
    };
    let Ok(canonical_dir) = fs::canonicalize(dir) else {
        return false;
    };
    if canonical_dir.parent() != Some(canonical_root.as_path()) {
        return false;
    }
    if canonical_dir.join(GIT).exists() {
        return false;
    }
    if !matches!(is_dir_empty(&canonical_dir), Ok(true)) {
        return false;
    }
    fs::remove_dir(&canonical_dir).is_ok()
}

pub(crate) fn validate_scratch_dir(dir: &Dir) -> Result<Dir, String> {
    let Some(root) = scratch_root_dir() else {
        return Err(format!(
            "HOME is not set to an absolute path, so ~/{OWNED_FOLDER}/{SCRATCH_FOLDER} is unknown"
        ));
    };
    validate_scratch_dir_in(root.as_path(), dir.as_path())
}

pub(crate) fn validate_scratch_dir_in(root: &Path, dir: &Path) -> Result<Dir, String> {
    let canonical_root =
        fs::canonicalize(root).map_err(|error| format!("{}: {error}", root.display()))?;
    let canonical_dir =
        fs::canonicalize(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    if !canonical_dir.is_dir() {
        return Err(format!("{} is not a folder", canonical_dir.display()));
    }
    if canonical_dir.parent() != Some(canonical_root.as_path()) {
        return Err(format!(
            "{} is not a scratch folder in {}",
            canonical_dir.display(),
            canonical_root.display()
        ));
    }
    let text = canonical_dir
        .to_str()
        .ok_or_else(|| format!("{} is not UTF-8", canonical_dir.display()))?;
    Dir::parse(text)
}

pub(crate) fn move_scratch_contents_to_worktree(
    scratch_dir: &Path,
    worktree_dir: &Path,
) -> Result<(), String> {
    let entries =
        fs::read_dir(scratch_dir).map_err(|error| format!("{}: {error}", scratch_dir.display()))?;
    let mut to_move = Vec::new();
    let mut had_git = false;
    for entry in entries {
        let entry = entry.map_err(|error| format!("{}: {error}", scratch_dir.display()))?;
        let name = entry.file_name();
        if name == GIT {
            had_git = true;
            continue;
        }
        to_move.push(name);
    }
    let mut moved = Vec::new();
    for name in to_move {
        let src = scratch_dir.join(&name);
        let dst = worktree_dir.join(&name);
        if dst.exists() {
            rollback_moved(scratch_dir, worktree_dir, &moved);
            return Err(format!(
                "{} already exists in target worktree",
                dst.display()
            ));
        }
        if let Err(error) = move_entry(&src, &dst) {
            rollback_moved(scratch_dir, worktree_dir, &moved);
            return Err(format!(
                "could not move {} to {}: {error}",
                src.display(),
                dst.display()
            ));
        }
        moved.push(name);
    }
    if had_git {
        let git_path = scratch_dir.join(GIT);
        if git_path.is_dir() {
            let _ = fs::remove_dir_all(&git_path);
        } else {
            let _ = fs::remove_file(&git_path);
        }
    }
    let _ = fs::remove_dir(scratch_dir);
    Ok(())
}

fn rollback_moved(scratch_dir: &Path, worktree_dir: &Path, moved: &[std::ffi::OsString]) {
    for name in moved.iter().rev() {
        let src = worktree_dir.join(name);
        let dst = scratch_dir.join(name);
        let _ = move_entry(&src, &dst);
    }
}

fn move_entry(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            copy_recursive(src, dst)?;
            if src.is_dir() {
                fs::remove_dir_all(src)
            } else {
                fs::remove_file(src)
            }
        }
        Err(error) => Err(error),
    }
}

fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        std::os::unix::fs::symlink(target, dst)
    } else {
        fs::copy(src, dst).map(|_| ())
    }
}

fn is_dir_empty(path: &Path) -> io::Result<bool> {
    let mut entries = fs::read_dir(path)?;
    Ok(entries.next().is_none())
}

fn create_unique_dir(root: &Path, base: &str) -> Result<PathBuf, String> {
    let first = root.join(base);
    match fs::create_dir(&first) {
        Ok(()) => return Ok(first),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("{}: {error}", first.display())),
    }
    for index in 2..=COLLISION_TRIES_MAX {
        let candidate = root.join(format!("{base}-{index}"));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("{}: {error}", candidate.display())),
        }
    }
    Err(format!(
        "could not find a free scratch folder for {base} in {}",
        root.display()
    ))
}

#[must_use]
pub(crate) fn prompt_slug(prompt: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in prompt.chars() {
        if slug.len() >= SLUG_CHARS_MAX {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "scratch".to_owned()
    } else {
        slug
    }
}

#[must_use]
fn scratch_display_name(prompt: &str, fallback_folder: &str) -> String {
    let words: Vec<&str> = prompt.split_whitespace().collect();
    if words.is_empty() {
        return display_from_folder_name(fallback_folder);
    }
    let joined = words.join(" ");
    let mut trimmed = String::new();
    for ch in joined.chars() {
        if ch.is_control() || ch == '/' || ch == '\\' {
            continue;
        }
        if trimmed.chars().count() >= NAME_CHARS_MAX {
            break;
        }
        trimmed.push(ch);
    }
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        display_from_folder_name(fallback_folder)
    } else {
        trimmed.to_owned()
    }
}

#[must_use]
pub(crate) fn display_from_folder_name(folder: &str) -> String {
    let rest = strip_date_prefix(folder).unwrap_or(folder);
    let spaced = rest.replace('-', " ");
    let trimmed = spaced.trim();
    if trimmed.is_empty() {
        folder.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn strip_date_prefix(folder: &str) -> Option<&str> {
    let bytes = folder.as_bytes();
    if bytes.len() <= 11 {
        return None;
    }
    let is_date = bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && bytes[10] == b'-';
    is_date.then(|| &folder[11..])
}

#[must_use]
pub(crate) fn utc_date_today(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let days = (secs / SECONDS_PER_DAY) as i64;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_slug_sanitizes_and_bounds_words() {
        assert_eq!(prompt_slug("Explain nix flakes!"), "explain-nix-flakes");
        assert_eq!(prompt_slug("   "), "scratch");
        assert_eq!(prompt_slug("!!!"), "scratch");
        assert!(prompt_slug(&"a".repeat(200)).len() <= SLUG_CHARS_MAX);
    }

    #[test]
    fn utc_date_formats_epoch_and_known_date() {
        assert_eq!(utc_date_today(UNIX_EPOCH), "1970-01-01");
        let day_2026_12_26 = UNIX_EPOCH + std::time::Duration::from_secs(20_813 * SECONDS_PER_DAY);
        assert_eq!(utc_date_today(day_2026_12_26), "2026-12-26");
    }

    #[test]
    fn create_and_cleanup_deletes_empty_and_preserves_files_or_git() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join(SCRATCH_FOLDER);
        let (empty_dir, name) =
            create_scratch_folder_in(&root, "Quick question", "2026-12-26").expect("create empty");
        assert_eq!(name.as_str(), "Quick question");
        assert!(empty_dir.as_path().ends_with("2026-12-26-quick-question"));

        let (file_dir, _) =
            create_scratch_folder_in(&root, "Quick question", "2026-12-26").expect("create second");
        assert!(file_dir.as_path().ends_with("2026-12-26-quick-question-2"));
        fs::write(file_dir.as_path().join("notes.txt"), "hello").expect("write file");

        let (git_dir, _) =
            create_scratch_folder_in(&root, "Git repo", "2026-12-26").expect("create git");
        fs::create_dir(git_dir.as_path().join(GIT)).expect("mkdir .git");

        assert!(cleanup_if_empty_in(&root, empty_dir.as_path()));
        assert!(!empty_dir.as_path().exists());

        assert!(!cleanup_if_empty_in(&root, file_dir.as_path()));
        assert!(file_dir.as_path().exists());

        assert!(!cleanup_if_empty_in(&root, git_dir.as_path()));
        assert!(git_dir.as_path().exists());

        let recent = list_recent_scratch_in(&root);
        assert_eq!(recent.len(), 2);
    }

    #[test]
    fn move_scratch_contents_preserves_files_and_skips_dot_git() {
        let temp = tempfile::tempdir().expect("tempdir");
        let scratch = temp.path().join("scratch");
        let worktree = temp.path().join("worktree");
        fs::create_dir_all(scratch.join("src")).expect("mkdir src");
        fs::create_dir_all(scratch.join(GIT)).expect("mkdir scratch .git");
        fs::write(scratch.join("README.md"), "# hi").expect("write readme");
        fs::write(scratch.join("src/main.rs"), "fn main() {}").expect("write main");
        fs::create_dir_all(&worktree).expect("mkdir worktree");
        fs::write(worktree.join(GIT), "gitdir: ../.bare/worktrees/main\n").expect("write wt .git");

        move_scratch_contents_to_worktree(&scratch, &worktree).expect("move");

        assert!(!scratch.exists());
        assert_eq!(
            fs::read_to_string(worktree.join("README.md")).expect("read readme"),
            "# hi"
        );
        assert_eq!(
            fs::read_to_string(worktree.join("src/main.rs")).expect("read main"),
            "fn main() {}"
        );
        assert_eq!(
            fs::read_to_string(worktree.join(GIT)).expect("read wt .git"),
            "gitdir: ../.bare/worktrees/main\n"
        );
    }
}
