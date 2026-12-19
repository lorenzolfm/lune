use std::process::Command;
use std::time::Duration;

use lune_domain::projects::{Cwd, Dir};

use crate::tools::{self, Tool};
use crate::{log, program};

const ANSWER: Duration = Duration::from_secs(2);

pub fn visited() -> Result<Vec<Dir>, String> {
    visited_with("zoxide")
}

fn visited_with(binary: &str) -> Result<Vec<Dir>, String> {
    let mut zoxide = Command::new(binary);
    zoxide.args(["query", "--list"]);
    let ran = program::run(&mut zoxide, ANSWER)
        .map_err(|error| tools::unrun(Tool::Zoxide, "zoxide", &error))?;
    let listed = ran.answer().map_err(|why| format!("zoxide: {why}"))?;
    let (dirs, skipped) = dirs_in(&listed);
    if skipped > 0 {
        log::say(&format!(
            "zoxide: left out {skipped} invalid directory entries"
        ));
    }
    Ok(dirs)
}

fn dirs_in(listed: &[u8]) -> (Vec<Dir>, usize) {
    let mut dirs = Vec::new();
    let mut skipped = 0_usize;
    for line in listed.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(line) else {
            skipped += 1;
            continue;
        };
        match Cwd::parse_normalized(text) {
            Ok(Cwd::Folder(dir)) => dirs.push(dir),
            Ok(Cwd::Root) => {}
            Err(_) => skipped += 1,
        }
    }
    (dirs, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_names_no_absolute_utf_8_path_is_left_out() {
        let dir = |path: &str| Dir::parse(path).expect("valid dir");
        let listed = b"/home/you/lune\n/\n\nlune\n/home/you/caf\xe9\n/home/you/-dash/\n";
        let (dirs, skipped) = dirs_in(listed);
        assert_eq!(dirs, [dir("/home/you/lune"), dir("/home/you/-dash")]);
        assert_eq!(skipped, 2);
    }

    #[test]
    fn missing_zoxide_returns_install_guidance() {
        let error = visited_with("lune-missing-zoxide-binary")
            .expect_err("missing zoxide binary should return an error");
        assert!(error.contains("zoxide"), "{error}");
        assert!(error.contains("install zoxide"), "{error}");
    }
}
