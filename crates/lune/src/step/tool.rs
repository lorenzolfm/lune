use super::{Map, Value, printable, truncate_utf8};
use std::path::Path;
use std::time::Duration;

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
    pub failed: bool,
    pub exit: Option<i64>,
    pub output: String,
    pub duration: Option<Duration>,
}

impl ToolOutcome {
    pub(super) fn new(failed: bool, exit: Option<i64>, output: String) -> Self {
        Self {
            failed: failed || exit.is_some_and(|code| code != 0),
            exit,
            output,
            duration: None,
        }
    }
}

pub(super) fn tool_output(value: &Value) -> String {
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
        Value::Object(map) if map.contains_key("output") => tool_output(&map["output"]),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

// These messages are part of the harness envelope around command output.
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
    for line in diff.lines() {
        if line.starts_with('+') && !line.starts_with("+++ ") {
            added += 1;
        }
        if line.starts_with('-') && !line.starts_with("--- ") {
            removed += 1;
        }
    }
    (added, removed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Activity {
    Read,
    Search,
    Edit,
    Other,
}

pub(super) struct Label {
    pub text: String,
    pub activity: Activity,
    pub no_match_ok: bool,
}

impl Label {
    pub fn of(call: &ToolCall, cwd: &Path) -> Self {
        let raw = call.detail.as_deref().unwrap_or("");
        let name = call.name.to_ascii_lowercase();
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
        let (activity, no_match_ok) = match name.as_str() {
            "read" | "read_file" | "view_file" | "list_directory" | "list_dir" => {
                (Activity::Read, false)
            }
            "grep" | "glob" | "find" | "ls" | "grep_search" | "find_by_name" | "web_search" => {
                (Activity::Search, false)
            }
            "edit"
            | "write"
            | "write_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "multiedit"
            | "apply_patch" => (Activity::Edit, false),
            _ if shell => shell_activity(&command),
            _ => (Activity::Other, false),
        };
        let verb = match activity {
            Activity::Read => "Read",
            Activity::Search => "Search",
            Activity::Edit => "Edit",
            Activity::Other => &call.name,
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
            no_match_ok,
        }
    }
}

fn relative(text: &str, cwd: &Path) -> String {
    let Some(root) = cwd.to_str().filter(|s| !s.is_empty() && *s != "/") else {
        return text.to_owned();
    };
    // Only strip a directory at a path boundary (including quoted arguments).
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
        // Store names are a 32-character hash, a dash, and a package name.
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
        let Some(words) = shlex::split(&cmd) else {
            break;
        };
        let [_, flag, inner] = words.as_slice() else {
            break;
        };
        if !matches!(flag.as_str(), "-lc" | "-c" | "-cl") {
            break;
        }
        cmd.clone_from(inner);
    }
    cmd
}

fn shell_activity(command: &str) -> (Activity, bool) {
    // Only fold commands we recognize as a single read or search. Operators
    // in an rg pattern or sed address are common, so respect shell quoting.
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
            return (Activity::Other, false);
        }
    }
    let Some(words) = shlex::split(command) else {
        return (Activity::Other, false);
    };
    let Some((program, args)) = words.split_first() else {
        return (Activity::Other, false);
    };
    match program.rsplit('/').next().unwrap_or("") {
        "cat" | "head" | "tail" | "wc" | "ls" => (Activity::Read, false),
        "sed"
            if matches!(args, [flag, script, files @ ..]
            if flag == "-n" && files.iter().all(|f| !f.starts_with('-'))
            && script.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | ';' | '$' | 'p' | ' '))) =>
        {
            (Activity::Read, false)
        }
        "rg" | "grep" if !args.iter().any(|a| a.starts_with("--pre")) => (Activity::Search, true),
        "fd" | "find"
            if !args.iter().any(|a| {
                a.starts_with("-exec")
                    || a.starts_with("--exec")
                    || a.starts_with("-ok")
                    || a.starts_with("-fprint")
                    || matches!(a.as_str(), "-delete" | "-fls" | "-x" | "-X")
            }) =>
        {
            (Activity::Search, false)
        }
        _ => (Activity::Other, false),
    }
}

pub(super) fn bounded_label(text: &str) -> String {
    const LABEL_BYTES: usize = 2048;
    if text.len() <= LABEL_BYTES {
        text.to_owned()
    } else {
        format!("{}…", truncate_utf8(text, LABEL_BYTES))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_labels_drop_launchers_and_keep_meaningful_directory_changes() {
        let cwd = Path::new("/work/sun rise");
        let label = |cmd: &str| Label::of(&ToolCall::new(None, "bash", Some(cmd)), cwd);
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
        for cmd in ["rg 'foo|bar' src", "sed -n '3,5p;8p' src/lib.rs"] {
            assert_ne!(label(cmd).activity, Activity::Other, "{cmd}");
        }
        for cmd in [
            "cat x && cargo test",
            "rg test > result",
            "find . -exec git status +",
            "sed -n 'w output' input",
        ] {
            assert_eq!(label(cmd).activity, Activity::Other, "{cmd}");
        }
    }
}
