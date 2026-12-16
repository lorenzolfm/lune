use std::num::NonZeroUsize;
use std::path::Path;

use lune_protocol::program_resume::{ARGV_BYTES_MAX, ARGV_ELEMENTS_MAX};
use lune_protocol::tag::TAG_BYTES_MAX;
use lune_protocol::wire_fuzz::{
    FUZZ_BYTES_MAX, RUNS_LONG_DEFAULT, RUNS_SHORT_PER_SEED, Rng, SeedGuard, WIRE_DEPTH_MAX,
    WireProfile, encode_varint, env_nonzero_usize, env_u64,
};
use prost::Message as _;

use crate::api;
use crate::asked::{
    self, Dumped, Input, Launch, Opens, PRESSED_MAX, Press, READ_ROWS_MAX, ReadRows, SHOWN_MAX,
    SIDE_MAX, Size, Tag, TerminalKey, ViewerHeard,
};
use crate::serve::MESSAGE_BYTES_MAX;

const FIXED_SEEDS: [u64; 4] = [
    0x1015_0001_a1b2_c3d4,
    0x1015_0002_5e6f_7081,
    0x1015_0003_92a3_b4c5,
    0x1015_0004_d6e7_f809,
];

const SEED_LONG_DEFAULT: u64 = 0x1015_c11e_0000_0001;

const SUITE_NAME: &str = "lune-mux";

const _: () = assert!(FUZZ_BYTES_MAX <= MESSAGE_BYTES_MAX);

const INTERESTING_VARINTS: [u64; 16] = [
    0,
    1,
    255,
    256,
    SIDE_MAX as u64,
    SIDE_MAX as u64 + 1,
    PRESSED_MAX as u64 + 1,
    SHOWN_MAX as u64 + 1,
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
    WireProfile::try_new(&INTERESTING_VARINTS, b"/bin/sh\0\x1b[31m\r\n", 12)
        .expect("lune-mux wire profile is valid");

fn valid_key() -> api::TerminalKey {
    api::TerminalKey {
        id: 7,
        made_at: Some(prost_types::Timestamp {
            seconds: 1_700_000_000,
            nanos: 123_456_789,
        }),
    }
}

fn valid_size() -> api::Size {
    api::Size {
        columns: 80,
        rows: 24,
    }
}

fn valid_key_event() -> api::Key {
    api::Key {
        press: api::Press::Down.into(),
        modifiers: Some(api::Modifiers {
            shift: false,
            alt: true,
            ctrl: true,
            super_key: false,
        }),
        key: Some(api::key::Key::Character(u32::from('a'))),
        text: "a".to_owned(),
    }
}

fn corpus() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    let mut push_checked = |bytes: Vec<u8>| {
        assert!(bytes.len() <= MESSAGE_BYTES_MAX);
        seeds.push(bytes);
    };

    for dumped in [api::Dumped::Screen, api::Dumped::Text] {
        let bytes = api::DumpRequest {
            dumped: dumped.into(),
            terminal: Some(valid_key()),
        }
        .encode_to_vec();
        let decoded = api::DumpRequest::decode(bytes.as_slice()).unwrap();
        assert!(Dumped::parse("dumped", decoded.dumped).is_ok());
        assert!(TerminalKey::parse("terminal", decoded.terminal).is_ok());
        push_checked(bytes);
    }

    let look_bytes = api::LookRequest {
        terminal: Some(valid_key()),
    }
    .encode_to_vec();
    let decoded_look = api::LookRequest::decode(look_bytes.as_slice()).unwrap();
    assert!(TerminalKey::parse("terminal", decoded_look.terminal).is_ok());
    push_checked(look_bytes);

    let read_rows_bytes = api::ReadRowsRequest {
        terminal: Some(valid_key()),
        from: Some(0),
        count: 64,
        expected_epoch: Some(1),
    }
    .encode_to_vec();
    let decoded_read_rows = api::ReadRowsRequest::decode(read_rows_bytes.as_slice()).unwrap();
    assert!(ReadRows::parse(decoded_read_rows).is_ok());
    push_checked(read_rows_bytes);

    let press_bytes = api::PressRequest {
        terminal: Some(valid_key()),
        shown: Some(42),
        pressed: vec![
            api::Pressed {
                event: Some(api::pressed::Event::Key(valid_key_event())),
            },
            api::Pressed {
                event: Some(api::pressed::Event::Paste(api::Paste {
                    text: "hello\nworld".to_owned(),
                })),
            },
        ],
    }
    .encode_to_vec();
    let decoded_press = api::PressRequest::decode(press_bytes.as_slice()).unwrap();
    assert!(Press::parse(decoded_press).is_ok());
    push_checked(press_bytes);

    for new_terminal in [
        api::NewTerminalRequest {
            opens: Some(api::Opens {
                codex_worktree: None,
                cwd: "/tmp".to_owned(),
                launch: Some(api::opens::Launch::Direct(api::opens::Direct {
                    program: Some(api::Program {
                        argv: vec!["/bin/sh".to_owned(), "-c".to_owned(), "echo hi".to_owned()],
                    }),
                    ends: api::Ends::Holds.into(),
                    env: vec![api::EnvVar {
                        name: "LUNE_FUZZ_VAR".to_owned(),
                        value: "ok".to_owned(),
                    }],
                })),
            }),
            tag: b"work".to_vec(),
            size: Some(valid_size()),
        },
        api::NewTerminalRequest {
            opens: Some(api::Opens {
                codex_worktree: None,
                cwd: "/tmp".to_owned(),
                launch: Some(api::opens::Launch::ResumeInShell(
                    api::opens::ResumeInShell {
                        shell: "/bin/bash".to_owned(),
                        argv: Some(api::Program {
                            argv: vec!["nvim".to_owned(), "src/lib.rs".to_owned()],
                        }),
                    },
                )),
            }),
            tag: b"resume".to_vec(),
            size: Some(valid_size()),
        },
    ] {
        let bytes = new_terminal.encode_to_vec();
        let decoded = api::NewTerminalRequest::decode(bytes.as_slice()).unwrap();
        assert!(Opens::parse("opens", decoded.opens).is_ok());
        assert!(asked::tag_heard("tag", decoded.tag).is_ok());
        assert!(Size::parse("size", decoded.size).is_ok());
        push_checked(bytes);
    }

    let close_bytes = api::CloseTerminalRequest {
        terminal: Some(valid_key()),
    }
    .encode_to_vec();
    let decoded_close = api::CloseTerminalRequest::decode(close_bytes.as_slice()).unwrap();
    assert!(TerminalKey::parse("terminal", decoded_close.terminal).is_ok());
    push_checked(close_bytes);

    let size_bytes = api::SizeTerminalRequest {
        terminal: Some(valid_key()),
        size: Some(valid_size()),
    }
    .encode_to_vec();
    let decoded_size = api::SizeTerminalRequest::decode(size_bytes.as_slice()).unwrap();
    assert!(TerminalKey::parse("terminal", decoded_size.terminal).is_ok());
    assert!(Size::parse("size", decoded_size.size).is_ok());
    push_checked(size_bytes);

    let tag_bytes = api::TagTerminalRequest {
        terminal: Some(valid_key()),
        tag: b"renamed".to_vec(),
    }
    .encode_to_vec();
    let decoded_tag = api::TagTerminalRequest::decode(tag_bytes.as_slice()).unwrap();
    assert!(TerminalKey::parse("terminal", decoded_tag.terminal).is_ok());
    assert!(asked::tag_heard("tag", decoded_tag.tag).is_ok());
    push_checked(tag_bytes);

    let hello_bytes = api::FromViewer {
        event: Some(api::from_viewer::Event::Hello(api::Greeting {
            colours: Some(api::Colours {
                foreground: Some(api::Rgb {
                    red: 255,
                    green: 128,
                    blue: 0,
                }),
                background: Some(api::Rgb {
                    red: 10,
                    green: 20,
                    blue: 30,
                }),
            }),
            runs_in: Some(valid_key()),
        })),
    }
    .encode_to_vec();
    let decoded_hello = api::FromViewer::decode(hello_bytes.as_slice()).unwrap();
    assert!(asked::greeting(decoded_hello).is_ok());
    push_checked(hello_bytes);

    let showing_bytes = api::FromViewer {
        event: Some(api::from_viewer::Event::Showing(api::Showing {
            terminals: vec![valid_key()],
        })),
    }
    .encode_to_vec();
    let decoded_showing = api::FromViewer::decode(showing_bytes.as_slice()).unwrap();
    assert!(asked::viewer_heard(decoded_showing).is_ok());
    push_checked(showing_bytes);

    for typed_event in [
        api::typed::Event::Key(api::Key {
            press: api::Press::Repeat.into(),
            modifiers: None,
            key: Some(api::key::Key::Named(api::Named::Enter.into())),
            text: String::new(),
        }),
        api::typed::Event::Mouse(api::Mouse {
            modifiers: None,
            column: 10,
            row: 5,
            does: Some(api::mouse::Does::Press(api::Button::Left.into())),
        }),
        api::typed::Event::Mouse(api::Mouse {
            modifiers: None,
            column: 10,
            row: 5,
            does: Some(api::mouse::Does::Motion(api::Motion {
                held: Some(api::Button::Right.into()),
            })),
        }),
        api::typed::Event::Mouse(api::Mouse {
            modifiers: None,
            column: 10,
            row: 5,
            does: Some(api::mouse::Does::Wheel(api::Wheel::Down.into())),
        }),
        api::typed::Event::Paste(api::Paste {
            text: "pasted".to_owned(),
        }),
        api::typed::Event::Focus(api::Focus { focused: true }),
        api::typed::Event::Scroll(api::Scroll { back: -3 }),
    ] {
        let bytes = api::FromViewer {
            event: Some(api::from_viewer::Event::Typed(api::Typed {
                terminal: Some(valid_key()),
                event: Some(typed_event),
            })),
        }
        .encode_to_vec();
        let decoded = api::FromViewer::decode(bytes.as_slice()).unwrap();
        assert!(asked::viewer_heard(decoded).is_ok());
        push_checked(bytes);
    }

    let list_bytes = api::ListRequest {}.encode_to_vec();
    assert!(api::ListRequest::decode(list_bytes.as_slice()).is_ok());
    push_checked(list_bytes);

    let watch_bytes = api::WatchRequest {}.encode_to_vec();
    assert!(api::WatchRequest::decode(watch_bytes.as_slice()).is_ok());
    push_checked(watch_bytes);

    let info_bytes = api::InfoRequest {}.encode_to_vec();
    assert!(api::InfoRequest::decode(info_bytes.as_slice()).is_ok());
    push_checked(info_bytes);

    assert_ne!(seeds.len(), 0);
    seeds
}

fn assert_input_bounds(input: &Input, wire_len: usize) {
    match input {
        Input::Key { text, .. } => {
            if let Some(text) = text {
                assert_ne!(text, "");
                assert!(!text.chars().any(char::is_control));
                assert!(text.len() <= wire_len);
            }
        }
        Input::Paste(text) => {
            assert!(text.len() <= wire_len);
            assert!(text.len() <= MESSAGE_BYTES_MAX);
        }
        Input::Mouse { .. } | Input::Wheel { .. } | Input::Focus(_) | Input::Scroll(_) => {}
    }
}

fn assert_size_bounds(size: Size) {
    let (columns, rows) = size.get();
    assert!((1..=SIDE_MAX).contains(&columns));
    assert!((1..=SIDE_MAX).contains(&rows));
}

fn assert_tag_bounds(tag: &Tag) {
    let bytes = tag.said();
    assert!((1..=TAG_BYTES_MAX).contains(&bytes.len()));
}

fn assert_opens_bounds(opens: &Opens, wire_len: usize) {
    assert!(!opens.cwd.as_str().contains('\0'));
    assert!(Path::new(opens.cwd.as_str()).is_absolute());
    assert!(opens.cwd.as_str().len() <= wire_len);
    match &opens.launch {
        Launch::Direct { program, env, .. } => {
            assert_ne!(program.program(), "");
            assert!(!program.program().contains('\0'));
            let mut bytes = program.program().len();
            for arg in program.args() {
                assert!(!arg.contains('\0'));
                bytes += arg.len();
            }
            assert!(env.len() <= crate::asked::ENV_VARS_MAX);
            for entry in env {
                assert_ne!(entry.name(), "");
                assert!(!entry.name().contains('\0'));
                assert!(!entry.name().contains('='));
                assert!(!lune_protocol::env::MUX_RESERVED_ENV_NAMES.contains(&entry.name()));
                assert!(!entry.value().contains('\0'));
                assert!(entry.name().len() <= crate::asked::ENV_NAME_BYTES_MAX);
                assert!(entry.value().len() <= crate::asked::ENV_VALUE_BYTES_MAX);
                bytes += entry.name().len() + entry.value().len();
            }
            assert!(bytes <= wire_len);
            assert!(bytes <= MESSAGE_BYTES_MAX);
        }
        Launch::ResumeInShell { shell, resume } => {
            assert_ne!(shell.path(), "");
            assert!(!shell.path().contains('\0'));
            assert!(shell.path().len() <= wire_len);
            assert!((1..=ARGV_ELEMENTS_MAX).contains(&resume.words().len()));
            let bytes: usize = resume.words().iter().map(String::len).sum();
            assert!(bytes <= ARGV_BYTES_MAX);
        }
    }
}

fn fuzz_all_requests(seed: u64, iteration: usize, bytes: &[u8]) {
    assert!(bytes.len() <= MESSAGE_BYTES_MAX);
    let wire_len = bytes.len();

    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "DumpRequest",
            bytes,
        };
        if let Ok(request) = api::DumpRequest::decode(bytes) {
            let _ = Dumped::parse("dumped", request.dumped);
            let _ = TerminalKey::parse("terminal", request.terminal);
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "LookRequest",
            bytes,
        };
        if let Ok(request) = api::LookRequest::decode(bytes) {
            let _ = TerminalKey::parse("terminal", request.terminal);
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "ReadRowsRequest",
            bytes,
        };
        if let Ok(request) = api::ReadRowsRequest::decode(bytes)
            && let Ok(read) = ReadRows::parse(request)
        {
            assert!((1..=READ_ROWS_MAX).contains(&read.count.get()));
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "PressRequest",
            bytes,
        };
        if let Ok(request) = api::PressRequest::decode(bytes)
            && let Ok(press) = Press::parse(request)
        {
            assert!((1..=PRESSED_MAX).contains(&press.inputs.len()));
            for input in &press.inputs {
                assert_input_bounds(input, wire_len);
            }
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "NewTerminalRequest",
            bytes,
        };
        if let Ok(request) = api::NewTerminalRequest::decode(bytes) {
            if let Ok(opens) = Opens::parse("opens", request.opens) {
                assert_opens_bounds(&opens, wire_len);
            }
            if let Ok(tag) = asked::tag_heard("tag", request.tag) {
                assert_tag_bounds(&tag);
            }
            if let Ok(size) = Size::parse("size", request.size) {
                assert_size_bounds(size);
            }
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "CloseTerminalRequest",
            bytes,
        };
        if let Ok(request) = api::CloseTerminalRequest::decode(bytes) {
            let _ = TerminalKey::parse("terminal", request.terminal);
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "SizeTerminalRequest",
            bytes,
        };
        if let Ok(request) = api::SizeTerminalRequest::decode(bytes) {
            let _ = TerminalKey::parse("terminal", request.terminal);
            if let Ok(size) = Size::parse("size", request.size) {
                assert_size_bounds(size);
            }
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "TagTerminalRequest",
            bytes,
        };
        if let Ok(request) = api::TagTerminalRequest::decode(bytes) {
            let _ = TerminalKey::parse("terminal", request.terminal);
            if let Ok(tag) = asked::tag_heard("tag", request.tag) {
                assert_tag_bounds(&tag);
            }
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "FromViewer",
            bytes,
        };
        if let Ok(message) = api::FromViewer::decode(bytes) {
            let greeted = asked::greeting(message.clone());
            let heard = asked::viewer_heard(message);
            if greeted.is_ok() {
                assert!(
                    heard.is_err(),
                    "a FromViewer message cannot be both a hello and a post-hello event"
                );
            }
            if let Ok(heard) = heard {
                match heard {
                    ViewerHeard::Showing(keys) => assert!(keys.len() <= SHOWN_MAX),
                    ViewerHeard::Typed(_, input) => assert_input_bounds(&input, wire_len),
                }
            }
        }
    }
    {
        let _guard = SeedGuard {
            suite: SUITE_NAME,
            seed,
            iteration,
            target: "EmptyRequests",
            bytes,
        };
        let _ = api::ListRequest::decode(bytes);
        let _ = api::WatchRequest::decode(bytes);
        let _ = api::InfoRequest::decode(bytes);
    }
}

fn drive(seed: u64, runs: NonZeroUsize) {
    let mut rng = Rng::new(seed);
    let seeds = corpus();
    assert_ne!(seeds.len(), 0);
    for (index, valid) in seeds.iter().enumerate() {
        fuzz_all_requests(seed, index, valid);
    }
    for iteration in 0..runs.get() {
        let bytes = match rng.next_usize(4) {
            0 => rng.random_bytes(512),
            1 => rng.random_wire(512, WIRE_DEPTH_MAX, WIRE_PROFILE),
            2 => rng.mutate(&seeds, FUZZ_BYTES_MAX, WIRE_PROFILE),
            _ => rng.mutate_wire(&seeds, FUZZ_BYTES_MAX, WIRE_PROFILE),
        };
        fuzz_all_requests(seed, iteration, &bytes);
    }
}

#[test]
fn client_requests_decode_and_parse_within_bounds() {
    for seed in FIXED_SEEDS {
        drive(seed, RUNS_SHORT_PER_SEED);
    }
}

#[test]
fn repeated_empty_wire_elements_refuse_past_their_bounds() {
    let mut many_pressed = api::PressRequest {
        terminal: Some(valid_key()),
        shown: Some(1),
        pressed: Vec::new(),
    }
    .encode_to_vec();
    for _ in 0..=PRESSED_MAX * 4 {
        many_pressed.extend_from_slice(&[0x1a, 0x00]);
    }
    assert!(many_pressed.len() <= MESSAGE_BYTES_MAX);
    let decoded = api::PressRequest::decode(many_pressed.as_slice()).unwrap();
    assert!(Press::parse(decoded).is_err());

    let mut showing_inner = Vec::new();
    for _ in 0..=SHOWN_MAX * 4 {
        showing_inner.extend_from_slice(&[0x0a, 0x00]);
    }
    let mut many_shown = Vec::new();
    many_shown.push(0x12);
    encode_varint(&mut many_shown, showing_inner.len() as u64);
    many_shown.extend_from_slice(&showing_inner);
    assert!(many_shown.len() <= MESSAGE_BYTES_MAX);
    let decoded = api::FromViewer::decode(many_shown.as_slice()).unwrap();
    assert!(asked::viewer_heard(decoded).is_err());

    let huge_tag = api::TagTerminalRequest {
        terminal: Some(valid_key()),
        tag: vec![b't'; TAG_BYTES_MAX + 1],
    }
    .encode_to_vec();
    assert!(huge_tag.len() <= MESSAGE_BYTES_MAX);
    let decoded = api::TagTerminalRequest::decode(huge_tag.as_slice()).unwrap();
    assert!(asked::tag_heard("tag", decoded.tag).is_err());
}

#[test]
#[ignore = "long seeded fuzz run; set LUNE_FUZZ_SEED and LUNE_FUZZ_RUNS to control"]
fn client_requests_fuzz_long() {
    let seed = env_u64("LUNE_FUZZ_SEED", SEED_LONG_DEFAULT).unwrap_or_else(|why| panic!("{why}"));
    let runs = env_nonzero_usize("LUNE_FUZZ_RUNS", RUNS_LONG_DEFAULT)
        .unwrap_or_else(|why| panic!("{why}"));
    drive(seed, runs);
}
