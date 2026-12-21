use std::collections::VecDeque;
use std::fmt::Write as _;
use std::hash::{BuildHasher as _, RandomState};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lune_domain::agent::Harness;
use lune_domain::flows::LogTone;
use lune_protocol::moonlight::{Hue, Theme};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use super::tool::{Activity, Label, ToolCall, ToolOutcome, bounded_label};
use super::{printable, truncate_utf8};
use crate::moonlight::{Appearance, Look};

const PENDING_MAX: usize = 128;
pub(crate) const MESSAGE_BYTES: usize = 32 * 1024;
const FAILURE_LINE_WIDTH_MAX: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Ink {
    Heading,
    Quiet,
    Good,
    Edited,
    Failed,
    EndedWell,
    EndedBadly,
}

impl Ink {
    const fn look(self) -> (Hue, &'static str) {
        match self {
            Ink::Heading => (Hue::Accent, "1;"),
            Ink::Quiet => (Hue::Mute, ""),
            Ink::Good => (Hue::Green, ""),
            Ink::Edited => (Hue::Cyan, ""),
            Ink::Failed => (Hue::Red, ""),
            Ink::EndedWell => (Hue::Green, "1;"),
            Ink::EndedBadly => (Hue::Red, "1;"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Row {
    pub left: String,
    pub right: String,
    pub ink: Ink,
}

impl Row {
    fn new(left: String, right: String, ink: Ink) -> Row {
        Row { left, right, ink }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Shown {
    Blank,
    Row(Row),
    Message(String),
    Plain(String),
    Said { tone: LogTone, said: String },
}

pub(crate) struct View {
    pub columns: Option<usize>,
    theme: Option<Theme>,
    reduced_motion: bool,
    cwd: PathBuf,
    since: Instant,
    pending: VecDeque<Running>,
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
    detail_hash: Option<u64>,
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

fn one_line(text: &str) -> String {
    printable(text).replace(['\n', '\t'], " ")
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

pub(super) fn terminal_size() -> (u16, u16) {
    rustix::termios::tcgetwinsize(std::io::stdout()).map_or((80, 24), |size| {
        (
            if size.ws_col == 0 { 80 } else { size.ws_col },
            if size.ws_row == 0 { 24 } else { size.ws_row },
        )
    })
}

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
            reduced_motion: false,
            cwd: std::env::current_dir().unwrap_or_default(),
            since: Instant::now(),
            pending: VecDeque::new(),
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
        self.reduced_motion = luned::accessibility::load().config().reduced_motion;
    }

    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
    }

    pub const fn reduced_motion(&self) -> bool {
        self.reduced_motion
    }

    pub fn terminal_here(&mut self) {
        self.terminal(usize::from(terminal_size().0));
    }

    pub fn check_width(&mut self) {
        if self.columns.is_some() {
            self.columns = Some(usize::from(terminal_size().0));
        }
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
        if right.is_empty() {
            return self.paint(&clipped(left, width), hue, emphasis);
        }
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

    pub fn text(&self, row: &Row) -> String {
        let (hue, emphasis) = row.ink.look();
        self.row(&one_line(&row.left), &one_line(&row.right), hue, emphasis)
    }

    pub fn shown(&self, shown: &Shown) -> String {
        match shown {
            Shown::Blank => "\n".to_owned(),
            Shown::Row(row) => format!("{}\n", self.text(row)),
            Shown::Message(source) => self.markdown(truncate_utf8(source, MESSAGE_BYTES)),
            Shown::Plain(text) => format!("{}\n", printable(text).replace('\t', "    ")),
            Shown::Said { tone, said } => self.said(*tone, said),
        }
    }

    fn said(&self, tone: LogTone, said: &str) -> String {
        let (mark, hue, emphasis) = match tone {
            LogTone::Working => ("›", Hue::Blue, ""),
            LogTone::Waiting => ("◦", Hue::Yellow, ""),
            LogTone::NeedsYou => ("!", Hue::Peach, "1;"),
            LogTone::Done => ("✓", Hue::Green, "1;"),
        };
        let said = one_line(said);
        let width = self.columns.unwrap_or(usize::MAX).saturating_sub(4).max(1);
        let mut out = String::new();
        for (at, part) in textwrap::wrap(&said, width).iter().enumerate() {
            let lead = if at == 0 { mark } else { " " };
            let _ = writeln!(
                out,
                " {} {}",
                self.paint(lead, hue, emphasis),
                self.paint(part, hue, "")
            );
        }
        out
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

    pub fn folded(&mut self) -> Option<Row> {
        let explored = std::mem::take(&mut self.explored);
        Some(Row::new(
            format!("   {}", explored.label()?),
            elapsed(explored.duration),
            Ink::Quiet,
        ))
    }

    pub fn start(&mut self, call: &ToolCall) -> Option<Row> {
        let label = Label::new(&call.name, call.detail.as_deref(), &self.cwd);
        let id = call.id.as_ref().map(|id| self.ids.hash_one(id));
        let detail_hash = call.detail.as_ref().map(|detail| self.ids.hash_one(detail));
        if id.is_some()
            && let Some(running) = self.pending.iter_mut().find(|r| r.id == id)
        {
            if call.detail.is_some() {
                running.label = label;
                running.name = bounded_label(&call.name);
                running.detail_hash = detail_hash;
            }
            running.lines = call.lines.or(running.lines);
            return None;
        }
        let lost = if self.pending.len() == PENDING_MAX {
            self.unfinished()
        } else {
            None
        };
        assert!(self.pending.len() < PENDING_MAX);
        self.pending.push_back(Running {
            id,
            name: bounded_label(&call.name),
            detail_hash,
            label,
            lines: call.lines,
            since: Instant::now(),
        });
        lost
    }

    pub fn unfinished(&mut self) -> Option<Row> {
        let running = self.pending.pop_front()?;
        Some(Row::new(
            format!("   ? {}", running.label.text),
            "result unavailable".to_owned(),
            Ink::Quiet,
        ))
    }

    pub fn end(&mut self, call: &ToolCall, outcome: &ToolOutcome) -> Vec<Row> {
        let id = call.id.as_ref().map(|id| self.ids.hash_one(id));
        let detail_hash = call.detail.as_ref().map(|detail| self.ids.hash_one(detail));
        let mut candidates = self.pending.iter().enumerate().filter(|(_, running)| {
            running.id == id
                && (id.is_some()
                    || ((call.name.is_empty() || running.name == call.name)
                        && (detail_hash.is_none()
                            || running.detail_hash.is_none()
                            || running.detail_hash == detail_hash)))
        });
        let index = candidates
            .next()
            .map(|(i, _)| i)
            .filter(|_| candidates.next().is_none());
        let pending = index.and_then(|i| self.pending.remove(i));
        let duration = outcome
            .duration
            .or_else(|| pending.as_ref().map(|r| r.since.elapsed()));
        let lines = call
            .lines
            .or_else(|| pending.as_ref().and_then(|r| r.lines));
        let label = match pending {
            Some(run) if call.detail.is_none() => run.label,
            Some(run) if call.name.is_empty() => {
                Label::new(&run.name, call.detail.as_deref(), &self.cwd)
            }
            _ => Label::new(&call.name, call.detail.as_deref(), &self.cwd),
        };
        let no_match = matches!(
            label.activity,
            Activity::Search {
                no_match_exit_one: true
            }
        ) && outcome.exit == Some(1)
            && outcome.output.lines().all(|l| {
                l.trim().is_empty()
                    || super::reported_exit(l) == Some(1)
                    || l.trim() == "Command output:"
            });
        self.tools += 1;
        if (!outcome.failed() || no_match)
            && matches!(label.activity, Activity::Read | Activity::Search { .. })
        {
            match label.activity {
                Activity::Read => self.explored.reads += 1,
                _ => self.explored.searches += 1,
            }
            self.explored.duration = self
                .explored
                .duration
                .saturating_add(duration.unwrap_or_default());
            return Vec::new();
        }

        let mut result: Vec<Row> = self.folded().into_iter().collect();
        let mut meta = Vec::new();
        let (mark, ink) = if outcome.failed() {
            if let Some(code) = outcome.exit {
                meta.push(format!("exit {code}"));
            }
            ("✗", Ink::Failed)
        } else if label.activity == Activity::Edit {
            self.edits += 1;
            if let Some((a, d)) = lines {
                self.added += a;
                self.removed += d;
                meta.push(format!("+{a} −{d}"));
            }
            ("✎", Ink::Edited)
        } else {
            ("✓", Ink::Good)
        };
        if let Some(d) = duration {
            meta.push(elapsed(d));
        }
        let text = if label.text.is_empty() {
            "Tool"
        } else {
            &label.text
        };
        result.push(Row::new(format!("   {mark} {text}"), meta.join(" · "), ink));
        if outcome.failed() {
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
                let line = clipped(&line, FAILURE_LINE_WIDTH_MAX);
                result.push(Row::new(
                    format!("       {line}"),
                    String::new(),
                    Ink::Quiet,
                ));
            }
        }
        result
    }

    pub fn live(&self, rows: usize) -> Vec<String> {
        let limit = (rows / 2).clamp(1, 10);
        let spinner = if self.reduced_motion {
            crate::sidebar::SpinnerFrame::REST.glyph()
        } else {
            ["⠋", "⠙", "⠹", "⠸"][(self.since.elapsed().as_millis() / 250 % 4) as usize]
        };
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
        let show_explored = limit > 1 && (self.pending.is_empty() || limit > 2);
        let explored = show_explored.then(|| self.explored.label()).flatten();
        let capacity = limit - 1 - usize::from(explored.is_some());
        let hidden = self.pending.len().saturating_sub(capacity);
        if let Some(label) = explored {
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

    pub fn ending(&self, status: &str) -> Row {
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
        let ink = if status == "Completed" {
            Ink::EndedWell
        } else {
            Ink::EndedBadly
        };
        Row::new(
            format!(" {status} · {tools}{edits}{lines}"),
            elapsed(self.since.elapsed()),
            ink,
        )
    }

    pub fn markdown(&self, source: &str) -> String {
        assert!(source.len() <= MESSAGE_BYTES);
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
                Event::Code(s) => {
                    body.push_str(&self.paint(&printable(&s).replace('\t', "    "), Hue::Cyan, ""));
                }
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

    fn texts(view: &View, rows: &[Row]) -> String {
        let texts = rows.iter().map(|row| view.text(row));
        texts.collect::<Vec<_>>().join("\n")
    }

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
            assert_eq!(view.end(&call, &outcome), Vec::new());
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
        let failed = texts(&view, &failed);
        assert!(failed.contains("25 reads, 25 searches"), "{failed}");
        assert!(
            failed.contains("✗ rg broken src")
                && failed.contains("exit 2")
                && failed.contains("reason")
        );
        assert!(!failed.contains("context"));
        let done = view.end(&ToolCall::new(Some("a"), "", None), &ToolOutcome::default());
        assert!(texts(&view, &done).contains("✓ cargo build"));
        assert!(view.pending.is_empty());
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
        let shown = texts(&view, &shown);
        assert!(
            shown.contains("✎ src/lib.rs") && shown.contains("+3 −2"),
            "{shown}"
        );
        assert!(view.ending("Completed").left.contains("1 edit (+3 −2)"));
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

    #[test]
    fn a_short_view_leaves_room_for_the_status_and_refines_a_call_in_place() {
        let mut view = View::new();
        let read = ToolCall::new(None, "read", Some("README"));
        view.end(&read, &ToolOutcome::default());
        view.start(&ToolCall::new(Some("1"), "bash", None));
        view.start(&ToolCall::new(Some("1"), "bash", Some("cargo build")));
        let live = view.live(1);
        assert_eq!(live.len(), 1);
        assert!(live[0].contains("1 more running"));
        let finished = view.end(&ToolCall::new(Some("1"), "", None), &ToolOutcome::default());
        let finished = texts(&view, &finished);
        assert!(finished.contains("✓ cargo build"), "{finished}");
        assert!(view.unfinished().is_none());
    }

    #[test]
    fn an_anonymous_failure_is_never_attributed_to_an_arbitrary_parallel_call() {
        let mut view = View::new();
        view.start(&ToolCall::new(None, "bash", Some("cargo build")));
        view.start(&ToolCall::new(None, "bash", Some("cargo test")));
        let failed = view.end(
            &ToolCall::new(None, "bash", None),
            &ToolOutcome::new(false, Some(2), "reason".into()),
        );
        let output = texts(&view, &failed);
        assert!(
            output.contains("✗ bash") && output.contains("exit 2"),
            "{output}"
        );
        assert!(!output.contains("cargo"), "{output}");
        let identified = view.end(
            &ToolCall::new(None, "bash", Some("cargo test")),
            &ToolOutcome::default(),
        );
        let identified = texts(&view, &identified);
        assert!(identified.contains("✓ cargo test") && view.pending.len() == 1);
    }

    #[test]
    fn live_spinner_stays_at_rest_when_reduced_motion_is_enabled() {
        let mut view = View::new();
        view.start(&ToolCall::new(Some("1"), "bash", Some("cargo test")));
        let offsets = [50, 300, 550, 800];
        let expected_motion = ["⠋", "⠙", "⠹", "⠸"];

        assert!(!view.reduced_motion());
        for (offset, glyph) in offsets.iter().zip(expected_motion) {
            view.since = Instant::now()
                .checked_sub(Duration::from_millis(*offset))
                .expect("monotonic clock is past one second");
            let live = view.live(24).join("\n");
            assert!(
                live.contains(&format!("   {glyph} cargo test")),
                "expected {glyph} at {offset}ms: {live}"
            );
        }

        view.set_reduced_motion(true);
        assert!(view.reduced_motion());
        let rest = crate::sidebar::SpinnerFrame::REST.glyph();
        for offset in offsets {
            view.since = Instant::now()
                .checked_sub(Duration::from_millis(offset))
                .expect("monotonic clock is past one second");
            let live = view.live(24).join("\n");
            assert!(
                live.contains(&format!("   {rest} cargo test")),
                "expected static {rest} at {offset}ms: {live}"
            );
        }
    }
}
