use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc as std_mpsc;
use std::thread;

use lune::visual::{
    Badge, ColumnSpan, FlashOutcome, Motion, PageFetch, PagedRows, Pos, RowError, RowSource as _,
    SearchQuery, SelectionKind, TextFlash, Viewport, VisualCursor, VisualRow, slice_row_text,
};
use lune_domain::projects::{Dir, Size};
use lune_protocol::ReadRowsCount;
use lune_protocol::env::MuxEnv;
use lune_protocol::tag::Tag;
use lune_waits::{Patience, built};
use luned::mux::Runs;
use luned::mux::own::api::typed;
use luned::mux::own::frames::{Frame, Line, Rows, Scrollback};
use luned::mux::own::server::Terminals;
use luned::mux::own::viewer::{self, Greeting, Reach, Seen};
use tempfile::TempDir;
use tokio::sync::mpsc;

fn lune_mux_bin() -> PathBuf {
    let program = Path::new(&built::program("lune")).with_file_name("lune-mux");
    let shown = program.display();
    let rebuild = "dev test builds it, and so does cargo build -p lune-mux";
    let built_result = fs::metadata(&program).and_then(|it| it.modified());
    let err_text = built_result
        .as_ref()
        .err()
        .map(ToString::to_string)
        .unwrap_or_default();
    assert!(built_result.is_ok(), "{shown}: {err_text}: {rebuild}");
    let built = built_result.expect("lune-mux binary metadata checked above");
    let root =
        fs::canonicalize(built::crate_dir().join("../..")).expect("canonicalize workspace root");
    let mut sources = Vec::new();
    let built_from = [
        "crates/mux/src",
        "crates/mux/build.rs",
        "crates/protocol/src",
        "crates/protocol/build.rs",
        "proto/lune",
    ];
    for source in built_from {
        files_in(&root.join(source), &mut sources);
    }
    assert!(
        sources.len() > 2,
        "lune-mux's sources are not in {}",
        root.display()
    );
    for source in sources {
        let changed = fs::metadata(&source).and_then(|it| it.modified());
        let fresh = changed.is_ok_and(|changed| changed <= built);
        assert!(
            fresh,
            "{} changed since {shown} was built: {rebuild}",
            source.display()
        );
    }
    program
}

fn files_in(path: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(path) else {
        files.push(path.to_owned());
        return;
    };
    for entry in entries {
        files_in(&entry.expect("read source directory entry").path(), files);
    }
}

struct MuxServer {
    child: Child,
    runtime: TempDir,
}

impl MuxServer {
    fn start() -> Self {
        let runtime = tempfile::tempdir().expect("create temp runtime folder");
        let mut command = Command::new(lune_mux_bin());
        command
            .arg(runtime.path().join("lune"))
            .env_remove("LUNE_MUX_TERMINAL")
            .env_remove("LUNE_MUX_TERMINAL_MADE")
            .stdin(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn lune-mux test server");
        let stderr = child.stderr.take().expect("capture lune-mux stderr");
        let (said, heard) = std_mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                let _ = said.send(line);
            }
        });
        let patience = Patience::begun();
        let mut ready = false;
        while !ready {
            let line = patience.heard("lune-mux says it listens", &heard);
            if line.starts_with(lune_protocol::MUX_LISTENING.as_str()) {
                ready = true;
            }
        }
        Self { child, runtime }
    }

    fn socket(&self) -> PathBuf {
        self.runtime.path().join("lune/mux.sock")
    }
}

impl Drop for MuxServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct LiveScreen {
    lines: Vec<Line>,
    scrollback: Scrollback,
}

impl LiveScreen {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            scrollback: Scrollback::ZERO,
        }
    }

    fn apply(&mut self, frame: Frame) {
        let parts = frame.into_parts();
        self.scrollback = parts.scrollback;
        match parts.rows {
            Rows::Whole(lines) => self.lines = lines,
            Rows::Changed(changed) => {
                for (index, line) in changed {
                    self.lines[usize::from(index)] = line;
                }
            }
            Rows::Scrolled { by, rows } => {
                let shift = usize::try_from(by.unsigned_abs()).expect("scroll shift fits in usize");
                if by > 0 {
                    self.lines.rotate_left(shift);
                } else {
                    self.lines.rotate_right(shift);
                }
                for (index, line) in rows {
                    self.lines[usize::from(index)] = line;
                }
            }
        }
    }

    fn row_text(&self, row: u16) -> String {
        let visual = VisualRow::from_line(&self.lines[usize::from(row)]);
        slice_row_text(&visual, ColumnSpan::Full)
    }

    fn visible_rows(&self) -> Vec<VisualRow> {
        self.lines.iter().map(VisualRow::from_line).collect()
    }
}

fn wait_frame(
    rx: &mut mpsc::UnboundedReceiver<Seen>,
    live: &mut LiveScreen,
    what: &str,
    predicate: impl Fn(&LiveScreen) -> bool,
) {
    if predicate(live) {
        return;
    }
    let runtime = luned::tasks::shared();
    let patience = Patience::begun();
    runtime.block_on(async {
        patience
            .awaited_first(
                what,
                async || rx.recv().await,
                |seen| {
                    let seen = seen.expect("viewer stream stayed open");
                    if let Seen::Frame(framed) = seen {
                        framed.take(|frame| live.apply(frame));
                    }
                    predicate(live).then_some(())
                },
            )
            .await;
    });
}

#[test]
fn visual_cursor_motions_selection_and_text_flash_work_against_live_lune_mux_scrollback() {
    lune_protocol::stamp!();
    let server = MuxServer::start();
    let socket = server.socket();

    let script = concat!(
        "i=1; ",
        "while [ $i -le 30 ]; do ",
        "if [ $i -eq 5 ]; then printf 'row05 needle alpha\\n'; ",
        "elif [ $i -eq 15 ]; then printf 'row15 middle beta.gamma\\n'; ",
        "elif [ $i -eq 25 ]; then printf 'row25 needle end\\n'; ",
        "else printf 'row%02d word%02d tail\\n' $i $i; fi; ",
        "i=$((i + 1)); ",
        "done; ",
        "read x"
    );

    let cwd = Dir::parse(
        server
            .runtime
            .path()
            .to_str()
            .expect("temp runtime path is utf-8"),
    )
    .unwrap();
    let args = vec!["-c".to_owned(), script.to_owned()];
    let env = MuxEnv::default();
    let tag = Tag::parse(b"visual-test".to_vec()).unwrap();
    let size = Size::of(28, 5).unwrap();
    let key = Terminals::made_at(
        &socket,
        &cwd,
        Runs::Command {
            program: "/bin/sh",
            args: &args,
            env: &env,
        },
        tag,
        size,
    )
    .unwrap();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let viewer = viewer::start(
        Reach::Mux {
            socket: socket.clone(),
            runs_in: None,
        },
        Greeting {
            foreground: None,
            background: None,
        },
        move |seen| {
            let _ = tx.send(seen);
        },
    );
    viewer.show(BTreeSet::from([key]));

    let mut live = LiveScreen::new();
    wait_frame(&mut rx, &mut live, "terminal prints row30", |screen| {
        screen.lines.len() == 5 && (0..5).any(|row| screen.row_text(row) == "row30 word30 tail")
    });
    assert!(
        live.scrollback.kept() >= 25,
        "scrollback is {}",
        live.scrollback.kept()
    );
    assert_eq!(live.scrollback.back(), 0);

    let viewport = Viewport::from_parts(size, live.scrollback);
    let paged = PagedRows::new(
        viewport,
        ReadRowsCount::MAX,
        |from, count, expected_epoch| {
            let outcome = Terminals::read_rows_at(&socket, key, from, count, expected_epoch)
                .map_err(|failure| failure.to_string())?;
            Ok(PageFetch::from_rows_outcome(outcome))
        },
    );

    let mut cursor = VisualCursor::enter(viewport, None);
    let mut sync_scroll = |outcome_scroll: Option<luned::mux::own::api::Scroll>,
                           expected_back: u32,
                           live: &mut LiveScreen| {
        if let Some(scroll) = outcome_scroll {
            viewer.typed(key, typed::Event::Scroll(scroll));
            wait_frame(&mut rx, live, "viewer scroll follows cursor", |screen| {
                screen.scrollback.back() == expected_back
            });
        }
        assert_eq!(live.scrollback.back(), expected_back);
    };

    let top = cursor.motion(Motion::Top, &paged).unwrap();
    assert_eq!(top.pos(), Pos::new(0, 0));
    sync_scroll(top.scroll_event(), top.scrolled_back(), &mut live);
    assert_eq!(live.scrollback.back(), live.scrollback.kept());
    assert_eq!(live.row_text(0), "row01 word01 tail");

    let down = cursor.motion(Motion::Down, &paged).unwrap();
    assert_eq!(down.pos(), Pos::new(1, 0));
    assert_eq!(down.scroll(), None);
    let right = cursor.motion(Motion::Right, &paged).unwrap();
    assert_eq!(right.pos(), Pos::new(1, 1));
    let left = cursor.motion(Motion::Left, &paged).unwrap();
    assert_eq!(left.pos(), Pos::new(1, 0));
    let up = cursor.motion(Motion::Up, &paged).unwrap();
    assert_eq!(up.pos(), Pos::new(0, 0));

    let word_next = cursor.motion(Motion::WordNext, &paged).unwrap();
    assert_eq!(word_next.pos(), Pos::new(0, 6));
    let word_prev = cursor.motion(Motion::WordPrev, &paged).unwrap();
    assert_eq!(word_prev.pos(), Pos::new(0, 0));

    let half_down = cursor.motion(Motion::HalfPageDown, &paged).unwrap();
    assert_eq!(half_down.pos(), Pos::new(2, 0));
    sync_scroll(
        half_down.scroll_event(),
        half_down.scrolled_back(),
        &mut live,
    );

    let half_up = cursor.motion(Motion::HalfPageUp, &paged).unwrap();
    assert_eq!(half_up.pos(), Pos::new(0, 0));
    sync_scroll(half_up.scroll_event(), half_up.scrolled_back(), &mut live);

    let needle = SearchQuery::parse("needle").unwrap();
    let found1 = cursor.search_forward(&needle, &paged).unwrap().unwrap();
    assert_eq!(found1.pos(), Pos::new(4, 6));
    sync_scroll(found1.scroll_event(), found1.scrolled_back(), &mut live);
    assert_eq!(live.row_text(cursor.screen_pos().row), "row05 needle alpha");

    let found2 = cursor.search_next(&paged).unwrap().unwrap();
    assert_eq!(found2.pos(), Pos::new(24, 6));
    sync_scroll(found2.scroll_event(), found2.scrolled_back(), &mut live);
    assert_eq!(live.row_text(cursor.screen_pos().row), "row25 needle end");

    let found_prev = cursor.search_prev(&paged).unwrap().unwrap();
    assert_eq!(found_prev.pos(), Pos::new(4, 6));
    sync_scroll(
        found_prev.scroll_event(),
        found_prev.scrolled_back(),
        &mut live,
    );
    assert_eq!(live.row_text(cursor.screen_pos().row), "row05 needle alpha");

    cursor.toggle_selection(SelectionKind::Char);
    let jumped_next = cursor.search_next(&paged).unwrap().unwrap();
    sync_scroll(
        jumped_next.scroll_event(),
        jumped_next.scrolled_back(),
        &mut live,
    );
    let selected_char = cursor.selected_text(&paged).unwrap().unwrap();
    assert!(
        selected_char.starts_with("needle alpha\nrow06 word06 tail\n"),
        "unexpected selection start: {selected_char:?}"
    );
    assert!(
        selected_char.ends_with("\nrow24 word24 tail\nrow25 n"),
        "unexpected selection end: {selected_char:?}"
    );
    assert_eq!(selected_char.lines().count(), 21);

    cursor.toggle_selection(SelectionKind::Line);
    let selected_lines = cursor.selected_text(&paged).unwrap().unwrap();
    let expected_lines: Vec<String> = (4u32..=24)
        .map(|row| slice_row_text(paged.row(row).unwrap().unwrap().as_ref(), ColumnSpan::Full))
        .collect();
    assert_eq!(selected_lines, expected_lines.join("\n"));

    let bottom = cursor.motion(Motion::Bottom, &paged).unwrap();
    sync_scroll(bottom.scroll_event(), bottom.scrolled_back(), &mut live);
    assert_eq!(live.scrollback.back(), 0);

    let top_again = cursor.motion(Motion::Top, &paged).unwrap();
    sync_scroll(
        top_again.scroll_event(),
        top_again.scrolled_back(),
        &mut live,
    );
    assert!(live.scrollback.back() > 0);
    cursor.clear_selection();
    let reset = cursor.motion(Motion::Bottom, &paged).unwrap();
    sync_scroll(reset.scroll_event(), reset.scrolled_back(), &mut live);
    assert_eq!(live.scrollback.back(), 0);
    assert_eq!(cursor.selection(), None);

    let mut flash = TextFlash::open(live.visible_rows(), cursor.screen_pos()).unwrap();
    assert_eq!(flash.push_char('w'), FlashOutcome::Stay);
    assert_eq!(flash.push_char('o'), FlashOutcome::Stay);
    let flash_matches = flash.matches();
    assert!(
        flash_matches.len() >= 3,
        "expected multiple 'wo' matches on visible screen, got {flash_matches:?}"
    );
    let picked = flash_matches[1];
    let Some(Badge::One(label)) = picked.badge else {
        panic!("expected single-letter badge, got {:?}", picked.badge);
    };
    assert_eq!(
        flash.push_char(label.as_char()),
        FlashOutcome::Jump(picked.at)
    );
    cursor.jump_to_screen(picked.at);
    assert_eq!(cursor.screen_pos(), picked.at);
    assert_eq!(
        &live.row_text(picked.at.row)
            [usize::from(picked.at.column)..usize::from(picked.at.column) + 2],
        "wo"
    );

    let small_paged = PagedRows::new(
        viewport,
        ReadRowsCount::new(4).unwrap(),
        |from, count, expected_epoch| {
            let outcome = Terminals::read_rows_at(&socket, key, from, count, expected_epoch)
                .map_err(|failure| failure.to_string())?;
            Ok(PageFetch::from_rows_outcome(outcome))
        },
    );
    assert!(small_paged.row(0).unwrap().is_some());
    assert!(small_paged.epoch().is_some());
    viewer.typed(
        key,
        typed::Event::Paste(luned::mux::own::api::Paste {
            text: "after-read\n".to_owned(),
        }),
    );
    wait_frame(&mut rx, &mut live, "terminal echoes input", |screen| {
        (0..5).any(|row| screen.row_text(row).contains("after-read"))
    });
    assert_eq!(small_paged.row(4), Err(RowError::StaleSnapshot));

    drop(viewer);
    let _ = Terminals::closed_at(&socket, key);
}
