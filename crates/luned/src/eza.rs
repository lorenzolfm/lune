use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use lune_domain::projects::Dir;

use crate::program;
use crate::tools::{self, Tool};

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
        Err(error) => return Err(tools::unrun(Tool::Eza, "eza", &error)),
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

fn fallback_listed(path: &Path, max_entries: usize) -> Result<String, String> {
    let read = fs::read_dir(path).map_err(|error| error.to_string())?;
    let mut entries: Vec<(bool, String)> = Vec::new();
    let mut truncated = false;
    for entry in read {
        let entry = entry.map_err(|error| error.to_string())?;
        if entries.len() >= max_entries {
            truncated = true;
            break;
        }
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((is_dir, name));
    }
    entries.sort_by(|(a_dir, a_name), (b_dir, b_name)| {
        b_dir
            .cmp(a_dir)
            .then_with(|| a_name.to_lowercase().cmp(&b_name.to_lowercase()))
            .then_with(|| a_name.cmp(b_name))
    });
    let mut out = String::new();
    for (is_dir, name) in entries {
        out.push_str(&name);
        if is_dir {
            out.push('/');
        }
        out.push('\n');
    }
    if truncated {
        let _ = writeln!(out, "… (showing first {max_entries} entries)");
    }
    Ok(out)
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
        assert_ne!(err, "");

        fs::write(temp.path().join("a.txt"), "").expect("write a");
        fs::write(temp.path().join("b.txt"), "").expect("write b");
        fs::write(temp.path().join("c.txt"), "").expect("write c");
        let capped = fallback_listed(temp.path(), 2).expect("capped listing");
        assert!(capped.contains("showing first 2 entries"), "{capped:?}");
        assert_eq!(capped.lines().count(), 3);
    }
}
