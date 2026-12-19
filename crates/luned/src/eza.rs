use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use lune_domain::projects::Dir;

use crate::program;

const ANSWER: Duration = Duration::from_secs(2);
const FALLBACK_ENTRIES_MAX: usize = 2048;

const _: () = assert!(FALLBACK_ENTRIES_MAX > 0);

const LIST: [&str; 7] = [
    "--oneline",
    "--almost-all",
    "--group-directories-first",
    "--classify=always",
    "--color=always",
    "--icons=always",
    "--no-quotes",
];

pub(crate) fn listed(path: &Dir) -> Result<String, String> {
    listed_with("eza", path)
}

fn listed_with(binary: &str, path: &Dir) -> Result<String, String> {
    let dir = path.as_str();
    let mut eza = Command::new(binary);
    eza.args(LIST).arg("--").arg(dir);
    let ran = match program::run(&mut eza, ANSWER) {
        Ok(ran) => ran,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return fallback_listed(path.as_path(), FALLBACK_ENTRIES_MAX);
        }
        Err(error) => return Err(format!("eza could not be run: {error}")),
    };
    let program::Ran::Ended {
        status,
        stdout,
        stderr,
    } = ran
    else {
        return Err("eza: it did not answer in time".to_owned());
    };
    let listed = String::from_utf8_lossy(&stdout).into_owned();
    let stderr = String::from_utf8_lossy(&stderr);
    if !status.success() || (listed.trim().is_empty() && !stderr.trim().is_empty()) {
        return Err(refusal(dir, &stderr).unwrap_or_else(|| format!("eza: {status}")));
    }
    Ok(listed)
}

fn fallback_listed(path: &Path, entries_max: usize) -> Result<String, String> {
    let why = |error: io::Error| before(&error.to_string(), " (os error ").to_owned();
    let mut entries: Vec<(bool, String)> = Vec::new();
    let mut left_out = false;
    for entry in fs::read_dir(path).map_err(why)? {
        let entry = entry.map_err(why)?;
        if entries.len() == entries_max {
            left_out = true;
            break;
        }
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        entries.push((is_dir, printable(&entry.file_name().to_string_lossy())));
    }
    assert!(
        entries.len() <= entries_max,
        "the fallback lists no more than its bound"
    );
    entries.sort_by_cached_key(|(is_dir, name)| (!is_dir, name.to_lowercase(), name.clone()));
    let mut listed = if left_out {
        format!("… more than {entries_max} entries, not all listed\n")
    } else {
        String::new()
    };
    for (is_dir, name) in entries {
        listed.push_str(&name);
        listed.push_str(if is_dir { "/\n" } else { "\n" });
    }
    Ok(listed)
}

fn printable(name: &str) -> String {
    let mut shown = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_control() {
            shown.extend(c.escape_default());
        } else {
            shown.push(c);
        }
    }
    shown
}

fn refusal(path: &str, stderr: &str) -> Option<String> {
    let line = stderr.lines().find(|line| !line.trim().is_empty())?;
    let line = line.replace(path, "");
    let line = before(&line, " - code: ");
    let line = before(line, " (os error ");
    let line = line.trim_matches(|c: char| c.is_whitespace() || "\":-".contains(c));
    (!line.is_empty()).then(|| line.to_owned())
}

fn before<'a>(text: &'a str, marker: &str) -> &'a str {
    text.rfind(marker).map_or(text, |at| &text[..at])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(path: &Path) -> Dir {
        Dir::parse(path.to_str().expect("utf-8 temp path")).expect("valid dir")
    }

    #[test]
    fn a_refusal_keeps_the_reason_and_not_the_path() {
        let said = |stderr: &str| refusal("/tmp/x", stderr);
        let missing = said("\"/tmp/x\": No such file or directory (os error 2)\n");
        assert_eq!(missing.as_deref(), Some("No such file or directory"));
        let denied = said("Permission denied: /tmp/x - code: 13\n");
        assert_eq!(denied.as_deref(), Some("Permission denied"));
        assert_eq!(said("\n"), None);
    }

    #[test]
    fn missing_eza_falls_back_to_sorted_plain_listing() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir(temp.path().join("zeta")).expect("create zeta");
        fs::create_dir(temp.path().join("Alpha")).expect("create Alpha");
        fs::write(temp.path().join("beta.txt"), "b").expect("write beta");
        fs::write(temp.path().join("alpha.txt"), "a").expect("write alpha");

        let listed = listed_with("lune-missing-eza-binary", &dir(temp.path()))
            .expect("fallback listing should succeed");
        assert_eq!(listed, "Alpha/\nzeta/\nalpha.txt\nbeta.txt\n");
    }

    #[test]
    fn fallback_handles_empty_and_missing_directories_and_caps_entries() {
        let temp = tempfile::tempdir().expect("tempdir");
        let empty = fallback_listed(temp.path(), FALLBACK_ENTRIES_MAX).expect("empty dir");
        assert_eq!(empty, "");

        let missing = temp.path().join("does-not-exist");
        let err = fallback_listed(&missing, FALLBACK_ENTRIES_MAX)
            .expect_err("missing directory should return an error");
        assert_eq!(err, "No such file or directory");

        fs::write(temp.path().join("a.txt"), "").expect("write a");
        fs::write(temp.path().join("b.txt"), "").expect("write b");
        fs::write(temp.path().join("c.txt"), "").expect("write c");
        let capped = fallback_listed(temp.path(), 2).expect("capped listing");
        let lines: Vec<&str> = capped.lines().collect();
        assert_eq!(lines[0], "… more than 2 entries, not all listed");
        assert_eq!(lines.len(), 3);
        let whole = fallback_listed(temp.path(), 3).expect("a listing at its bound");
        assert_eq!(whole, "a.txt\nb.txt\nc.txt\n");
    }

    #[test]
    fn the_fallback_escapes_a_name_that_would_drive_the_terminal_or_break_its_line() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("a\u{1b}[2J\nb"), "").expect("write a");
        let listed = fallback_listed(temp.path(), FALLBACK_ENTRIES_MAX).expect("listing");
        assert_eq!(listed, "a\\u{1b}[2J\\nb\n");
    }
}
