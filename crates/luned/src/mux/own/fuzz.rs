use std::num::NonZeroUsize;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::mux::{OwnMade, TerminalKey};
use lune_domain::projects::PATH_BYTES_MAX;
use lune_protocol::program_resume::{
    ProcStart, ProcessArgv, ProcessExe, ProcessName, ProcessPid, ProcessPlacement,
    RECORDS_PER_TERMINAL_MAX, ReportedAt, ResumeArgv, ResumeCwd, ResumeCwdSource, ResumeRecord,
    TerminalResumes,
};
use lune_protocol::program_status::{
    AppName, ChildId, ChildProgramStatus, EndedChildProgramStatus, EndedProgramStatus,
    EndedProgramStatuses, Message, OscBlockedKind, ProgramPhase, ProgramStatus, ProgramStatuses,
    Progress, TerminalPhase, Title,
};
use lune_protocol::shell::{Doing, Ending as ShellEnding, Front};
use lune_protocol::tag::TAG_BYTES_MAX;
use lune_protocol::wire_fuzz::{
    FUZZ_BYTES_MAX, RUNS_LONG_DEFAULT, RUNS_SHORT_PER_SEED, Rng, SeedGuard, WIRE_DEPTH_MAX,
    WireProfile, env_nonzero_usize, env_u64,
};
use lune_protocol::{
    CLIPBOARD_BYTES_MAX, MUX_TERMINALS_MAX, PROGRAM_STATUS_RECORDS_MAX, RPC_MESSAGE_BYTES_MAX,
};
use prost::Message as _;

use super::api;
use super::frames::{Frame, Line, Rows, RowsRead, SIDE_MAX, Shows, size_heard};
use super::server::{Heard, Is, Shown, heard, tags_of, terminals};
use super::viewer::{ViewerEvent, packed_to_viewer_heard, to_viewer_heard};
use crate::release;

const FIXED_SEEDS: [u64; 4] = [
    0x1015_1001_a1b2_c3d4,
    0x1015_1002_5e6f_7081,
    0x1015_1003_92a3_b4c5,
    0x1015_1004_d6e7_f809,
];

const SEED_LONG_DEFAULT: u64 = 0x1015_5e70_0000_0001;

const SUITE_NAME: &str = "luned mux";

const _: () = assert!(FUZZ_BYTES_MAX <= RPC_MESSAGE_BYTES_MAX);

const INTERESTING_VARINTS: [u64; 18] = [
    0,
    1,
    100,
    101,
    255,
    256,
    SIDE_MAX as u64,
    SIDE_MAX as u64 + 1,
    MUX_TERMINALS_MAX as u64 + 1,
    PROGRAM_STATUS_RECORDS_MAX as u64 + 1,
    999_999_999,
    1_000_000_000,
    i32::MAX as u64,
    i32::MIN.cast_unsigned() as u64,
    u32::MAX as u64,
    i64::MAX.cast_unsigned(),
    i64::MIN.cast_unsigned(),
    u64::MAX,
];

const WIRE_PROFILE: WireProfile<'static> =
    WireProfile::try_new(&INTERESTING_VARINTS, b"/w\0\x1b[2J\xe2\x80\xae", 14)
        .expect("luned mux wire profile is valid");

fn valid_key(id: u32) -> api::TerminalKey {
    assert!(id > 0);
    TerminalKey {
        id: std::num::NonZeroU32::new(id).unwrap(),
        made: OwnMade::from_nanos(1_700_000_000_123_456_789),
    }
    .said()
}

fn valid_line() -> api::Line {
    let line = api::Line {
        glyphs: vec![
            api::Glyph {
                shows: Some(api::glyph::Shows::Narrow(api::Narrow {
                    grapheme: "a".to_owned(),
                })),
                style: Some(api::Style {
                    foreground: Some(api::Colour {
                        is: Some(api::colour::Is::Palette(7)),
                    }),
                    background: Some(api::Colour {
                        is: Some(api::colour::Is::Rgb(api::Rgb {
                            red: 10,
                            green: 20,
                            blue: 30,
                        })),
                    }),
                    underline_colour: None,
                    bold: true,
                    italic: false,
                    faint: false,
                    blink: false,
                    inverse: false,
                    invisible: false,
                    strikethrough: false,
                    overline: false,
                    underline: api::Underline::Single.into(),
                }),
            },
            api::Glyph {
                shows: Some(api::glyph::Shows::Wide(api::Wide {
                    grapheme: "日".to_owned(),
                })),
                style: None,
            },
            api::Glyph {
                shows: Some(api::glyph::Shows::Blank(api::Blank {})),
                style: None,
            },
        ],
        ending: api::Ending::Here.into(),
    };
    assert_eq!(line.glyphs.len(), 3);
    line
}

fn valid_packed_line_and_styles() -> (Vec<api::PackedStyle>, api::PackedLine) {
    use lune_protocol::grapheme::Grapheme;
    use lune_protocol::packed_frame::{
        CellRef, PackedColour, PackedEnding, PackedUnderline, StyleSpec, StyleTable, encode_line,
    };

    let mut table = StyleTable::new();
    let styled = StyleSpec {
        foreground: Some(PackedColour::Palette(7)),
        background: Some(PackedColour::Rgb([10, 20, 30])),
        bold: true,
        underline: PackedUnderline::Single,
        ..StyleSpec::PLAIN
    };
    let a = Grapheme::from_str("a").unwrap();
    let cjk = Grapheme::from_str("日").unwrap();
    let cells = [
        (CellRef::Narrow(&a), styled),
        (CellRef::Wide(&cjk), StyleSpec::PLAIN),
        (CellRef::Blank, StyleSpec::PLAIN),
    ];
    let line = encode_line(PackedEnding::Here, &cells, &mut table, |&(cell, style)| {
        (cell, style)
    });
    (table.into_styles(), line)
}

fn valid_terminal(id: u32, running: bool) -> api::Terminal {
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let program = if running {
        let parsed = ProgramStatuses::new(
            Some(ProgramStatus {
                phase: ProgramPhase::Working {
                    progress: Progress::new(40),
                },
                app: Some(AppName::parse("claude").unwrap()),
                title: Some(Title::parse("title", "building").unwrap()),
                at: Some(at),
            }),
            vec![ChildProgramStatus {
                id: ChildId::parse("build/test").unwrap(),
                status: ProgramStatus {
                    phase: ProgramPhase::Blocked {
                        kind: Some(OscBlockedKind::Permission),
                        message: Some(Message::parse("message", "approve?").unwrap()),
                    },
                    app: None,
                    title: None,
                    at: Some(at),
                },
            }],
        )
        .unwrap();
        let resume = ResumeRecord::new(
            ProcessPid::new(42).unwrap(),
            ProcStart::parse("12345".to_owned()).unwrap(),
            1000,
            ProcessName::parse("nvim".to_owned()).unwrap(),
            Some(ProcessExe::parse("/usr/bin/nvim".to_owned()).unwrap()),
            Some(ProcessArgv::parse(vec!["nvim".to_owned()]).unwrap()),
            ProcessPlacement::ShellHosted,
            ResumeArgv::parse(vec!["nvim".to_owned(), "src/lib.rs".to_owned()]).unwrap(),
            Some(ResumeCwdSource::Explicit(ResumeCwd::parse("/tmp").unwrap())),
            ReportedAt::from_parts(1_700_000_000, 500).unwrap(),
        );
        let resumes = TerminalResumes::new(resume, Vec::new()).unwrap().to_mux();
        let ran = Doing::Ended {
            command: lune_protocol::said::Said::new("cargo test".to_owned()),
            at,
            ending: Some(ShellEnding::Exited(0)),
            took: Duration::new(12, 250_000_000),
        }
        .to_mux();
        api::terminal::Program::Runs(api::Running {
            pid: 100,
            foreground: Some(api::Foreground {
                pid: 101,
                argv: vec!["cargo".to_owned(), "test".to_owned()],
            }),
            ran: Some(ran),
            resumes: Some(resumes),
            statuses: parsed.to_mux(),
            viewers: 0,
            last_input_at: None,
        })
    } else {
        let parsed = EndedProgramStatuses::new(
            Some(EndedProgramStatus {
                phase: TerminalPhase::Done {
                    message: Some(Message::parse("message", "finished").unwrap()),
                },
                app: Some(AppName::parse("claude").unwrap()),
                title: Some(Title::parse("title", "built").unwrap()),
                at: Some(at),
            }),
            vec![EndedChildProgramStatus {
                id: ChildId::parse("build/test").unwrap(),
                status: EndedProgramStatus {
                    phase: TerminalPhase::Error {
                        message: Some(Message::parse("message", "failed").unwrap()),
                    },
                    app: None,
                    title: None,
                    at: Some(at),
                },
            }],
        )
        .unwrap();
        api::terminal::Program::Ended(api::Exit {
            how: Some(api::exit::How::Code(0)),
            statuses: parsed.to_ended_mux(),
        })
    };
    api::Terminal {
        key: Some(valid_key(id)),
        tag: b"main".to_vec(),
        size: Some(api::Size {
            columns: 80,
            rows: 24,
        }),
        title: "shell".to_owned(),
        cwd: "/tmp".to_owned(),
        program: Some(program),
    }
}

fn corpus(since: Instant) -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    let mut push_checked = |bytes: Vec<u8>| {
        assert!(bytes.len() <= RPC_MESSAGE_BYTES_MAX);
        seeds.push(bytes);
    };

    for to_viewer in [
        api::ToViewer {
            event: Some(api::to_viewer::Event::Frame(api::Frame {
                terminal: Some(valid_key(1)),
                size: Some(api::Size {
                    columns: 4,
                    rows: 2,
                }),
                rows: Some(api::frame::Rows::Whole(api::Whole {
                    lines: vec![valid_line(), valid_line()],
                })),
                cursor: Some(api::Cursor {
                    row: 1,
                    column: 2,
                    shape: api::CursorShape::Block.into(),
                    blinking: true,
                }),
                clusters: true,
                mouse_tracking: true,
                scrolled_back: 0,
                scrollback: 10,
            })),
        },
        api::ToViewer {
            event: Some(api::to_viewer::Event::Frame(api::Frame {
                terminal: Some(valid_key(1)),
                size: Some(api::Size {
                    columns: 4,
                    rows: 3,
                }),
                rows: Some(api::frame::Rows::Changed(api::Changed {
                    rows: vec![api::Row {
                        index: 2,
                        line: Some(valid_line()),
                    }],
                })),
                cursor: None,
                ..api::Frame::default()
            })),
        },
        api::ToViewer {
            event: Some(api::to_viewer::Event::Frame(api::Frame {
                terminal: Some(valid_key(1)),
                size: Some(api::Size {
                    columns: 4,
                    rows: 3,
                }),
                rows: Some(api::frame::Rows::Scrolled(api::Scrolled {
                    by: -1,
                    rows: vec![api::Row {
                        index: 0,
                        line: Some(valid_line()),
                    }],
                })),
                ..api::Frame::default()
            })),
        },
        api::ToViewer {
            event: Some(api::to_viewer::Event::Copied(api::Copied {
                terminal: Some(valid_key(1)),
                text: "copied text".to_owned(),
            })),
        },
        api::ToViewer {
            event: Some(api::to_viewer::Event::Refused(api::Refused {
                reason: "too busy".to_owned(),
            })),
        },
        api::ToViewer {
            event: Some(api::to_viewer::Event::Closed(api::Closed {
                terminal: Some(valid_key(1)),
            })),
        },
    ] {
        let bytes = to_viewer.encode_to_vec();
        let decoded = api::ToViewer::decode(bytes.as_slice()).unwrap();
        assert!(to_viewer_heard(decoded).is_ok());
        push_checked(bytes);
    }

    let (packed_styles, packed_line) = valid_packed_line_and_styles();
    for packed_to_viewer in [
        api::PackedToViewer {
            event: Some(api::packed_to_viewer::Event::Frame(api::PackedFrame {
                terminal: Some(valid_key(1)),
                size: Some(api::Size {
                    columns: 4,
                    rows: 2,
                }),
                styles: packed_styles.clone(),
                rows: Some(api::packed_frame::Rows::Whole(api::PackedWhole {
                    lines: vec![packed_line.clone(), packed_line.clone()],
                })),
                cursor: Some(api::Cursor {
                    row: 1,
                    column: 2,
                    shape: api::CursorShape::Block.into(),
                    blinking: true,
                }),
                clusters: true,
                mouse_tracking: true,
                scrolled_back: 0,
                scrollback: 10,
            })),
        },
        api::PackedToViewer {
            event: Some(api::packed_to_viewer::Event::Frame(api::PackedFrame {
                terminal: Some(valid_key(1)),
                size: Some(api::Size {
                    columns: 4,
                    rows: 3,
                }),
                styles: packed_styles.clone(),
                rows: Some(api::packed_frame::Rows::Changed(api::PackedChanged {
                    rows: vec![api::PackedRow {
                        index: 2,
                        line: Some(packed_line.clone()),
                    }],
                })),
                ..api::PackedFrame::default()
            })),
        },
        api::PackedToViewer {
            event: Some(api::packed_to_viewer::Event::Frame(api::PackedFrame {
                terminal: Some(valid_key(1)),
                size: Some(api::Size {
                    columns: 4,
                    rows: 3,
                }),
                styles: packed_styles,
                rows: Some(api::packed_frame::Rows::Scrolled(api::PackedScrolled {
                    by: -1,
                    rows: vec![api::PackedRow {
                        index: 0,
                        line: Some(packed_line),
                    }],
                })),
                ..api::PackedFrame::default()
            })),
        },
        api::PackedToViewer {
            event: Some(api::packed_to_viewer::Event::Copied(api::Copied {
                terminal: Some(valid_key(1)),
                text: "copied text".to_owned(),
            })),
        },
        api::PackedToViewer {
            event: Some(api::packed_to_viewer::Event::Refused(api::Refused {
                reason: "too busy".to_owned(),
            })),
        },
        api::PackedToViewer {
            event: Some(api::packed_to_viewer::Event::Closed(api::Closed {
                terminal: Some(valid_key(1)),
            })),
        },
    ] {
        let bytes = packed_to_viewer.encode_to_vec();
        let decoded = api::PackedToViewer::decode(bytes.as_slice()).unwrap();
        assert!(packed_to_viewer_heard(decoded).is_ok());
        push_checked(bytes);
    }

    let listing = api::Listing {
        terminals: vec![valid_terminal(1, true), valid_terminal(2, false)],
        placed_up_to: 2,
    };
    let ended = Doing::Ended {
        command: None,
        at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        ending: Some(ShellEnding::Exited(0)),
        took: Duration::from_secs(5),
    }
    .to_mux();
    let ended_listing = api::Listing {
        terminals: vec![api::Terminal {
            key: Some(valid_key(4)),
            tag: b"ended".to_vec(),
            cwd: "/w".to_owned(),
            program: Some(api::terminal::Program::Runs(api::Running {
                pid: 55,
                foreground: None,
                ran: Some(ended),
                resumes: None,
                statuses: None,
                viewers: 0,
                last_input_at: None,
            })),
            ..api::Terminal::default()
        }],
        placed_up_to: 4,
    };
    let going = Doing::Going {
        command: lune_protocol::said::Said::new("make".to_owned()),
        since: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        front: Front::Working,
    }
    .to_mux();
    let going_listing = api::Listing {
        terminals: vec![api::Terminal {
            key: Some(valid_key(3)),
            tag: b"going".to_vec(),
            cwd: "/w".to_owned(),
            program: Some(api::terminal::Program::Runs(api::Running {
                pid: 55,
                foreground: None,
                ran: Some(going),
                resumes: None,
                statuses: None,
                viewers: 0,
                last_input_at: None,
            })),
            ..api::Terminal::default()
        }],
        placed_up_to: 3,
    };
    for listing_seed in [&listing, &ended_listing, &going_listing] {
        let expected_count = listing_seed.terminals.len();
        let bytes = listing_seed.encode_to_vec();
        let decoded = api::Listing::decode(bytes.as_slice()).unwrap();
        assert!(tags_of(decoded.terminals.clone()).is_ok());
        let (parsed, unread, unsaid) = terminals(decoded.terminals);
        assert_eq!(parsed.len(), expected_count);
        assert!(unread.is_empty(), "{unread:?}");
        assert!(unsaid.is_empty(), "{unsaid:?}");
        push_checked(bytes);
    }

    for watched in [
        api::Watched {
            is: Some(api::watched::Is::Listing(listing)),
        },
        api::Watched {
            is: Some(api::watched::Is::Ended(api::watched::Ended {
                why: Some(api::watched::ended::Why::Emptied(api::watched::Emptied {})),
            })),
        },
        api::Watched {
            is: Some(api::watched::Is::Ended(api::watched::Ended {
                why: Some(api::watched::ended::Why::Unreached(
                    api::watched::Unreached {
                        why: "socket unlinked".to_owned(),
                    },
                )),
            })),
        },
    ] {
        let bytes = watched.encode_to_vec();
        let decoded = api::Watched::decode(bytes.as_slice()).unwrap();
        assert!(heard(Some(decoded), since).is_ok());
        push_checked(bytes);
    }

    let new_terminal_bytes = api::NewTerminalResponse {
        terminal: Some(valid_key(9)),
    }
    .encode_to_vec();
    let decoded_new = api::NewTerminalResponse::decode(new_terminal_bytes.as_slice()).unwrap();
    assert!(TerminalKey::read(decoded_new.terminal).is_ok());
    push_checked(new_terminal_bytes);

    let dump_bytes = api::DumpResponse {
        text: "\x1b[2Jhello".to_owned(),
        size: Some(api::Size {
            columns: 80,
            rows: 24,
        }),
    }
    .encode_to_vec();
    let decoded_dump = api::DumpResponse::decode(dump_bytes.as_slice()).unwrap();
    assert!(size_heard("a dump of a screen", decoded_dump.size).is_ok());
    push_checked(dump_bytes);

    let looked_bytes = api::Looked {
        text: "prompt> ".to_owned(),
        shown: 12,
    }
    .encode_to_vec();
    let decoded_looked = api::Looked::decode(looked_bytes.as_slice()).unwrap();
    assert_eq!(decoded_looked.shown, 12);
    push_checked(looked_bytes);

    let read_rows_bytes = api::ReadRowsResponse {
        size: Some(api::Size {
            columns: 2,
            rows: 1,
        }),
        scrollback: 5,
        from: 0,
        lines: vec![api::Line {
            glyphs: vec![
                api::Glyph {
                    shows: Some(api::glyph::Shows::Narrow(api::Narrow {
                        grapheme: "a".to_owned(),
                    })),
                    style: None,
                },
                api::Glyph {
                    shows: Some(api::glyph::Shows::Blank(api::Blank {})),
                    style: None,
                },
            ],
            ending: api::Ending::Here.into(),
        }],
        epoch: 1,
    }
    .encode_to_vec();
    let decoded_read_rows = api::ReadRowsResponse::decode(read_rows_bytes.as_slice()).unwrap();
    assert!(RowsRead::heard(decoded_read_rows).is_ok());
    push_checked(read_rows_bytes);

    let info_bytes = api::InfoResponse {
        version: "0.3.0".to_owned(),
        built: Some(1_793_301_121),
        protocol: Some(3),
        protocol_min: Some(2),
    }
    .encode_to_vec();
    let decoded_info = api::InfoResponse::decode(info_bytes.as_slice()).unwrap();
    assert_eq!(decoded_info.version, "0.3.0");
    push_checked(info_bytes);

    let press_bytes = api::PressResponse {}.encode_to_vec();
    assert!(api::PressResponse::decode(press_bytes.as_slice()).is_ok());
    push_checked(press_bytes);

    let close_bytes = api::CloseTerminalResponse {}.encode_to_vec();
    assert!(api::CloseTerminalResponse::decode(close_bytes.as_slice()).is_ok());
    push_checked(close_bytes);

    let size_bytes = api::SizeTerminalResponse {}.encode_to_vec();
    assert!(api::SizeTerminalResponse::decode(size_bytes.as_slice()).is_ok());
    push_checked(size_bytes);

    assert_ne!(seeds.len(), 0);
    seeds
}

fn assert_line_bounds(line: &Line, columns: u16, wire_len: usize) {
    assert_eq!(line.columns().get(), columns);
    assert!(line.glyphs().len() <= usize::from(columns));
    let mut taken: usize = 0;
    let mut text_bytes: usize = 0;
    for glyph in line.glyphs() {
        taken += usize::from(glyph.shows.columns());
        match &glyph.shows {
            Shows::Blank => {}
            Shows::Narrow(grapheme) | Shows::Wide(grapheme) => {
                assert_ne!(grapheme.as_str(), "");
                assert!(!grapheme.as_str().chars().any(char::is_control));
                text_bytes += grapheme.as_str().len();
            }
        }
    }
    taken += usize::from(line.wraps_wide());
    assert_eq!(taken, usize::from(columns));
    assert!(text_bytes <= wire_len);
}

fn assert_frame_bounds(frame: &Frame, wire_len: usize) {
    let (columns, rows) = frame.size().get();
    assert!((1..=SIDE_MAX).contains(&columns));
    assert!((1..=SIDE_MAX).contains(&rows));
    assert!(frame.scrolled_back() <= frame.scrollback());
    assert!(frame.scrollback().checked_add(u32::from(rows)).is_some());
    match frame.rows() {
        Rows::Whole(lines) => {
            assert_eq!(lines.len(), usize::from(rows));
            for line in lines {
                assert_line_bounds(line, columns, wire_len);
            }
        }
        Rows::Changed(changed) => {
            assert!(changed.len() <= usize::from(rows));
            let mut seen = vec![false; usize::from(rows)];
            for (index, line) in changed {
                assert!(*index < rows);
                assert!(!std::mem::replace(&mut seen[usize::from(*index)], true));
                assert_line_bounds(line, columns, wire_len);
            }
        }
        Rows::Scrolled { by, rows: changed } => {
            let said = changed.iter().map(|(index, _)| usize::from(*index));
            assert_eq!(by.said_by(said, usize::from(rows)), Ok(()));
            assert!(changed.len() <= usize::from(rows));
            let mut seen = vec![false; usize::from(rows)];
            for (index, line) in changed {
                assert!(*index < rows);
                assert!(!std::mem::replace(&mut seen[usize::from(*index)], true));
                assert_line_bounds(line, columns, wire_len);
            }
        }
    }
    if let Some(cursor) = frame.cursor() {
        assert!(cursor.row < rows);
        assert!(cursor.column < columns);
    }
}

fn assert_terminals_bounds(listed: Vec<api::Terminal>, wire_len: usize) {
    let (parsed, _, _) = terminals(listed);
    assert!(parsed.len() <= MUX_TERMINALS_MAX);
    for terminal in parsed.values() {
        assert!((1..=TAG_BYTES_MAX).contains(&terminal.tag.as_bytes().len()));
        assert!(terminal.tag.as_bytes().len() <= wire_len);
        if let Some(size) = terminal.size {
            let (columns, rows) = size.get();
            assert!((1..=SIDE_MAX).contains(&columns));
            assert!((1..=SIDE_MAX).contains(&rows));
        }
        if let Some(cwd) = &terminal.cwd {
            assert!(cwd.as_str().len() <= PATH_BYTES_MAX);
            assert!(cwd.as_str().starts_with('/'));
            assert!(!cwd.as_str().contains('\0'));
        }
        match &terminal.is {
            Is::Running {
                resumes, statuses, ..
            } => {
                assert!(statuses.children().len() <= PROGRAM_STATUS_RECORDS_MAX);
                if let Some(resumes) = resumes {
                    assert!(resumes.count() <= RECORDS_PER_TERMINAL_MAX);
                }
            }
            Is::Ended { statuses, .. } => {
                assert!(statuses.children().len() <= PROGRAM_STATUS_RECORDS_MAX);
            }
        }
    }
}

fn fuzz_all_server_messages(seed: u64, iteration: usize, bytes: &[u8], since: Instant) {
    assert!(bytes.len() <= RPC_MESSAGE_BYTES_MAX);
    let wire_len = bytes.len();

    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "ToViewer",
            bytes,
        };
        if let Ok(said) = api::ToViewer::decode(bytes)
            && let Ok(event) = to_viewer_heard(said)
        {
            match event {
                ViewerEvent::Frame(frame) => assert_frame_bounds(&frame, wire_len),
                ViewerEvent::Copied(copied) => {
                    let (_, text) = copied.into_parts();
                    assert!((1..=CLIPBOARD_BYTES_MAX).contains(&text.as_str().len()));
                    assert!(text.as_str().len() <= wire_len);
                }
                ViewerEvent::Refused(reason) => assert!(reason.len() <= wire_len),
                ViewerEvent::Closed(_) | ViewerEvent::InputAck { .. } => {}
            }
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "PackedToViewer",
            bytes,
        };
        if let Ok(said) = api::PackedToViewer::decode(bytes)
            && let Ok(event) = packed_to_viewer_heard(said)
        {
            match event {
                ViewerEvent::Frame(frame) => assert_frame_bounds(&frame, wire_len),
                ViewerEvent::Copied(copied) => {
                    let (_, text) = copied.into_parts();
                    assert!((1..=CLIPBOARD_BYTES_MAX).contains(&text.as_str().len()));
                    assert!(text.as_str().len() <= wire_len);
                }
                ViewerEvent::Refused(reason) => assert!(reason.len() <= wire_len),
                ViewerEvent::Closed(_) | ViewerEvent::InputAck { .. } => {}
            }
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "Watched",
            bytes,
        };
        if let Ok(watched) = api::Watched::decode(bytes)
            && let Ok(Heard::Listing(listing)) = heard(Some(watched), since)
        {
            assert_terminals_bounds(listing.terminals, wire_len);
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "Listing",
            bytes,
        };
        if let Ok(listing) = api::Listing::decode(bytes) {
            if let Ok(tags) = tags_of(listing.terminals.clone()) {
                assert!(tags.len() <= MUX_TERMINALS_MAX);
                for (tag, _) in &tags {
                    assert!((1..=TAG_BYTES_MAX).contains(&tag.as_bytes().len()));
                }
            }
            assert_terminals_bounds(listing.terminals, wire_len);
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "NewTerminalResponse",
            bytes,
        };
        if let Ok(response) = api::NewTerminalResponse::decode(bytes) {
            let _ = TerminalKey::read(response.terminal);
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "DumpResponse",
            bytes,
        };
        if let Ok(response) = api::DumpResponse::decode(bytes) {
            assert!(response.text.len() <= wire_len);
            if let Ok(size) = size_heard("a dump of a screen", response.size) {
                let (columns, rows) = size.get();
                assert!((1..=SIDE_MAX).contains(&columns));
                assert!((1..=SIDE_MAX).contains(&rows));
            }
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "Looked",
            bytes,
        };
        if let Ok(response) = api::Looked::decode(bytes) {
            assert!(response.text.len() <= wire_len);
            let _ = Shown::of(response.shown);
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "ReadRowsResponse",
            bytes,
        };
        if let Ok(response) = api::ReadRowsResponse::decode(bytes)
            && let Ok(read) = RowsRead::heard(response)
        {
            let (columns, rows) = read.size().get();
            assert!((1..=SIDE_MAX).contains(&columns));
            assert!((1..=SIDE_MAX).contains(&rows));
            assert!(read.scrollback() <= lune_protocol::MUX_SCROLLBACK_ROWS_MAX);
            assert!(
                read.lines().len() <= usize::try_from(lune_protocol::MUX_READ_ROWS_MAX).unwrap()
            );
            for line in read.lines() {
                assert_line_bounds(line, read.size().columns.get(), wire_len);
            }
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "InfoResponse",
            bytes,
        };
        if let Ok(response) = api::InfoResponse::decode(bytes) {
            assert!(response.version.len() <= wire_len);
            let _ = release::of(
                &response.version,
                response.built,
                response.protocol,
                response.protocol_min,
            );
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "EmptyResponses",
            bytes,
        };
        let _ = api::PressResponse::decode(bytes);
        let _ = api::CloseTerminalResponse::decode(bytes);
        let _ = api::SizeTerminalResponse::decode(bytes);
    }
}

fn drive(seed: u64, runs: NonZeroUsize) {
    lune_protocol::stamp!();
    let since = Instant::now();
    let mut rng = Rng::new(seed);
    let seeds = corpus(since);
    assert_ne!(seeds.len(), 0);
    for (index, valid) in seeds.iter().enumerate() {
        fuzz_all_server_messages(seed, index, valid, since);
    }
    for iteration in 0..runs.get() {
        let bytes = match rng.next_usize(4) {
            0 => rng.random_bytes(512),
            1 => rng.random_wire(512, WIRE_DEPTH_MAX, WIRE_PROFILE),
            2 => rng.mutate(&seeds, FUZZ_BYTES_MAX, WIRE_PROFILE),
            _ => rng.mutate_wire(&seeds, FUZZ_BYTES_MAX, WIRE_PROFILE),
        };
        fuzz_all_server_messages(seed, iteration, &bytes, since);
    }
}

#[test]
fn server_messages_decode_and_parse_within_bounds() {
    for seed in FIXED_SEEDS {
        drive(seed, RUNS_SHORT_PER_SEED);
    }
}

#[test]
fn listing_with_i64_min_shell_duration_warns_instead_of_panicking() {
    let seed_bytes: &[u8] = &[
        0x0a, 0x3d, 0x0a, 0x0f, 0x08, 0x04, 0x12, 0x0b, 0x08, 0x80, 0xe2, 0xcf, 0xaa, 0x06, 0x10,
        0x95, 0x9a, 0xef, 0x3a, 0x2a, 0x02, 0x2f, 0x77, 0x32, 0x26, 0x08, 0xe9, 0x07, 0x1a, 0x21,
        0x1a, 0x1f, 0x12, 0x0c, 0x08, 0x80, 0xe2, 0xcf, 0xaa, 0x06, 0x20, 0xff, 0x93, 0xeb, 0xdc,
        0x03, 0x18, 0x00, 0x2a, 0x0d, 0x08, 0x05, 0x08, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80,
        0x80, 0x80, 0x01,
    ];
    let mut listing = api::Listing::decode(seed_bytes).unwrap();
    let (untagged, unread, _) = terminals(listing.terminals.clone());
    assert!(untagged.is_empty());
    assert_eq!(unread.len(), 1, "{unread:?}");
    listing.terminals[0].tag = b"t".to_vec();
    let (parsed, unread, unsaid) = terminals(listing.terminals);
    assert_eq!(parsed.len(), 1);
    assert!(unread.is_empty(), "{unread:?}");
    assert_eq!(unsaid.len(), 1, "{unsaid:?}");
    let terminal = parsed.values().next().unwrap();
    assert!(matches!(terminal.is, Is::Running { doing: None, .. }));
}

#[test]
fn server_wire_messages_refuse_or_bound_past_their_limits() {
    let many_glyphs = api::ToViewer {
        event: Some(api::to_viewer::Event::Frame(api::Frame {
            terminal: Some(valid_key(1)),
            size: Some(api::Size {
                columns: 1,
                rows: 1,
            }),
            rows: Some(api::frame::Rows::Whole(api::Whole {
                lines: vec![api::Line {
                    glyphs: vec![
                        api::Glyph {
                            shows: Some(api::glyph::Shows::Blank(api::Blank {})),
                            style: None,
                        };
                        usize::from(SIDE_MAX) * 4
                    ],
                    ending: api::Ending::Here.into(),
                }],
            })),
            ..api::Frame::default()
        })),
    }
    .encode_to_vec();
    assert!(many_glyphs.len() <= RPC_MESSAGE_BYTES_MAX);
    let decoded = api::ToViewer::decode(many_glyphs.as_slice()).unwrap();
    assert!(to_viewer_heard(decoded).is_err());

    let single_row = api::Line {
        glyphs: vec![api::Glyph {
            shows: Some(api::glyph::Shows::Blank(api::Blank {})),
            style: None,
        }],
        ending: api::Ending::Here.into(),
    };
    let many_changed = api::ToViewer {
        event: Some(api::to_viewer::Event::Frame(api::Frame {
            terminal: Some(valid_key(1)),
            size: Some(api::Size {
                columns: 1,
                rows: 1,
            }),
            rows: Some(api::frame::Rows::Changed(api::Changed {
                rows: vec![
                    api::Row {
                        index: 0,
                        line: Some(single_row),
                    };
                    usize::from(SIDE_MAX) * 4
                ],
            })),
            ..api::Frame::default()
        })),
    }
    .encode_to_vec();
    assert!(many_changed.len() <= RPC_MESSAGE_BYTES_MAX);
    let decoded = api::ToViewer::decode(many_changed.as_slice()).unwrap();
    assert!(to_viewer_heard(decoded).is_err());

    let many_terminals = api::Listing {
        terminals: (1..=u32::try_from(MUX_TERMINALS_MAX + 64).unwrap())
            .map(|id| api::Terminal {
                key: Some(valid_key(id)),
                tag: b"t".to_vec(),
                cwd: "/w".to_owned(),
                program: Some(api::terminal::Program::Ended(api::Exit::default())),
                ..api::Terminal::default()
            })
            .collect(),
        placed_up_to: 0,
    }
    .encode_to_vec();
    assert!(many_terminals.len() <= RPC_MESSAGE_BYTES_MAX);
    let decoded = api::Listing::decode(many_terminals.as_slice()).unwrap();
    assert!(tags_of(decoded.terminals.clone()).is_err());
    let (parsed, unread, _) = terminals(decoded.terminals);
    assert_eq!(parsed.len(), MUX_TERMINALS_MAX);
    assert_ne!(unread.len(), 0);

    let huge_copy = api::ToViewer {
        event: Some(api::to_viewer::Event::Copied(api::Copied {
            terminal: Some(valid_key(1)),
            text: "x".repeat(CLIPBOARD_BYTES_MAX + 1),
        })),
    }
    .encode_to_vec();
    assert!(huge_copy.len() <= RPC_MESSAGE_BYTES_MAX);
    let decoded = api::ToViewer::decode(huge_copy.as_slice()).unwrap();
    assert!(to_viewer_heard(decoded).is_err());
}

#[test]
fn packed_frame_rejects_malformed_inputs_without_panicking() {
    use lune_protocol::packed_frame::{
        OP_ASCII_RUN, OP_BLANK_RUN, OP_NARROW_GRAPHEME, OP_WIDE_GRAPHEME,
    };

    let base_frame =
        |styles: Vec<api::PackedStyle>, line: api::PackedLine, columns: u32| api::PackedToViewer {
            event: Some(api::packed_to_viewer::Event::Frame(api::PackedFrame {
                terminal: Some(valid_key(1)),
                size: Some(api::Size { columns, rows: 1 }),
                styles,
                rows: Some(api::packed_frame::Rows::Whole(api::PackedWhole {
                    lines: vec![line],
                })),
                ..api::PackedFrame::default()
            })),
        };

    let cases: Vec<(&str, &str, api::PackedToViewer)> = vec![
        (
            "unknown opcode",
            "unknown opcode",
            base_frame(
                vec![],
                api::PackedLine {
                    ending: api::Ending::Here.into(),
                    text: vec![],
                    ops: vec![0xFF, 0],
                },
                4,
            ),
        ),
        (
            "truncated varint",
            "op stream ended unexpectedly",
            base_frame(
                vec![],
                api::PackedLine {
                    ending: api::Ending::Here.into(),
                    text: vec![],
                    ops: vec![OP_BLANK_RUN, 0x80],
                },
                4,
            ),
        ),
        (
            "out of range style index",
            "out of range",
            base_frame(
                vec![api::PackedStyle::default()],
                api::PackedLine {
                    ending: api::Ending::Here.into(),
                    text: vec![],
                    ops: vec![OP_BLANK_RUN, 2, 1],
                },
                4,
            ),
        ),
        (
            "truncated utf8 in text",
            "invalid utf-8",
            base_frame(
                vec![api::PackedStyle::default()],
                api::PackedLine {
                    ending: api::Ending::Here.into(),
                    text: vec![0xE6, 0x97],
                    ops: vec![OP_NARROW_GRAPHEME, 0, 2],
                },
                4,
            ),
        ),
        (
            "text slice past end",
            "reads past the line text",
            base_frame(
                vec![api::PackedStyle::default()],
                api::PackedLine {
                    ending: api::Ending::Here.into(),
                    text: b"ab".to_vec(),
                    ops: vec![OP_ASCII_RUN, 0, 3],
                },
                4,
            ),
        ),
        (
            "non ascii byte in ascii run",
            "non-printable bytes",
            base_frame(
                vec![api::PackedStyle::default()],
                api::PackedLine {
                    ending: api::Ending::Here.into(),
                    text: vec![0xC3, 0xA9],
                    ops: vec![OP_ASCII_RUN, 0, 2],
                },
                4,
            ),
        ),
        (
            "column overflow",
            "overflows with ascii run",
            base_frame(
                vec![api::PackedStyle::default()],
                api::PackedLine {
                    ending: api::Ending::Here.into(),
                    text: b"abcde".to_vec(),
                    ops: vec![OP_ASCII_RUN, 0, 5],
                },
                4,
            ),
        ),
        (
            "wide grapheme overflows wraps wide reserved column",
            "overflows with a wide grapheme",
            base_frame(
                vec![api::PackedStyle::default()],
                api::PackedLine {
                    ending: api::Ending::WrapsWide.into(),
                    text: "a日".as_bytes().to_vec(),
                    ops: vec![OP_ASCII_RUN, 0, 1, OP_WIDE_GRAPHEME, 0, 3],
                },
                3,
            ),
        ),
        (
            "invalid style color tag",
            "packed colour",
            base_frame(
                vec![api::PackedStyle {
                    foreground: 0x0300_0000,
                    background: 0,
                    underline_colour: 0,
                    flags: 0,
                }],
                api::PackedLine {
                    ending: api::Ending::Here.into(),
                    text: vec![],
                    ops: vec![],
                },
                4,
            ),
        ),
        (
            "unknown style flags",
            "unknown attribute flags",
            base_frame(
                vec![api::PackedStyle {
                    foreground: 0,
                    background: 0,
                    underline_colour: 0,
                    flags: 1 << 20,
                }],
                api::PackedLine {
                    ending: api::Ending::Here.into(),
                    text: vec![],
                    ops: vec![],
                },
                4,
            ),
        ),
        (
            "too many styles for frame size",
            "over the limit of 4",
            base_frame(
                vec![api::PackedStyle::default(); 5],
                api::PackedLine {
                    ending: api::Ending::Here.into(),
                    text: vec![],
                    ops: vec![],
                },
                4,
            ),
        ),
    ];

    for (name, expected, msg) in cases {
        let bytes = msg.encode_to_vec();
        let decoded = api::PackedToViewer::decode(bytes.as_slice()).unwrap();
        let Err(err) = packed_to_viewer_heard(decoded) else {
            panic!("{name} should be rejected");
        };
        assert!(
            err.contains(expected),
            "{name}: expected error containing {expected:?}, got {err:?}"
        );
    }
}

#[test]
#[ignore = "long seeded fuzz run; set LUNE_FUZZ_SEED and LUNE_FUZZ_RUNS to control"]
fn server_messages_fuzz_long() {
    let seed = env_u64("LUNE_FUZZ_SEED", SEED_LONG_DEFAULT).unwrap_or_else(|why| panic!("{why}"));
    let runs = env_nonzero_usize("LUNE_FUZZ_RUNS", RUNS_LONG_DEFAULT)
        .unwrap_or_else(|why| panic!("{why}"));
    drive(seed, runs);
}
