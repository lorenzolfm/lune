use crate::ship::KeptLog;

use super::view::{Row, Shown, terminal_size};
use super::{
    OUTPUT_BYTES_MAX, OUTPUT_CUT, STOP_POLL, ToolCall, ToolOutcome, printable, truncate_utf8, view,
};
use lune_domain::agent::Harness;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const REDUCED_MOTION_POLL: Duration = Duration::from_secs(1);
const ACCESSIBILITY_REFRESH: Duration = Duration::from_secs(5);

const _: () = assert!(REDUCED_MOTION_POLL.as_millis() > STOP_POLL.as_millis());
const _: () = assert!(ACCESSIBILITY_REFRESH.as_millis() >= REDUCED_MOTION_POLL.as_millis());

struct KeptOutput {
    file: fs::File,
    path: PathBuf,
    room_bytes: usize,
}

enum Room {
    Left,
    Full,
}

impl KeptOutput {
    fn create(path: &Path) -> io::Result<KeptOutput> {
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(path)?;
        let metadata = file.metadata()?;
        if metadata.is_file() {
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                file.set_permissions(fs::Permissions::from_mode(mode & !0o077))?;
            }
            file.set_len(0)?;
        }
        Ok(KeptOutput {
            file,
            path: path.to_path_buf(),
            room_bytes: OUTPUT_BYTES_MAX - OUTPUT_CUT.len(),
        })
    }

    fn keep(&mut self, text: &str) -> io::Result<Room> {
        assert!(self.room_bytes <= OUTPUT_BYTES_MAX - OUTPUT_CUT.len());
        assert!(
            !text.contains('\x1b'),
            "the kept output holds no escapes, as the terminal's text does not"
        );
        if text.len() <= self.room_bytes {
            self.file.write_all(text.as_bytes())?;
            self.room_bytes -= text.len();
            return Ok(Room::Left);
        }
        let fits = truncate_utf8(text, self.room_bytes);
        self.file.write_all(fits.as_bytes())?;
        self.file.write_all(OUTPUT_CUT.as_bytes())?;
        self.room_bytes = 0;
        Ok(Room::Full)
    }
}

struct KeptText {
    output: KeptOutput,
    mid_line: bool,
}

pub(super) struct Renderer<W: Write> {
    out: W,
    kept: Option<KeptOutput>,
    kept_text: Option<KeptText>,
    view: view::View,
    live_widths: Vec<usize>,
    header_offset: Option<(usize, usize)>,
    last_draw: Option<Instant>,
    last_accessibility_check: Instant,
    log_requested: bool,
    streamed_delta: bool,
    assistant_spoke_since_tool: bool,
    failed: Option<io::Error>,
    ship: Option<KeptLog>,
}

impl<W: Write> Renderer<W> {
    pub(super) fn new(out: W) -> Renderer<W> {
        Renderer {
            ship: None,
            out,
            kept: None,
            kept_text: None,
            view: view::View::new(),
            live_widths: Vec::new(),
            header_offset: None,
            last_draw: None,
            last_accessibility_check: Instant::now(),
            log_requested: false,
            streamed_delta: false,
            assistant_spoke_since_tool: false,
            failed: None,
        }
    }

    pub(super) fn terminal(&mut self) {
        self.view.terminal_here();
        self.view.reduced_motion = luned::accessibility::load().config().reduced_motion;
        self.last_accessibility_check = Instant::now();
    }

    pub(super) fn check_size(&mut self) {
        if self.view.columns.is_some() {
            let (width, height) = terminal_size();
            self.resize(width, height);
        }
    }

    fn resize(&mut self, width: u16, height: u16) {
        if self.view.columns != Some(usize::from(width)) {
            self.erase_live(width, height);
            self.header_offset = None;
            self.view.columns = Some(usize::from(width));
        }
    }

    pub(super) fn keep_in_ship(&mut self, log: KeptLog) {
        assert!(self.ship.is_none(), "a step belongs to one ship");
        self.ship = Some(log);
    }

    fn print(&mut self, shown: &Shown) {
        self.show(&self.view.shown(shown));
        self.ship_keeps(shown);
    }

    fn print_row(&mut self, row: Row) {
        self.print(&Shown::Row(row));
    }

    fn ship_keeps(&mut self, shown: &Shown) {
        let Some(ship) = &mut self.ship else {
            return;
        };
        if let Err(error) = ship.keep(shown) {
            self.ship = None;
            let lost = format!("lune _step: the ship's log keeps no more: {error}\n");
            self.show(&printable(&lost));
        }
    }

    pub(super) fn heading(&mut self, harness: Harness, stage: &str, subject: Option<&str>) {
        if self.ship.is_some() {
            self.print(&Shown::Blank);
        }
        let title = self.view.header(harness, stage, subject);
        self.header_offset = self.view.columns.map(|w| (w, 0));
        self.show(&format!("{title}\n"));
        self.ship_keeps(&Shown::Row(Row {
            left: self.view.title().to_owned(),
            right: String::new(),
            ink: view::Ink::Heading,
        }));
        self.log(&format!("{}\n", self.view.title()));
        self.show_log_path();
    }

    pub(super) fn keep_in(&mut self, path: &Path) {
        assert!(self.kept.is_none(), "a step keeps its output in one file");
        match KeptOutput::create(path) {
            Ok(kept) => {
                self.log_requested = true;
                self.kept = Some(kept);
            }
            Err(error) => self.note(&format!(
                "lune _step: the output is not kept in {}: {error}",
                path.display()
            )),
        }
    }

    pub(super) fn keep_text_in(&mut self, path: &Path) {
        assert!(
            self.kept_text.is_none(),
            "a step keeps its text output in one file"
        );
        if let Some(kept) = &self.kept {
            assert_ne!(
                kept.path, path,
                "output_file and text_out must not target the same file"
            );
        }
        match KeptOutput::create(path) {
            Ok(output) => {
                self.kept_text = Some(KeptText {
                    output,
                    mid_line: false,
                });
            }
            Err(error) => self.note(&format!(
                "lune _step: the text output is not kept in {}: {error}",
                path.display()
            )),
        }
    }

    fn discard_kept_text(&mut self, why: &str) {
        let Some(kept) = self.kept_text.take() else {
            return;
        };
        let path = kept.output.path;
        let remove_note = match fs::remove_file(&path) {
            Ok(()) => String::new(),
            Err(remove_error) if remove_error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(remove_error) => format!(" (cleanup failed: {remove_error})"),
        };
        self.show(&format!(
            "lune _step: {} {why}{remove_note}\n",
            view::log_path(&path)
        ));
    }

    fn keep_text(&mut self, text: &str) {
        if self.kept_text.is_none() {
            return;
        }
        let shown = printable(text);
        assert!(
            !shown.contains('\x1b'),
            "kept text holds no terminal escapes"
        );
        let outcome = self
            .kept_text
            .as_mut()
            .expect("kept_text checked present")
            .output
            .keep(&shown);
        match outcome {
            Ok(Room::Left) => {
                if let Some(last) = shown.chars().next_back()
                    && let Some(kept) = self.kept_text.as_mut()
                {
                    kept.mid_line = last != '\n';
                }
            }
            Ok(Room::Full) => {
                self.discard_kept_text("reached the output limit; discarding truncated text");
            }
            Err(error) => {
                self.discard_kept_text(&format!("keeps no more text output: {error}"));
            }
        }
    }

    fn end_kept_text_line(&mut self) {
        if self.kept_text.as_ref().is_some_and(|kept| kept.mid_line) {
            self.keep_text("\n");
        }
        assert!(self.kept_text.as_ref().is_none_or(|kept| !kept.mid_line));
    }

    fn keep(&mut self, shown: &str) -> Option<String> {
        let kept = self.kept.as_mut()?;
        match kept.keep(shown) {
            Ok(Room::Left) => None,
            Ok(Room::Full) => {
                self.kept = None;
                None
            }
            Err(error) => {
                let lost = format!(
                    "lune _step: {} keeps no more of the output: {error}",
                    kept.path.display()
                );
                self.kept = None;
                Some(lost)
            }
        }
    }

    pub(super) fn failure(&mut self) -> Result<(), String> {
        match self.failed.take() {
            Some(error) => Err(format!("the step's terminal could not be written: {error}")),
            None => Ok(()),
        }
    }

    fn written(&mut self, written: io::Result<()>) {
        if let Err(error) = written
            && self.failed.is_none()
        {
            self.failed = Some(error);
        }
    }

    pub(super) fn raw(&mut self, sequence: &str) {
        if self.view.columns.is_some() {
            self.write(sequence);
        }
    }

    fn write(&mut self, text: &str) {
        let result = self
            .out
            .write_all(text.as_bytes())
            .and_then(|()| self.out.flush());
        self.written(result);
    }

    fn clear_live(&mut self) {
        if self.live_widths.is_empty() {
            return;
        }
        let (width, height) = terminal_size();
        self.erase_live(width, height);
    }

    fn erase_live(&mut self, width: u16, height: u16) {
        if self.live_widths.is_empty() {
            return;
        }
        self.invalidate_reduced_motion_draw();
        let physical = self
            .live_widths
            .drain(..)
            .map(|n| n.div_ceil(usize::from(width)).max(1))
            .sum::<usize>();
        let up = physical.min(usize::from(height)).saturating_sub(1);
        if up == 0 {
            self.write("\r\x1b[J");
        } else {
            self.write(&format!("\r\x1b[{up}A\x1b[J"));
        }
    }

    fn invalidate_reduced_motion_draw(&mut self) {
        if self.view.reduced_motion {
            self.last_draw = None;
        }
    }

    pub(super) fn tick(&mut self) {
        self.tick_at(Instant::now(), terminal_size, || {
            luned::accessibility::load().config().reduced_motion
        });
    }

    fn tick_at(
        &mut self,
        now: Instant,
        size: impl FnOnce() -> (u16, u16),
        reduced_motion: impl FnOnce() -> bool,
    ) {
        if self.view.columns.is_none() {
            return;
        }
        if now.duration_since(self.last_accessibility_check) >= ACCESSIBILITY_REFRESH {
            self.last_accessibility_check = now;
            let reduced = reduced_motion();
            if reduced != self.view.reduced_motion {
                self.view.reduced_motion = reduced;
                self.last_draw = None;
            }
        }
        let poll = if self.view.reduced_motion && !self.live_widths.is_empty() {
            REDUCED_MOTION_POLL
        } else {
            STOP_POLL
        };
        if self
            .last_draw
            .is_some_and(|last| now.duration_since(last) < poll)
        {
            return;
        }
        let (width, height) = size();
        self.draw_live(width, height, now);
    }

    fn draw_live(&mut self, width: u16, height: u16, now: Instant) {
        self.erase_live(width, height);
        self.view.columns = Some(usize::from(width));
        let lines = self.view.live(usize::from(height), now);
        assert!(lines.len() <= usize::from(height));
        self.live_widths = lines.iter().map(|line| view::row_width(line)).collect();
        self.refresh_heading(width, height, lines.len());
        self.write(&lines.join("\n"));
        self.last_draw = Some(now);
    }

    fn refresh_heading(&mut self, width: u16, height: u16, live_rows: usize) {
        let Some((original_width, up)) = self.header_offset else {
            return;
        };
        if original_width != usize::from(width) || up + live_rows > usize::from(height) {
            self.header_offset = None;
        } else if up > 0 {
            let title = self.view.timed_title();
            self.write(&format!("\x1b[{up}F{title}\x1b[{up}E"));
        }
    }

    fn show(&mut self, shown: &str) {
        self.clear_live();
        if let Some((width, up)) = &mut self.header_offset {
            *up += shown
                .lines()
                .map(|line| view::row_width(line).div_ceil(*width).max(1))
                .sum::<usize>();
        }
        self.write(shown);
    }

    fn log(&mut self, detail: &str) {
        if let Some(lost) = self.keep(&printable(detail)) {
            self.show(&format!("{}\n", printable(&lost)));
        }
    }

    fn ensure_log(&mut self) {
        if self.log_requested {
            return;
        }
        self.log_requested = true;
        match tempfile::Builder::new()
            .prefix("lune-step-")
            .suffix(".log")
            .tempfile()
            .and_then(|f| f.keep().map_err(|e| e.error))
        {
            Ok((file, path)) => {
                self.kept = Some(KeptOutput {
                    file,
                    path,
                    room_bytes: OUTPUT_BYTES_MAX - OUTPUT_CUT.len(),
                });
                self.show_log_path();
            }
            Err(error) => self.note(&format!("Could not keep tool detail: {error}")),
        }
    }

    fn flush_message(&mut self) {
        if !self.view.message.is_empty() {
            let source = std::mem::take(&mut self.view.message);
            self.print(&Shown::Message(source));
        }
    }

    fn append_message(&mut self, mut source: &str) {
        self.assistant_spoke_since_tool = true;
        self.flush_explored();
        while !source.is_empty() {
            let free = view::MESSAGE_BYTES - self.view.message.len();
            let part = truncate_utf8(source, free);
            self.view.message.push_str(part);
            source = &source[part.len()..];
            if !source.is_empty() || self.view.message.len() == view::MESSAGE_BYTES {
                self.flush_message();
            }
        }
    }

    fn flush_explored(&mut self) {
        if let Some(row) = self.view.folded() {
            self.print_row(row);
        }
    }

    pub(super) fn delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.log(delta);
        self.keep_text(delta);
        self.append_message(&printable(delta));
        self.streamed_delta = true;
    }

    pub(super) fn summary_if_silent(&mut self, summary: &str) {
        if !self.assistant_spoke_since_tool {
            self.block(summary);
        }
    }

    pub(super) fn block(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if !self.streamed_delta {
            self.end_kept_text_line();
            let mut line = text.to_owned();
            if !line.ends_with('\n') {
                line.push('\n');
            }
            self.keep_text(&line);
            self.log(&line);
            self.append_message(&printable(text));
        }
        self.break_message();
    }

    fn break_message(&mut self) {
        self.flush_message();
        if self.streamed_delta {
            self.log("\n");
        }
        self.streamed_delta = false;
        self.end_kept_text_line();
    }

    pub(super) fn start_tool(&mut self, call: &ToolCall) {
        self.break_message();
        self.assistant_spoke_since_tool = false;
        self.ensure_log();
        self.log(&format!(
            "▸ {} [{}]: {}\n",
            call.name,
            call.id.as_deref().unwrap_or(""),
            call.detail.as_deref().unwrap_or("")
        ));
        if let Some(lost) = self.view.start(call) {
            self.print_row(lost);
        }
        self.invalidate_reduced_motion_draw();
    }

    pub(super) fn end_tool(&mut self, call: &ToolCall, outcome: &ToolOutcome) {
        self.break_message();
        self.ensure_log();
        let status = if outcome.failed() { "failed" } else { "done" };
        let exit = outcome
            .exit
            .map_or_else(String::new, |n| format!(" (exit {n})"));
        self.log(&format!(
            "{} [{}] {status}{exit} {}\n{}\n",
            call.name,
            call.id.as_deref().unwrap_or(""),
            call.detail.as_deref().unwrap_or(""),
            outcome.output
        ));
        for row in self.view.end(call, outcome) {
            self.print_row(row);
        }
        self.invalidate_reduced_motion_draw();
    }

    pub(super) fn note(&mut self, note: &str) {
        self.break_message();
        self.flush_explored();
        let text = printable(note).into_owned();
        self.log(&format!("{text}\n"));
        self.print(&Shown::Plain(text));
    }

    pub(super) fn finish(&mut self) {
        self.check_size();
        self.break_message();
        self.flush_explored();
        self.clear_live();
        while let Some(row) = self.view.unfinished() {
            self.print_row(row);
        }
    }

    pub(super) fn ending(&mut self, status: &str) {
        self.finish();
        if self.view.columns.is_some() {
            let (width, height) = terminal_size();
            self.refresh_heading(width, height, 1);
        }
        self.print(&Shown::Blank);
        self.print_row(self.view.ending(status));
    }

    fn show_log_path(&mut self) {
        if let Some(log) = &self.kept {
            self.show(&format!("{}\n", self.view.log_location(&log.path)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_regular_logs_limit_access_before_keeping_tool_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let mut renderer = Renderer::new(Vec::new());
        renderer.keep_in(&path);
        renderer.log("new");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    }

    #[test]
    fn resizing_a_running_step_keeps_completed_rows_and_replaces_the_live_call() {
        use lune_mux::screen::{Screen, Size};
        let dir = tempfile::tempdir().unwrap();
        let mut renderer = Renderer::new(Vec::new());
        renderer.keep_in(&dir.path().join("step.log"));
        renderer.view.columns = Some(100);
        renderer.heading(Harness::Codex, "review", Some("#1319"));
        renderer.block("A permanent paragraph.");
        let call = ToolCall::new(
            Some("one"),
            "bash",
            Some("cargo test --package application --features integration -- --nocapture"),
        );
        renderer.start_tool(&call);
        renderer.draw_live(100, 15, Instant::now());

        let mut screen = Screen::new(Size::new(100, 15).unwrap(), 64 * 1024).unwrap();
        let drain = |renderer: &mut Renderer<Vec<u8>>, screen: &mut Screen| {
            let bytes = String::from_utf8(std::mem::take(&mut renderer.out)).unwrap();
            screen
                .write(bytes.replace('\n', "\r\n").as_bytes())
                .unwrap();
            screen.dumped_text().unwrap()
        };
        assert!(drain(&mut renderer, &mut screen).contains("--nocapture"));
        screen.resize(Size::new(60, 15).unwrap()).unwrap();
        renderer.draw_live(60, 15, Instant::now());
        let narrow = drain(&mut renderer, &mut screen);
        assert!(
            narrow.contains("A permanent paragraph.") && narrow.contains("cargo test"),
            "{narrow}"
        );
        screen.resize(Size::new(45, 15).unwrap()).unwrap();
        renderer.resize(45, 15);
        renderer.end_tool(&call, &ToolOutcome::default());
        let completed = std::str::from_utf8(&renderer.out)
            .unwrap()
            .split("   ✓ ")
            .nth(1)
            .unwrap();
        assert!(view::row_width(completed.lines().next().unwrap()) + "   ✓ ".chars().count() < 45);
        renderer.ending("Completed");
        let final_screen = drain(&mut renderer, &mut screen);
        assert_eq!(
            final_screen.matches("cargo test").count(),
            1,
            "{final_screen}"
        );
        assert!(
            final_screen.contains("✓ cargo test")
                && final_screen.contains("A permanent paragraph."),
            "{final_screen}"
        );
        assert!(!final_screen.contains("Working"), "{final_screen}");
    }

    #[test]
    fn the_kept_output_stops_at_its_bound_on_a_char_boundary_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output.txt");
        let mut renderer = Renderer::new(Vec::new());
        renderer.keep_in(&path);
        let chunk = "é".repeat(1000);
        let chunks = OUTPUT_BYTES_MAX / chunk.len() + 2;
        for _ in 0..chunks {
            renderer.log(&chunk);
        }
        renderer.note("after the bound");
        assert!(renderer.kept.is_none(), "a full file is let go");
        assert_eq!(renderer.failure(), Ok(()));

        let kept = fs::read_to_string(&path).unwrap();
        assert!(kept.len() <= OUTPUT_BYTES_MAX, "{}", kept.len());
        assert!(kept.len() > OUTPUT_BYTES_MAX - OUTPUT_CUT.len() - "é".len());
        assert!(kept.ends_with(OUTPUT_CUT));
        let shown = String::from_utf8(renderer.out).unwrap();
        assert_eq!(shown, "after the bound\n");
    }

    #[test]
    fn an_output_file_that_cannot_be_made_is_said_and_the_step_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("output.txt");
        let mut renderer = Renderer::new(Vec::new());
        renderer.keep_in(&path);
        assert!(renderer.kept.is_none());
        renderer.delta("after\n");
        renderer.finish();
        assert_eq!(renderer.failure(), Ok(()));

        let shown = String::from_utf8(renderer.out).unwrap();
        let said = format!("lune _step: the output is not kept in {}: ", path.display());
        assert!(shown.starts_with(&said), "{shown}");
        assert!(shown.contains(" after\n"), "{shown}");
        assert!(!path.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_output_file_that_stops_taking_writes_is_said_on_its_own_line() {
        let path = Path::new("/dev/full");
        let mut renderer = Renderer::new(Vec::new());
        renderer.keep_in(path);
        assert!(renderer.kept.is_some());
        renderer.delta("abc");
        assert!(renderer.kept.is_none(), "a file that failed is let go");
        renderer.delta("def\n");
        assert_eq!(renderer.failure(), Ok(()));

        renderer.finish();
        let shown = String::from_utf8(renderer.out).unwrap();
        assert!(
            shown
                .lines()
                .any(|l| l.starts_with("lune _step: /dev/full keeps no more of the output: ")),
            "{shown}"
        );
        assert!(shown.lines().any(|l| l == " abcdef"), "{shown}");
    }

    #[test]
    fn text_out_keeps_assistant_markdown_without_tool_or_note_chrome() {
        let dir = tempfile::tempdir().unwrap();
        let out_path = dir.path().join("output.txt");
        let text_path = dir.path().join("text.md");
        let mut terminal = Vec::new();
        {
            let mut renderer = Renderer::new(&mut terminal);
            renderer.keep_in(&out_path);
            renderer.keep_text_in(&text_path);
            renderer.note("═══ illegal-states (claude) ═══");
            renderer.start_tool(&ToolCall::new(None, "Read", Some("src/lib.rs")));
            renderer.delta("## Findings\n\n");
            renderer.delta("- `src/lib.rs:12`: missing invariant");
            renderer.block("## Findings\n\n- `src/lib.rs:12`: missing invariant");
            renderer.start_tool(&ToolCall::new(None, "Bash", Some("cargo test")));
            renderer.block("All checked.");
            renderer.finish();
        }
        let kept_all = fs::read_to_string(&out_path).unwrap();
        assert!(kept_all.contains("▸ Read []: src/lib.rs"), "{kept_all}");
        let kept_text = fs::read_to_string(&text_path).unwrap();
        assert_eq!(
            kept_text,
            "## Findings\n\n- `src/lib.rs:12`: missing invariant\nAll checked.\n"
        );
    }

    #[test]
    fn text_out_is_discarded_when_output_exceeds_byte_limit() {
        let dir = tempfile::tempdir().unwrap();
        let text_path = dir.path().join("text.md");
        let mut terminal = Vec::new();
        {
            let mut renderer = Renderer::new(&mut terminal);
            renderer.keep_text_in(&text_path);
            let big = "a".repeat(OUTPUT_BYTES_MAX + 16);
            renderer.block(&big);
            renderer.finish();
        }
        assert!(
            !text_path.exists(),
            "truncated text_out must be discarded so it is not promoted as a complete report"
        );
    }

    #[test]
    fn reduced_motion_throttles_live_redraws_while_drawing_new_tools_and_second_ticks() {
        let dir = tempfile::tempdir().unwrap();
        let mut renderer = Renderer::new(Vec::new());
        renderer.keep_in(&dir.path().join("step.log"));
        renderer.view.columns = Some(80);
        renderer.view.reduced_motion = true;
        renderer.start_tool(&ToolCall::new(Some("1"), "bash", Some("cargo check")));

        let start = renderer.last_accessibility_check;
        let size = || (80, 24);
        let early = || panic!("accessibility refresh before five seconds");
        renderer.tick_at(start, size, early);
        let first = String::from_utf8(std::mem::take(&mut renderer.out)).unwrap();
        assert!(first.contains("⠋ cargo check"), "{first}");
        assert_eq!(renderer.live_widths.len(), 2);

        let added_at = start + STOP_POLL;
        renderer.tick_at(added_at, size, early);
        assert_eq!(renderer.out.as_slice(), b"");

        renderer.start_tool(&ToolCall::new(Some("2"), "bash", Some("cargo test")));
        renderer.tick_at(added_at, size, early);
        let added = String::from_utf8(std::mem::take(&mut renderer.out)).unwrap();
        assert!(added.contains("⠋ cargo test"), "{added}");

        renderer.tick_at(added_at + Duration::from_millis(999), size, early);
        assert_eq!(renderer.out.as_slice(), b"");
        renderer.tick_at(added_at + Duration::from_secs(1), size, early);
        let second_tick = String::from_utf8(std::mem::take(&mut renderer.out)).unwrap();
        assert!(second_tick.contains("Working"), "{second_tick}");

        renderer.resize(60, 24);
        renderer.out.clear();
        renderer.tick_at(added_at + Duration::from_secs(1), || (60, 24), early);
        let resized = String::from_utf8(std::mem::take(&mut renderer.out)).unwrap();
        assert!(resized.contains("⠋ cargo test"), "{resized}");
    }

    #[test]
    fn motion_refresh_redraws_immediately_and_restores_the_normal_tool_cadence() {
        let dir = tempfile::tempdir().unwrap();
        let mut renderer = Renderer::new(Vec::new());
        renderer.keep_in(&dir.path().join("step.log"));
        let start = renderer.last_accessibility_check;
        let size = || (80, 24);
        let early = || panic!("unexpected accessibility read");
        let refresh = start + Duration::from_secs(5);
        let mut plain = Renderer::new(Vec::new());
        plain.tick_at(
            plain.last_accessibility_check + ACCESSIBILITY_REFRESH,
            size,
            early,
        );
        assert_eq!(plain.out.as_slice(), b"");

        renderer.view.columns = Some(80);
        renderer.tick_at(start + Duration::from_millis(4_999), size, early);
        assert_ne!(renderer.out.as_slice(), b"");
        renderer.out.clear();
        renderer.tick_at(refresh, size, || true);
        assert!(renderer.view.reduced_motion);
        assert_ne!(renderer.out.as_slice(), b"");

        let resume = refresh + Duration::from_secs(5);
        renderer.tick_at(refresh + Duration::from_millis(4_999), size, early);
        renderer.out.clear();
        renderer.tick_at(resume, size, || false);
        assert!(!renderer.view.reduced_motion);
        assert_ne!(renderer.out.as_slice(), b"");
        renderer.out.clear();

        renderer.start_tool(&ToolCall::new(Some("1"), "bash", Some("cargo check")));
        renderer.tick_at(resume + Duration::from_millis(249), size, early);
        assert_eq!(renderer.out.as_slice(), b"");
        renderer.tick_at(resume + Duration::from_millis(250), size, early);
        let live = String::from_utf8(renderer.out).unwrap();
        assert!(live.contains("cargo check"), "{live}");
    }
}
