use std::fmt::Write as _;
use std::hash::{BuildHasher as _, RandomState};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lune_domain::agent::Harness;
use lune_protocol::moonlight::{Hue, Theme};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use super::printable;
use super::tool::{Activity, Label, ToolCall, ToolOutcome, bounded_label};
use crate::moonlight::{Appearance, Look};

const PENDING_MAX: usize = 128;
pub(super) const MESSAGE_BYTES: usize = 32 * 1024;

pub(super) struct View {
    pub columns: Option<usize>,
    theme: Option<Theme>,
    cwd: PathBuf,
    since: Instant,
    pending: Vec<Running>,
    ids: RandomState,
    explored: Explored,
    edits: usize,
    added: usize,
    removed: usize,
    tools: usize,
    pub message: String,
    title: String,
}

struct Running {
    id: Option<u64>,
    name: String,
    label: Label,
    lines: Option<(usize, usize)>,
    since: Instant,
}

#[derive(Default)]
struct Explored {
    reads: usize,
    searches: usize,
    duration: Duration,
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Explored {
    fn label(&self) -> Option<String> {
        let mut counts = Vec::new();
        if self.reads != 0 {
            counts.push(count(self.reads, "read", "reads"));
        }
        if self.searches != 0 {
            counts.push(count(self.searches, "search", "searches"));
        }
        (!counts.is_empty()).then(|| format!("Explored  {}", counts.join(", ")))
    }
}

fn elapsed(duration: Duration) -> String {
    let s = duration.as_secs();
    if s == 0 {
        "<1s".into()
    } else if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m {:02}s", s / 60, s % 60)
    }
}

fn clipped(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut left = width - 1;
    let mut out = String::new();
    for g in text.graphemes(true) {
        let w = g.width();
        if w > left {
            break;
        }
        out.push_str(g);
        left -= w;
    }
    out.push('…');
    out
}

/// Measure the terminal cells before reflow. Only the SGR sequences emitted
/// by paint can occur here. Measuring individual Unicode scalars would move
/// the cursor too far up for emoji made of several joined code points.
pub(super) fn row_width(line: &str) -> usize {
    let mut parts = line.split('\x1b');
    let first = parts.next().unwrap_or("");
    if first.len() == line.len() {
        return line.width();
    }
    let mut plain = first.to_owned();
    for part in parts {
        if let Some((_, text)) = part.split_once('m') {
            plain.push_str(text);
        }
    }
    plain.width()
}

impl View {
    pub fn new() -> Self {
        Self {
            columns: None,
            theme: None,
            cwd: std::env::current_dir().unwrap_or_default(),
            since: Instant::now(),
            pending: Vec::new(),
            ids: RandomState::new(),
            explored: Explored::default(),
            tools: 0,
            edits: 0,
            added: 0,
            removed: 0,
            message: String::new(),
            title: String::new(),
        }
    }

    pub fn terminal(&mut self, width: usize) {
        self.columns = Some(width);
        self.theme = match Appearance::of_env(luned::theme::load().chosen()).look(None) {
            Look::Moonlight(scheme, contrast) => Some(Theme::of(scheme, contrast)),
            Look::Colourless => None,
        };
    }

    fn paint(&self, text: &str, hue: Hue, emphasis: &str) -> String {
        let Some(theme) = self.theme else {
            return text.to_owned();
        };
        let rgb = theme.hue(hue);
        format!(
            "\x1b[{emphasis}38;2;{};{};{}m{text}\x1b[0m",
            rgb.red, rgb.green, rgb.blue
        )
    }

    fn row(&self, left: &str, right: &str, hue: Hue, emphasis: &str) -> String {
        let width = self.columns.unwrap_or(100).saturating_sub(1).max(1);
        let right = clipped(right, width.saturating_sub(6));
        let left = clipped(left, width.saturating_sub(right.width() + 1));
        let gap = if self.columns.is_some() {
            width.saturating_sub(left.width() + right.width())
        } else {
            2
        };
        format!(
            "{}{}{}",
            self.paint(&left, hue, emphasis),
            " ".repeat(gap),
            self.paint(&right, Hue::Mute, "")
        )
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn header(&mut self, harness: Harness, stage: &str, subject: Option<&str>) -> String {
        let name = match harness {
            Harness::ClaudeCode => "Claude Code",
            Harness::Antigravity => "Antigravity",
            Harness::Pi => "pi",
            Harness::Codex => "Codex",
        };
        let work = subject
            .map(|s| {
                printable(s)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .or_else(|| {
                let folder = self.cwd.file_name()?.to_str()?;
                let number = folder
                    .strip_prefix("issue-")?
                    .parse::<std::num::NonZeroU32>()
                    .ok()?;
                Some(format!("#{number}"))
            });
        let stage = printable(stage)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut title = format!(" {}  {name} · {stage}", crate::icons::harness(harness));
        if let Some(work) = work {
            let _ = write!(title, " · {work}");
        }
        self.title = title;
        self.timed_title()
    }

    pub fn timed_title(&self) -> String {
        self.row(
            &self.title,
            &elapsed(self.since.elapsed()),
            Hue::Accent,
            "1;",
        )
    }

    pub fn log_location(&self, path: &Path) -> String {
        self.paint(&format!(" Details  {}", log_path(path)), Hue::Mute, "")
    }

    pub fn folded(&mut self) -> Option<String> {
        let explored = std::mem::take(&mut self.explored);
        Some(self.row(
            &format!("   {}", explored.label()?),
            &elapsed(explored.duration),
            Hue::Mute,
            "",
        ))
    }

    pub fn start(&mut self, call: &ToolCall) -> Option<String> {
        let label = Label::of(call, &self.cwd);
        let lost = if self.pending.len() == PENDING_MAX {
            Some(self.unfinished())
        } else {
            None
        };
        self.pending.push(Running {
            id: call.id.as_ref().map(|id| self.ids.hash_one(id)),
            name: bounded_label(&call.name),
            label,
            lines: call.lines,
            since: Instant::now(),
        });
        lost
    }

    pub fn unfinished(&mut self) -> String {
        let running = self.pending.remove(0);
        self.row(
            &format!("   ? {}", running.label.text),
            "result unavailable",
            Hue::Mute,
            "",
        )
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn end(&mut self, call: &ToolCall, outcome: &ToolOutcome) -> String {
        let id = call.id.as_ref().map(|id| self.ids.hash_one(id));
        let index = self.pending.iter().position(|r| {
            if id.is_some() {
                r.id == id
            } else {
                r.id.is_none() && (call.name.is_empty() || r.name == call.name)
            }
        });
        let pending = index.map(|i| self.pending.remove(i));
        let duration = outcome
            .duration
            .or_else(|| pending.as_ref().map(|r| r.since.elapsed()));
        let lines = call
            .lines
            .or_else(|| pending.as_ref().and_then(|r| r.lines));
        let label = if call.detail.is_none()
            && let Some(r) = pending
        {
            r.label
        } else {
            Label::of(call, &self.cwd)
        };
        let no_match = label.no_match_ok
            && outcome.exit == Some(1)
            && outcome.output.lines().all(|l| {
                l.trim().is_empty()
                    || super::reported_exit(l) == Some(1)
                    || l.trim() == "Command output:"
            });
        self.tools += 1;
        if (!outcome.failed || no_match)
            && matches!(label.activity, Activity::Read | Activity::Search)
        {
            match label.activity {
                Activity::Read => self.explored.reads += 1,
                _ => self.explored.searches += 1,
            }
            self.explored.duration = self
                .explored
                .duration
                .saturating_add(duration.unwrap_or_default());
            return String::new();
        }

        let mut result = self
            .folded()
            .map_or_else(String::new, |line| format!("{line}\n"));
        let mut meta = Vec::new();
        let (mark, hue) = if outcome.failed {
            if let Some(code) = outcome.exit {
                meta.push(format!("exit {code}"));
            }
            ("✗", Hue::Red)
        } else if label.activity == Activity::Edit {
            self.edits += 1;
            if let Some((a, d)) = lines {
                self.added += a;
                self.removed += d;
                meta.push(format!("+{a} −{d}"));
            }
            ("✎", Hue::Cyan)
        } else {
            ("✓", Hue::Green)
        };
        if let Some(d) = duration {
            meta.push(elapsed(d));
        }
        let text = if label.text.is_empty() {
            "Tool"
        } else {
            &label.text
        };
        let _ = writeln!(
            result,
            "{}",
            self.row(&format!("   {mark} {text}"), &meta.join(" · "), hue, "")
        );
        if outcome.failed {
            let last: Vec<_> = outcome
                .output
                .lines()
                .rev()
                .filter(|l| {
                    !l.trim().is_empty()
                        && super::reported_exit(l).is_none()
                        && l.trim() != "Command output:"
                })
                .take(3)
                .collect();
            for line in last.into_iter().rev() {
                let line = printable(line.trim()).replace('\t', " ");
                let line = clipped(&line, self.columns.unwrap_or(120).saturating_sub(8));
                let _ = writeln!(result, "       {}", self.paint(&line, Hue::Mute, ""));
            }
        }
        result
    }

    /// Only this suffix of the terminal is redrawn. Finished rows stay in scrollback.
    pub fn live(&self, rows: usize) -> Vec<String> {
        let limit = (rows / 2).clamp(1, 10);
        let spinner = ["⠋", "⠙", "⠹", "⠸"][(self.since.elapsed().as_millis() / 250 % 4) as usize];
        let mut lines = Vec::new();
        if !self.message.is_empty() {
            let markdown = self.markdown(&self.message);
            let tail: Vec<_> = markdown
                .trim_end_matches('\n')
                .lines()
                .rev()
                .take(limit)
                .collect();
            return tail.into_iter().rev().map(str::to_owned).collect();
        }
        let capacity = limit.saturating_sub(1).max(1);
        let hidden = self.pending.len().saturating_sub(capacity);
        if let Some(label) = self.explored.label() {
            lines.push(self.row(
                &format!("   {label}"),
                &elapsed(self.explored.duration),
                Hue::Mute,
                "",
            ));
        }
        for run in self.pending.iter().skip(hidden) {
            lines.push(self.row(
                &format!("   {spinner} {}", run.label.text),
                &elapsed(run.since.elapsed()),
                Hue::Blue,
                "",
            ));
        }
        let status = if hidden == 0 {
            "Working".to_owned()
        } else {
            format!("Working · {hidden} more running")
        };
        lines.push(self.row(
            &format!(" {status}"),
            &elapsed(self.since.elapsed()),
            Hue::Mute,
            "",
        ));
        lines
    }

    pub fn ending(&self, status: &str) -> String {
        let tools = count(self.tools, "call", "calls");
        let edits = if self.edits == 0 {
            String::new()
        } else {
            format!(" · {}", count(self.edits, "edit", "edits"))
        };
        let lines = if self.added + self.removed == 0 {
            String::new()
        } else {
            format!(" (+{} −{})", self.added, self.removed)
        };
        let hue = if status == "Completed" {
            Hue::Green
        } else {
            Hue::Red
        };
        self.row(
            &format!(" {status} · {tools}{edits}{lines}"),
            &elapsed(self.since.elapsed()),
            hue,
            "1;",
        )
    }

    pub fn markdown(&self, source: &str) -> String {
        let mut body = String::new();
        let mut lists = Vec::new();
        let mut strong = 0usize;
        let mut emphasis = 0usize;
        let mut code = false;
        let mut link = None;
        for event in Parser::new(source) {
            match event {
                Event::Start(Tag::Strong | Tag::Heading { .. }) => strong += 1,
                Event::End(TagEnd::Strong) => strong -= 1,
                Event::End(TagEnd::Heading(_)) => {
                    strong -= 1;
                    body.push_str("\n\n");
                }
                Event::Start(Tag::Emphasis) => emphasis += 1,
                Event::End(TagEnd::Emphasis) => emphasis -= 1,
                Event::Start(Tag::CodeBlock(_)) => code = true,
                Event::End(TagEnd::CodeBlock) => {
                    code = false;
                    body.push('\n');
                }
                Event::Start(Tag::Link { dest_url, .. }) => link = Some((dest_url, body.len())),
                Event::End(TagEnd::Link) => {
                    if let Some((url, start)) = link.take()
                        && (url.starts_with("http://") || url.starts_with("https://"))
                    {
                        let url = printable(&url);
                        if !body[start..].contains(url.as_ref()) {
                            let _ = write!(body, " ({url})");
                        }
                    }
                }
                Event::Start(Tag::List(start)) => lists.push(start),
                Event::End(TagEnd::List(_)) => {
                    lists.pop();
                    if lists.is_empty() {
                        body.push('\n');
                    }
                }
                Event::Start(Tag::Item) => {
                    if !body.is_empty() && !body.ends_with('\n') {
                        body.push('\n');
                    }
                    body.push_str(&"  ".repeat(lists.len().saturating_sub(1).min(8)));
                    if let Some(Some(n)) = lists.last_mut() {
                        let _ = write!(body, "{n}. ");
                        *n = n.saturating_add(1);
                    } else {
                        body.push_str("• ");
                    }
                }
                Event::Start(Tag::BlockQuote(_)) => body.push_str("│ "),
                Event::End(TagEnd::Item | TagEnd::BlockQuote(_)) | Event::HardBreak => {
                    body.push('\n');
                }
                Event::End(TagEnd::Paragraph) => body.push_str("\n\n"),
                Event::SoftBreak => body.push(' '),
                Event::Code(s) => body.push_str(&self.paint(&printable(&s), Hue::Cyan, "")),
                Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => {
                    let s = printable(&s).replace('\t', "    ");
                    if code || link.is_some() {
                        body.push_str(&self.paint(
                            &s,
                            Hue::Cyan,
                            if link.is_some() { "4;" } else { "" },
                        ));
                    } else if strong != 0 || emphasis != 0 {
                        body.push_str(&self.paint(
                            &s,
                            Hue::Accent,
                            if strong != 0 { "1;" } else { "3;" },
                        ));
                    } else {
                        body.push_str(&s);
                    }
                }
                Event::Rule => body.push_str("────\n"),
                _ => {}
            }
        }
        let mut out = String::from("\n");
        for line in body.trim_end().lines() {
            if let Some(width) = self.columns {
                for part in textwrap::wrap(line, width.saturating_sub(3).max(1)) {
                    let _ = writeln!(out, " {part}");
                }
            } else {
                let _ = writeln!(out, " {line}");
            }
        }
        out.push('\n');
        out
    }
}

pub(super) fn log_path(path: &Path) -> String {
    printable(&path.display().to_string()).replace(['\n', '\t'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_runs_fold_across_parallel_calls_and_stop_at_significant_work() {
        let mut view = View::new();
        for i in 0..50 {
            let cmd = if i % 2 == 0 {
                "cat a.rs"
            } else {
                "rg absent src"
            };
            let call = ToolCall::new(None, "bash", Some(cmd));
            view.start(&call);
            let outcome = ToolOutcome::new(i % 2 != 0, Some(i % 2), String::new());
            assert_eq!(view.end(&call, &outcome), "");
        }
        let build = ToolCall::new(Some("a"), "bash", Some("cargo build"));
        let search = ToolCall::new(Some("b"), "bash", Some("rg broken src"));
        view.start(&build);
        view.start(&search);
        let live = view.live(24).join("\n");
        assert!(live.contains("cargo build") && live.contains("rg broken src"));
        let failed = view.end(
            &ToolCall::new(Some("b"), "", None),
            &ToolOutcome::new(true, Some(2), "context\nfirst\nsecond\nreason".into()),
        );
        assert!(failed.contains("25 reads, 25 searches"), "{failed}");
        assert!(
            failed.contains("✗ rg broken src")
                && failed.contains("exit 2")
                && failed.contains("reason")
        );
        assert!(!failed.contains("context"));
        assert!(
            view.end(&ToolCall::new(Some("a"), "", None), &ToolOutcome::default())
                .contains("✓ cargo build")
        );
        assert!(!view.has_pending());
    }

    #[test]
    fn an_applied_diff_wins_over_the_requested_edit_and_survives_in_the_summary() {
        let mut view = View::new();
        let mut edit = ToolCall::new(Some("1"), "Edit", Some("src/lib.rs"));
        edit.lines = Some((8, 7));
        view.start(&edit);
        let mut done = ToolCall::new(Some("1"), "", None);
        done.lines = Some((3, 2));
        let shown = view.end(&done, &ToolOutcome::default());
        assert!(
            shown.contains("✎ src/lib.rs") && shown.contains("+3 −2"),
            "{shown}"
        );
        assert!(view.ending("Completed").contains("1 edit (+3 −2)"));
    }

    #[test]
    fn typed_markdown_is_sanitized_after_entity_decoding_and_wraps_at_words() {
        let mut view = View::new();
        view.columns = Some(21);
        let shown = view.markdown("## Heading\n\n- **A bold phrase** and `a token`\n\n&#27;]52;evil\n\n```rs\n  let a = 2;\n```");
        assert!(!shown.contains(['#', '*', '`', '\x1b']), "{shown}");
        assert!(shown.contains("• A bold phrase\n and a token"), "{shown}");
        assert!(shown.contains("   let a = 2;"), "{shown}");
    }

    #[test]
    fn styling_and_joined_unicode_do_not_add_cursor_rows() {
        assert_eq!(row_width("👩‍💻"), 2);
        assert_eq!(row_width("\x1b[38;2;1;2;3m👩‍💻\x1b[0m"), 2);
    }
}
