use super::{Map, Value, printable, truncate_utf8};
use std::path::Path;
use std::time::Duration;

const COMMAND_PARSE_BYTES_MAX: usize = 16 * 1024;

#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub struct ToolCall {
    pub id: Option<String>,
    pub name: String,
    pub detail: Option<String>,
    pub lines: Option<(usize, usize)>,
}

impl ToolCall {
    pub(super) fn new(id: Option<&str>, name: &str, detail: Option<&str>) -> Self {
        Self {
            id: id.map(str::to_owned),
            name: name.to_owned(),
            detail: detail.map(str::to_owned),
            lines: None,
        }
    }

    pub(super) fn from_input(id: Option<&str>, name: &str, input: &Value) -> Self {
        Self::new(id, name, input.as_object().and_then(detail))
    }
}

pub(super) fn detail(map: &Map<String, Value>) -> Option<&str> {
    [
        "command",
        "cmd",
        "command_line",
        "CommandLine",
        "file_path",
        "filePath",
        "FilePath",
        "path",
        "Path",
        "TargetFile",
        "AbsolutePath",
        "pattern",
        "Pattern",
        "query",
        "Query",
        "url",
        "Url",
    ]
    .iter()
    .find_map(|key| map.get(*key)?.as_str().filter(|s| !s.trim().is_empty()))
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct ToolOutcome {
    harness_failed: bool,
    pub exit: Option<i64>,
    pub output: String,
    pub duration: Option<Duration>,
}

impl ToolOutcome {
    pub(super) fn new(failed: bool, exit: Option<i64>, output: String) -> Self {
        Self {
            harness_failed: failed,
            exit,
            output,
            duration: None,
        }
    }

    #[must_use]
    pub fn failed(&self) -> bool {
        self.harness_failed || self.exit.is_some_and(|code| code != 0)
    }
}

pub(super) fn tool_output(mut value: &Value) -> String {
    while let Value::Object(map) = value
        && !map.contains_key("stdout")
        && !map.contains_key("stderr")
        && let Some(inner) = map.get("output")
    {
        value = inner;
    }
    match value {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) if map.contains_key("stdout") || map.contains_key("stderr") => {
            ["stdout", "stderr"]
                .iter()
                .filter_map(|k| map.get(*k)?.as_str())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub(super) fn reported_exit(output: &str) -> Option<i64> {
    fn code(line: &str) -> Option<i64> {
        [
            "Exit code ",
            "Command exited with code ",
            "Command exited with exit code ",
        ]
        .iter()
        .find_map(|prefix| line.strip_prefix(prefix))
        .and_then(|n| n.trim_end_matches('.').parse().ok())
    }
    let mut lines = output.trim().lines();
    code(lines.next()?).or_else(|| lines.next_back().and_then(code))
}

pub(super) fn diff_lines(diff: &str) -> (usize, usize) {
    let mut added = 0;
    let mut removed = 0;
    let mut sides_left = 0u64;
    for line in diff.lines() {
        if let Some(header) = line.strip_prefix("@@ ") {
            sides_left = header
                .split_ascii_whitespace()
                .take(2)
                .filter_map(|range| {
                    let (_, count) = range.split_once(',').unwrap_or((range, "1"));
                    count.parse::<u32>().ok().map(u64::from)
                })
                .sum();
        } else {
            match line.as_bytes().first() {
                Some(b'+') if sides_left > 0 || !line.starts_with("+++ ") => {
                    added += 1;
                    sides_left = sides_left.saturating_sub(1);
                }
                Some(b'-') if sides_left > 0 || !line.starts_with("--- ") => {
                    removed += 1;
                    sides_left = sides_left.saturating_sub(1);
                }
                Some(b' ') => sides_left = sides_left.saturating_sub(2),
                _ => {}
            }
        }
    }
    (added, removed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Activity {
    Read,
    Search { no_match_exit_one: bool },
    Edit,
    Other,
}

pub(super) struct Label {
    pub text: String,
    pub activity: Activity,
}

impl Label {
    pub fn new(tool_name: &str, detail: Option<&str>, cwd: &Path) -> Self {
        let raw = detail.unwrap_or("");
        let name = tool_name.to_ascii_lowercase();
        let shell = matches!(
            name.as_str(),
            "bash" | "shell" | "run_command" | "exec_command" | "command_execution"
        );
        let command = if shell {
            unwrap_command(raw, cwd)
        } else {
            raw.to_owned()
        };
        let command = relative(&command, cwd);
        let command = without_store_paths(&command);
        let activity = match name.as_str() {
            "read" | "read_file" | "view_file" | "list_directory" | "list_dir" => Activity::Read,
            "grep" | "glob" | "find" | "ls" | "grep_search" | "find_by_name" | "web_search" => {
                Activity::Search {
                    no_match_exit_one: false,
                }
            }
            "edit"
            | "write"
            | "write_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "multiedit"
            | "apply_patch" => Activity::Edit,
            _ if shell => shell_activity(&command),
            _ => Activity::Other,
        };
        let verb = match activity {
            Activity::Read => "Read",
            Activity::Search { .. } => "Search",
            Activity::Edit => "Edit",
            Activity::Other => tool_name,
        };
        let text = if command.is_empty() {
            verb.to_owned()
        } else if shell || activity == Activity::Edit {
            command
        } else {
            format!("{verb} {command}")
        };
        Self {
            text: bounded_label(printable(&text).replace(['\n', '\t'], " ").trim()),
            activity,
        }
    }
}

fn relative(text: &str, cwd: &Path) -> String {
    let Some(root) = cwd.to_str().filter(|s| !s.is_empty() && *s != "/") else {
        return text.to_owned();
    };
    let prefix = format!("{root}/");
    let mut result = String::new();
    let mut from = 0;
    for (at, _) in text.match_indices(&prefix) {
        if text[..at]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '='))
        {
            result.push_str(&text[from..at]);
            from = at + prefix.len();
        }
    }
    result.push_str(&text[from..]);
    result
}

fn without_store_paths(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("/nix/store/") {
        out.push_str(before);
        if let Some((hash, suffix)) = after.split_at_checked(32)
            && let Some(name) = suffix.strip_prefix('-')
            && hash.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            let end = name
                .find(|c: char| c == '/' || c.is_whitespace() || matches!(c, '\'' | '"'))
                .unwrap_or(name.len());
            let path = &name[end..];
            if let Some(binary) = path.strip_prefix("/bin/") {
                rest = binary;
            } else {
                out.push_str(&name[..end]);
                rest = path;
            }
        } else {
            out.push_str("/nix/store/");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn unwrap_command(raw: &str, cwd: &Path) -> String {
    let mut cmd = raw.trim().to_owned();
    for _ in 0..6 {
        if cmd.starts_with("cd ")
            && let Some((prefix, rest)) = cmd.split_once("&&")
            && prefix.len() <= COMMAND_PARSE_BYTES_MAX
            && let Some(words) = shlex::split(prefix)
            && matches!(words.as_slice(), [cd, path] if cd == "cd" && Path::new(path) == cwd)
        {
            cmd = rest.trim_start().to_owned();
            continue;
        }
        let first = cmd
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['\'', '"']);
        if !matches!(
            first.rsplit('/').next(),
            Some("bash" | "sh" | "zsh" | "dash")
        ) {
            break;
        }
        let mut words = shlex::Shlex::new(&cmd);
        let (Some(_), Some(flag), Some(inner), None) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            break;
        };
        if words.had_error || !matches!(flag.as_str(), "-lc" | "-c" | "-cl") {
            break;
        }
        cmd = inner;
    }
    cmd
}

fn shell_activity(command: &str) -> Activity {
    if command.len() > COMMAND_PARSE_BYTES_MAX {
        return Activity::Other;
    }
    let mut quote = None;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if quote != Some('\'') && ch == '\\' {
            escaped = true;
            continue;
        }
        if quote == Some(ch) {
            quote = None;
            continue;
        }
        if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
            continue;
        }
        if quote.is_none() && matches!(ch, '|' | '&' | ';' | '>' | '<' | '\n')
            || quote != Some('\'') && matches!(ch, '$' | '`')
        {
            return Activity::Other;
        }
    }
    let Some(words) = shlex::split(command) else {
        return Activity::Other;
    };
    let Some((program, args)) = words.split_first() else {
        return Activity::Other;
    };
    let program = program.rsplit('/').next().unwrap_or("");
    match program {
        "cat" | "head" | "tail" | "wc" | "ls" => Activity::Read,
        "sed"
            if matches!(args, [flag, script, files @ ..]
            if flag == "-n" && files.iter().all(|f| !f.starts_with('-'))
            && script.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | ';' | '$' | 'p' | ' '))) =>
        {
            Activity::Read
        }
        "rg" | "grep"
            if !args
                .iter()
                .any(|a| matches!(a.split('=').next(), Some("--pre" | "--hostname-bin"))) =>
        {
            Activity::Search {
                no_match_exit_one: true,
            }
        }
        "fd" | "find"
            if !args.iter().any(|a| {
                a.starts_with("-exec")
                    || a.starts_with("--exec")
                    || a.starts_with("-ok")
                    || a.starts_with("-fprint")
                    || (program == "fd"
                        && a.starts_with('-')
                        && !a.starts_with("--")
                        && a.contains(['x', 'X']))
                    || matches!(a.as_str(), "-delete" | "-fls")
            }) =>
        {
            Activity::Search {
                no_match_exit_one: false,
            }
        }
        _ => Activity::Other,
    }
}

pub(super) fn bounded_label(text: &str) -> String {
    const LABEL_BYTES_MAX: usize = 2048;
    if text.len() <= LABEL_BYTES_MAX {
        text.to_owned()
    } else {
        format!("{}…", truncate_utf8(text, LABEL_BYTES_MAX - '…'.len_utf8()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_labels_drop_launchers_and_keep_meaningful_directory_changes() {
        let cwd = Path::new("/work/sun rise");
        let label = |cmd: &str| Label::new("bash", Some(cmd), cwd);
        assert_eq!(
            label(r#"/run/current-system/sw/bin/bash -lc "cd '/work/sun rise' && cargo test""#)
                .text,
            "cargo test"
        );
        assert_eq!(
            label("sh -c 'cd /other && cargo test'").text,
            "cd /other && cargo test"
        );
        assert_eq!(label("/nix/store/0123456789abcdfghijklmnpqrsvwxyz-bash/bin/bash -c '/nix/store/0123456789abcdfghijklmnpqrsvwxyz-cargo/bin/cargo test'").text, "cargo test");
        assert_eq!(
            label("cat '/work/sun rise/src/lib.rs'").text,
            "cat 'src/lib.rs'"
        );
        for cmd in [
            "rg 'foo|bar' src",
            "rg --pretty needle",
            "find . -xdev",
            "sed -n '3,5p;8p' src/lib.rs",
        ] {
            assert_ne!(label(cmd).activity, Activity::Other, "{cmd}");
        }
        for cmd in [
            "cat x && cargo test",
            "rg test > result",
            "find . -exec git status +",
            "fd needle -xcommand",
            "fd -Hx cargo test",
            "sed -n 'w output' input",
        ] {
            assert_eq!(label(cmd).activity, Activity::Other, "{cmd}");
        }
    }

    #[test]
    fn a_file_header_and_header_like_source_lines_have_distinct_counts() {
        assert_eq!(
            diff_lines(
                "--- a/file\n+++ b/file\n@@ -1 +1 @@\n--- old\n+++ new\n--- a/other\n+++ b/other\n@@ -0,0 +1 @@\n+another"
            ),
            (2, 1)
        );
    }
}
