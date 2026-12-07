use std::collections::BTreeSet;
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc as std_mpsc;
use std::thread;

use hyper_util::rt::TokioIo;
use lune::visual::{
    Badge, FlashOutcome, Motion, PagedRows, Pos, RowSource as _, SelectionKind, TextFlash,
    Viewport, VisualCursor, slice_row_text,
};
use lune_domain::mux::TerminalKey;
use lune_mux::api::{self, mux_client::MuxClient};
use lune_protocol::MUX_READ_ROWS_MAX;
use lune_waits::Patience;
use luned::mux::own::api::typed;
use luned::mux::own::frames::{Frame, Line, Rows, Shows};
use luned::mux::own::server::Terminals;
use luned::mux::own::viewer::{self, Greeting, Reach, Seen};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

fn lune_mux_bin() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_lune")).with_file_name("lune-mux")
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

    async fn client(&self) -> MuxClient<Channel> {
        let socket = self.socket();
        let channel = Endpoint::from_static("http://lune-mux")
            .connect_with_connector(service_fn(move |_: Uri| {
                let socket = socket.clone();
                async move { UnixStream::connect(socket).await.map(TokioIo::new) }
            }))
            .await
            .expect("connect to lune-mux socket");
        MuxClient::new(channel).max_decoding_message_size(lune_protocol::RPC_MESSAGE_BYTES_MAX)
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
    scrolled_back: u32,
    scrollback: u32,
}

impl LiveScreen {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            scrolled_back: 0,
            scrollback: 0,
        }
    }

    fn apply(&mut self, frame: Frame) {
        let parts = frame.into_parts();
        self.scrolled_back = parts.scrolled_back;
        self.scrollback = parts.scrollback;
        match parts.rows {
            Rows::Whole(lines) => self.lines = lines,
            Rows::Changed(changed) => {
                for (index, line) in changed {
                    self.lines[usize::from(index)] = line;
                }
            }
        }
    }

    fn row_text(&self, row: u16) -> String {
        let line = &self.lines[usize::from(row)];
        slice_row_text(line.glyphs().iter().map(|glyph| &glyph.shows), 0, u16::MAX)
    }

    fn visible_shows(&self) -> Vec<Vec<Shows>> {
        self.lines
            .iter()
            .map(|line| line.glyphs().iter().map(|g| g.shows.clone()).collect())
            .collect()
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
    let runtime = luned::tasks::shared();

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

    let wire_key = runtime.block_on(async {
        let mut client = server.client().await;
        let opens = api::Opens {
            cwd: "/".to_owned(),
            launch: Some(api::opens::Launch::Direct(api::opens::Direct {
                program: Some(api::Program {
                    argv: vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()],
                }),
                ends: api::Ends::Holds.into(),
                env: Vec::new(),
            })),
        };
        let response = client
            .new_terminal(api::NewTerminalRequest {
                opens: Some(opens),
                tag: b"visual-test".to_vec(),
                size: Some(api::Size {
                    columns: 28,
                    rows: 5,
                }),
            })
            .await
            .unwrap()
            .into_inner();
        response.terminal.unwrap()
    });
    let key = TerminalKey::read(Some(wire_key)).unwrap();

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
    assert!(live.scrollback >= 25, "scrollback is {}", live.scrollback);
    assert_eq!(live.scrolled_back, 0);

    let total_rows = live.scrollback + 5;
    let paged = PagedRows::new(28, total_rows, MUX_READ_ROWS_MAX, |from, count| {
        let read = Terminals::read_rows_at(&socket, key, from, count).ok()?;
        Some(
            read.lines
                .into_iter()
                .map(|line| line.glyphs().iter().map(|g| g.shows.clone()).collect())
                .collect(),
        )
    })
    .unwrap();

    let viewport = Viewport::new(28, 5, live.scrollback, live.scrolled_back).unwrap();
    let mut cursor = VisualCursor::enter(viewport, None);
    let mut sync_scroll = |outcome_scroll: Option<luned::mux::own::api::Scroll>,
                           expected_back: u32,
                           live: &mut LiveScreen| {
        if let Some(scroll) = outcome_scroll {
            viewer.typed(key, typed::Event::Scroll(scroll));
            wait_frame(&mut rx, live, "viewer scroll follows cursor", |screen| {
                screen.scrolled_back == expected_back
            });
        }
        assert_eq!(live.scrolled_back, expected_back);
    };

    let top = cursor.motion(Motion::Top, &paged);
    assert_eq!(top.pos, Pos::new(0, 0));
    sync_scroll(top.scroll_event(), top.scrolled_back, &mut live);
    assert_eq!(live.scrolled_back, live.scrollback);
    assert_eq!(live.row_text(0), "row01 word01 tail");

    let down = cursor.motion(Motion::Down, &paged);
    assert_eq!(down.pos, Pos::new(1, 0));
    assert_eq!(down.scroll_delta, 0);
    let right = cursor.motion(Motion::Right, &paged);
    assert_eq!(right.pos, Pos::new(1, 1));
    let left = cursor.motion(Motion::Left, &paged);
    assert_eq!(left.pos, Pos::new(1, 0));
    let up = cursor.motion(Motion::Up, &paged);
    assert_eq!(up.pos, Pos::new(0, 0));

    let word_next = cursor.motion(Motion::WordNext, &paged);
    assert_eq!(word_next.pos, Pos::new(0, 6));
    let word_prev = cursor.motion(Motion::WordPrev, &paged);
    assert_eq!(word_prev.pos, Pos::new(0, 0));

    let half_down = cursor.motion(Motion::HalfPageDown, &paged);
    assert_eq!(half_down.pos, Pos::new(2, 0));
    sync_scroll(half_down.scroll_event(), half_down.scrolled_back, &mut live);

    let half_up = cursor.motion(Motion::HalfPageUp, &paged);
    assert_eq!(half_up.pos, Pos::new(0, 0));
    sync_scroll(half_up.scroll_event(), half_up.scrolled_back, &mut live);

    let found1 = cursor.search_forward("needle", &paged).unwrap();
    assert_eq!(found1.pos, Pos::new(4, 6));
    sync_scroll(found1.scroll_event(), found1.scrolled_back, &mut live);
    assert_eq!(
        live.row_text(cursor.screen_pos().unwrap().row),
        "row05 needle alpha"
    );

    let found2 = cursor.search_next(&paged).unwrap();
    assert_eq!(found2.pos, Pos::new(24, 6));
    sync_scroll(found2.scroll_event(), found2.scrolled_back, &mut live);
    assert_eq!(
        live.row_text(cursor.screen_pos().unwrap().row),
        "row25 needle end"
    );

    let found_prev = cursor.search_prev(&paged).unwrap();
    assert_eq!(found_prev.pos, Pos::new(4, 6));
    sync_scroll(
        found_prev.scroll_event(),
        found_prev.scrolled_back,
        &mut live,
    );
    assert_eq!(
        live.row_text(cursor.screen_pos().unwrap().row),
        "row05 needle alpha"
    );

    cursor.start_selection(SelectionKind::Char);
    let jumped_next = cursor.search_next(&paged).unwrap();
    sync_scroll(
        jumped_next.scroll_event(),
        jumped_next.scrolled_back,
        &mut live,
    );
    let selected_char = cursor.selected_text(&paged).unwrap();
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
    let selected_lines = cursor.selected_text(&paged).unwrap();
    let expected_lines: Vec<String> = (4u32..=24)
        .map(|row| slice_row_text(paged.row(row).unwrap().as_ref(), 0, u16::MAX))
        .collect();
    assert_eq!(selected_lines, expected_lines.join("\n"));

    let bottom = cursor.motion(Motion::Bottom, &paged);
    sync_scroll(bottom.scroll_event(), bottom.scrolled_back, &mut live);
    assert_eq!(live.scrolled_back, 0);

    let top_again = cursor.motion(Motion::Top, &paged);
    sync_scroll(top_again.scroll_event(), top_again.scrolled_back, &mut live);
    assert!(live.scrolled_back > 0);
    let reset = cursor.to_bottom();
    sync_scroll(reset.scroll_event(), reset.scrolled_back, &mut live);
    assert_eq!(live.scrolled_back, 0);
    assert_eq!(cursor.selection(), None);

    let mut flash = TextFlash::open(live.visible_shows(), cursor.screen_pos().unwrap());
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
    assert_eq!(cursor.screen_pos(), Some(picked.at));
    assert_eq!(
        &live.row_text(picked.at.row)
            [usize::from(picked.at.column)..usize::from(picked.at.column) + 2],
        "wo"
    );

    drop(viewer);
    runtime.block_on(async {
        let mut client = server.client().await;
        let _ = client
            .close_terminal(api::CloseTerminalRequest {
                terminal: Some(wire_key),
            })
            .await;
    });
}
