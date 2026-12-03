use std::env;
use std::fmt::Write as _;
use std::time::{Duration, Instant, SystemTime};

use lune_domain::mux::{OwnMade, TerminalKey};
use lune_domain::projects::PATH_BYTES_MAX;
use lune_protocol::program_resume::{
    ProcStart, ProcessArgv, ProcessExe, ProcessName, ProcessPid, ProcessPlacement,
    RECORDS_PER_TERMINAL_MAX, ReportedAt, ResumeArgv, ResumeCwd, ResumeCwdSource, ResumeRecord,
    TerminalResumes,
};
use lune_protocol::program_status::{
    AppName, ChildId, ChildProgramStatus, Message, OscBlockedKind, ProgramPhase, ProgramStatus,
    ProgramStatuses, Progress, Title,
};
use lune_protocol::shell::{Doing, Ending as ShellEnding, Front};
use lune_protocol::{
    CLIPBOARD_BYTES_MAX, MUX_TERMINALS_MAX, PROGRAM_STATUS_RECORDS_MAX, RPC_MESSAGE_BYTES_MAX,
};
use prost::Message as _;

use super::api;
use super::frames::{Frame, Line, Rows, SIDE_MAX, Shows, size_heard};
use super::server::{Heard, Is, Shown, heard, tags_of, terminals};
use super::viewer::{ViewerEvent, to_viewer_heard};
use crate::release;

const FIXED_SEEDS: [u64; 4] = [
    0x1015_1001_a1b2_c3d4,
    0x1015_1002_5e6f_7081,
    0x1015_1003_92a3_b4c5,
    0x1015_1004_d6e7_f809,
];

const SHORT_RUNS_PER_SEED: usize = 512;

const LONG_RUNS_DEFAULT: usize = 50_000;

const LONG_SEED_DEFAULT: u64 = 0x1015_5e70_0000_0001;

const FUZZ_BYTES_MAX: usize = 4096;

const WIRE_DEPTH_MAX: usize = 8;

const _: () = assert!(FUZZ_BYTES_MAX <= RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(SHORT_RUNS_PER_SEED > 0);
const _: () = assert!(LONG_RUNS_DEFAULT >= SHORT_RUNS_PER_SEED);

const INTERESTING_BYTES: [u8; 16] = [
    0x00, 0x01, 0x08, 0x0a, 0x10, 0x12, 0x18, 0x1a, 0x20, 0x22, 0x28, 0x2a, 0x7f, 0x80, 0xfe, 0xff,
];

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

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_u8(&mut self) -> u8 {
        self.next_u64() as u8
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        assert!(bound > 0);
        (self.next_u64() % (bound as u64)) as usize
    }

    fn random_bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = self.next_usize(max_len + 1);
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.next_u8());
        }
        out
    }

    fn random_wire(&mut self, max_len: usize, depth: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let fields = self.next_usize(14);
        for _ in 0..fields {
            if out.len() >= max_len {
                break;
            }
            let field_num = (self.next_usize(12) + 1) as u64;
            let wire_type = match self.next_usize(4) {
                0 => 0u64,
                1 => 2u64,
                2 => 5u64,
                _ => 1u64,
            };
            encode_varint(&mut out, (field_num << 3) | wire_type);
            match wire_type {
                0 => {
                    let value = if self.next_usize(3) == 0 {
                        INTERESTING_VARINTS[self.next_usize(INTERESTING_VARINTS.len())]
                    } else {
                        self.next_u64()
                    };
                    encode_varint(&mut out, value);
                }
                1 => out.extend_from_slice(&self.next_u64().to_le_bytes()),
                5 => out.extend_from_slice(&(self.next_u64() as u32).to_le_bytes()),
                _ => {
                    let room = max_len.saturating_sub(out.len() + 4);
                    let chunk = if depth > 0 && self.next_usize(2) == 0 && room > 0 {
                        self.random_wire(room.min(128), depth - 1)
                    } else if self.next_usize(3) == 0 {
                        b"/w\0\x1b[2J\xe2\x80\xae".to_vec()
                    } else {
                        self.random_bytes(room.min(64))
                    };
                    encode_varint(&mut out, chunk.len() as u64);
                    out.extend_from_slice(&chunk);
                }
            }
        }
        out.truncate(max_len);
        out
    }

    fn mutate(&mut self, corpus: &[Vec<u8>], max_len: usize) -> Vec<u8> {
        assert_ne!(corpus.len(), 0);
        let mut data = corpus[self.next_usize(corpus.len())].clone();
        let edits = self.next_usize(6) + 1;
        for _ in 0..edits {
            match self.next_usize(8) {
                0 if !data.is_empty() => {
                    let index = self.next_usize(data.len());
                    data[index] ^= 1u8 << self.next_usize(8);
                }
                1 if !data.is_empty() => {
                    let index = self.next_usize(data.len());
                    data[index] = if self.next_usize(2) == 0 {
                        INTERESTING_BYTES[self.next_usize(INTERESTING_BYTES.len())]
                    } else {
                        self.next_u8()
                    };
                }
                2 => {
                    let mut varint = Vec::new();
                    let value = INTERESTING_VARINTS[self.next_usize(INTERESTING_VARINTS.len())];
                    encode_varint(&mut varint, value);
                    let at = self.next_usize(data.len() + 1);
                    let drop_len = varint.len().min(data.len() - at);
                    data.splice(at..at + drop_len, varint);
                }
                3 if !data.is_empty() => {
                    let new_len = self.next_usize(data.len());
                    data.truncate(new_len);
                }
                4 if !data.is_empty() => {
                    let start = self.next_usize(data.len());
                    let max_remove = (data.len() - start).min(16);
                    let remove = self.next_usize(max_remove) + 1;
                    data.drain(start..start + remove);
                }
                5 => {
                    let at = self.next_usize(data.len() + 1);
                    let insert = if self.next_usize(2) == 0 {
                        let special = [0x00u8, 0x1b, b'\r', b'\n', b'/', 0xe2, 0x80, 0xae];
                        vec![special[self.next_usize(special.len())]]
                    } else {
                        self.random_bytes(8)
                    };
                    data.splice(at..at, insert);
                }
                6 if !data.is_empty() => {
                    let start = self.next_usize(data.len());
                    let end = (start + self.next_usize(16) + 1).min(data.len());
                    let piece = data[start..end].to_vec();
                    let repeats = self.next_usize(64) + 2;
                    for _ in 0..repeats {
                        if data.len() + piece.len() > max_len {
                            break;
                        }
                        data.extend_from_slice(&piece);
                    }
                }
                _ => {
                    let other = &corpus[self.next_usize(corpus.len())];
                    if !other.is_empty() {
                        let start = self.next_usize(other.len());
                        let end =
                            (start + self.next_usize(other.len() - start) + 1).min(other.len());
                        let at = self.next_usize(data.len() + 1);
                        data.splice(at..at, other[start..end].iter().copied());
                    }
                }
            }
            if data.len() > max_len {
                data.truncate(max_len);
            }
        }
        data
    }
}

enum WireValue {
    Varint(u64),
    Fixed64([u8; 8]),
    Bytes(Vec<u8>),
    Fixed32([u8; 4]),
}

struct WireField {
    tag: u64,
    value: WireValue,
}

fn read_varint(bytes: &[u8], offset: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    while *offset < bytes.len() && shift < 64 {
        let byte = bytes[*offset];
        *offset += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

fn decode_wire(bytes: &[u8]) -> Option<Vec<WireField>> {
    let mut offset = 0;
    let mut fields = Vec::new();
    while offset < bytes.len() {
        let tag = read_varint(bytes, &mut offset)?;
        if (tag >> 3) == 0 {
            return None;
        }
        let value = match tag & 7 {
            0 => WireValue::Varint(read_varint(bytes, &mut offset)?),
            1 => {
                let end = offset.checked_add(8)?;
                let chunk: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
                offset = end;
                WireValue::Fixed64(chunk)
            }
            2 => {
                let len = usize::try_from(read_varint(bytes, &mut offset)?).ok()?;
                let end = offset.checked_add(len)?;
                let chunk = bytes.get(offset..end)?.to_vec();
                offset = end;
                WireValue::Bytes(chunk)
            }
            5 => {
                let end = offset.checked_add(4)?;
                let chunk: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
                offset = end;
                WireValue::Fixed32(chunk)
            }
            _ => return None,
        };
        fields.push(WireField { tag, value });
    }
    Some(fields)
}

fn encode_varint(out: &mut Vec<u8>, mut value: u64) {
    for _ in 0..10 {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn encode_wire(fields: &[WireField], max_len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        let before = out.len();
        encode_varint(&mut out, field.tag);
        match &field.value {
            WireValue::Varint(v) => encode_varint(&mut out, *v),
            WireValue::Fixed64(b) => out.extend_from_slice(b),
            WireValue::Bytes(b) => {
                encode_varint(&mut out, b.len() as u64);
                out.extend_from_slice(b);
            }
            WireValue::Fixed32(b) => out.extend_from_slice(b),
        }
        if out.len() > max_len {
            out.truncate(before);
            break;
        }
    }
    out
}

fn mutate_wire_fields(rng: &mut Rng, fields: &mut Vec<WireField>, max_len: usize, depth: usize) {
    if fields.is_empty() {
        return;
    }
    let index = rng.next_usize(fields.len());
    if depth > 0
        && rng.next_usize(4) != 0
        && let WireValue::Bytes(payload) = &mut fields[index].value
        && let Some(mut nested) = decode_wire(payload)
        && !nested.is_empty()
    {
        mutate_wire_fields(rng, &mut nested, max_len, depth - 1);
        *payload = encode_wire(&nested, max_len);
        return;
    }
    match rng.next_usize(7) {
        0..=2 => match &mut fields[index].value {
            WireValue::Varint(value) => {
                *value = match rng.next_usize(4) {
                    0 | 1 => INTERESTING_VARINTS[rng.next_usize(INTERESTING_VARINTS.len())],
                    2 => *value ^ (1u64 << rng.next_usize(64)),
                    _ => value.wrapping_add(1),
                };
            }
            WireValue::Bytes(payload) => match rng.next_usize(4) {
                0 => payload.clear(),
                1 => payload.push(0x00),
                2 => payload.extend_from_slice(b"\x1b[2J\r\n\xe2\x80\xae"),
                _ => *payload = rng.random_bytes(32),
            },
            WireValue::Fixed64(bytes) => {
                bytes[rng.next_usize(8)] ^= 1u8 << rng.next_usize(8);
            }
            WireValue::Fixed32(bytes) => {
                bytes[rng.next_usize(4)] ^= 1u8 << rng.next_usize(8);
            }
        },
        3 => {
            let repeats = rng.next_usize(32) + 1;
            for _ in 0..repeats {
                if fields.len() >= 256 {
                    break;
                }
                let cloned = match &fields[index].value {
                    WireValue::Varint(v) => WireValue::Varint(*v),
                    WireValue::Fixed64(b) => WireValue::Fixed64(*b),
                    WireValue::Bytes(b) => WireValue::Bytes(b.clone()),
                    WireValue::Fixed32(b) => WireValue::Fixed32(*b),
                };
                fields.push(WireField {
                    tag: fields[index].tag,
                    value: cloned,
                });
            }
        }
        4 => {
            fields.remove(index);
        }
        5 => {
            let wire_type = fields[index].tag & 7;
            let field_num = (rng.next_usize(12) + 1) as u64;
            fields[index].tag = (field_num << 3) | wire_type;
        }
        _ => {
            let field_num = (rng.next_usize(12) + 1) as u64;
            let value = INTERESTING_VARINTS[rng.next_usize(INTERESTING_VARINTS.len())];
            fields.push(WireField {
                tag: field_num << 3,
                value: WireValue::Varint(value),
            });
        }
    }
}

impl Rng {
    fn mutate_wire(&mut self, corpus: &[Vec<u8>], max_len: usize) -> Vec<u8> {
        let seed = &corpus[self.next_usize(corpus.len())];
        let Some(mut fields) = decode_wire(seed) else {
            return self.mutate(corpus, max_len);
        };
        let edits = self.next_usize(4) + 1;
        for _ in 0..edits {
            mutate_wire_fields(self, &mut fields, max_len, WIRE_DEPTH_MAX);
        }
        encode_wire(&fields, max_len)
    }
}

struct SeedGuard<'a> {
    seed: u64,
    iteration: usize,
    target: &'static str,
    bytes: &'a [u8],
}

impl Drop for SeedGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut hex = String::with_capacity(self.bytes.len().min(256) * 2);
            for byte in self.bytes.iter().take(256) {
                let _ = write!(hex, "{byte:02x}");
            }
            eprintln!(
                "luned mux wire fuzz failed: LUNE_FUZZ_SEED=0x{:016x} iteration={} target={} len={} hex={}",
                self.seed,
                self.iteration,
                self.target,
                self.bytes.len(),
                hex,
            );
        }
    }
}

fn valid_key(id: u32) -> api::TerminalKey {
    TerminalKey {
        id: std::num::NonZeroU32::new(id).unwrap(),
        made: OwnMade::from_nanos(1_700_000_000_123_456_789),
    }
    .said()
}

fn valid_line() -> api::Line {
    api::Line {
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
    }
}

fn valid_terminal(id: u32, running: bool) -> api::Terminal {
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let statuses = ProgramStatuses {
        root: Some(ProgramStatus {
            phase: ProgramPhase::Working {
                progress: Progress::new(40),
            },
            app: Some(AppName::parse("claude").unwrap()),
            title: Some(Title::parse("title", "building").unwrap()),
            at: Some(at),
        }),
        children: vec![ChildProgramStatus {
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
    };
    let program = if running {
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
        })
    } else {
        api::terminal::Program::Ended(api::Exit {
            how: Some(api::exit::How::Code(0)),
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
        statuses: statuses.to_mux(),
        tty: Some("/dev/pts/1".to_owned()),
    }
}

fn corpus() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    let mut push = |bytes: Vec<u8>| {
        assert!(bytes.len() <= RPC_MESSAGE_BYTES_MAX);
        seeds.push(bytes);
    };

    push(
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
        }
        .encode_to_vec(),
    );
    push(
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
        }
        .encode_to_vec(),
    );
    push(
        api::ToViewer {
            event: Some(api::to_viewer::Event::Copied(api::Copied {
                terminal: Some(valid_key(1)),
                text: "copied text".to_owned(),
            })),
        }
        .encode_to_vec(),
    );
    push(
        api::ToViewer {
            event: Some(api::to_viewer::Event::Refused(api::Refused {
                reason: "too busy".to_owned(),
            })),
        }
        .encode_to_vec(),
    );
    push(
        api::ToViewer {
            event: Some(api::to_viewer::Event::Closed(api::Closed {
                terminal: Some(valid_key(1)),
            })),
        }
        .encode_to_vec(),
    );

    let listing = api::Listing {
        terminals: vec![valid_terminal(1, true), valid_terminal(2, false)],
    };
    push(listing.encode_to_vec());
    push(
        api::Watched {
            is: Some(api::watched::Is::Listing(listing)),
        }
        .encode_to_vec(),
    );
    push(
        api::Watched {
            is: Some(api::watched::Is::Ended(api::watched::Ended {
                why: Some(api::watched::ended::Why::Emptied(api::watched::Emptied {})),
            })),
        }
        .encode_to_vec(),
    );
    push(
        api::Watched {
            is: Some(api::watched::Is::Ended(api::watched::Ended {
                why: Some(api::watched::ended::Why::Unreached(
                    api::watched::Unreached {
                        why: "socket unlinked".to_owned(),
                    },
                )),
            })),
        }
        .encode_to_vec(),
    );

    let ended = Doing::Ended {
        command: None,
        at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        ending: Some(ShellEnding::Exited(0)),
        took: Duration::from_secs(5),
    }
    .to_mux();
    push(
        api::Listing {
            terminals: vec![api::Terminal {
                key: Some(valid_key(4)),
                cwd: "/w".to_owned(),
                program: Some(api::terminal::Program::Runs(api::Running {
                    pid: 55,
                    foreground: None,
                    ran: Some(ended),
                    resumes: None,
                })),
                ..api::Terminal::default()
            }],
        }
        .encode_to_vec(),
    );

    let going = Doing::Going {
        command: lune_protocol::said::Said::new("make".to_owned()),
        since: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        front: Front::Working,
    }
    .to_mux();
    push(
        api::Listing {
            terminals: vec![api::Terminal {
                key: Some(valid_key(3)),
                cwd: "/w".to_owned(),
                program: Some(api::terminal::Program::Runs(api::Running {
                    pid: 55,
                    foreground: None,
                    ran: Some(going),
                    resumes: None,
                })),
                ..api::Terminal::default()
            }],
        }
        .encode_to_vec(),
    );

    push(
        api::NewTerminalResponse {
            terminal: Some(valid_key(9)),
        }
        .encode_to_vec(),
    );
    push(
        api::DumpResponse {
            text: "\x1b[2Jhello".to_owned(),
            size: Some(api::Size {
                columns: 80,
                rows: 24,
            }),
        }
        .encode_to_vec(),
    );
    push(
        api::Looked {
            text: "prompt> ".to_owned(),
            shown: 12,
        }
        .encode_to_vec(),
    );
    push(
        api::InfoResponse {
            version: "0.3.0".to_owned(),
            built: Some(1_793_301_121),
        }
        .encode_to_vec(),
    );
    push(api::PressResponse {}.encode_to_vec());
    push(api::CloseTerminalResponse {}.encode_to_vec());
    push(api::SizeTerminalResponse {}.encode_to_vec());
    push(api::TagTerminalResponse {}.encode_to_vec());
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
        assert!(terminal.tag.len() <= wire_len);
        assert!(terminal.statuses.children.len() <= PROGRAM_STATUS_RECORDS_MAX);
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
        if let Is::Running { resumes, .. } = &terminal.is
            && let Some(resumes) = resumes
        {
            assert!(resumes.count() <= RECORDS_PER_TERMINAL_MAX);
        }
    }
}

fn fuzz_all_server_messages(seed: u64, iteration: usize, bytes: &[u8], since: Instant) {
    assert!(bytes.len() <= RPC_MESSAGE_BYTES_MAX);
    let wire_len = bytes.len();

    {
        let _guard = SeedGuard {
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
                ViewerEvent::Closed => {}
            }
        }
    }
    {
        let _guard = SeedGuard {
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
            seed,
            iteration,
            target: "Listing",
            bytes,
        };
        if let Ok(listing) = api::Listing::decode(bytes) {
            if let Ok(tags) = tags_of(listing.terminals.clone()) {
                assert!(tags.len() <= MUX_TERMINALS_MAX);
            }
            assert_terminals_bounds(listing.terminals, wire_len);
        }
    }
    {
        let _guard = SeedGuard {
            seed,
            iteration,
            target: "NewTerminalResponse",
            bytes,
        };
        if let Ok(resp) = api::NewTerminalResponse::decode(bytes) {
            let _ = TerminalKey::read(resp.terminal);
        }
    }
    {
        let _guard = SeedGuard {
            seed,
            iteration,
            target: "DumpResponse",
            bytes,
        };
        if let Ok(resp) = api::DumpResponse::decode(bytes) {
            assert!(resp.text.len() <= wire_len);
            if let Ok(size) = size_heard("a dump of a screen", resp.size) {
                let (columns, rows) = size.get();
                assert!((1..=SIDE_MAX).contains(&columns));
                assert!((1..=SIDE_MAX).contains(&rows));
            }
        }
    }
    {
        let _guard = SeedGuard {
            seed,
            iteration,
            target: "Looked",
            bytes,
        };
        if let Ok(resp) = api::Looked::decode(bytes) {
            assert!(resp.text.len() <= wire_len);
            let _ = Shown::of(resp.shown);
        }
    }
    {
        let _guard = SeedGuard {
            seed,
            iteration,
            target: "InfoResponse",
            bytes,
        };
        if let Ok(resp) = api::InfoResponse::decode(bytes) {
            assert!(resp.version.len() <= wire_len);
            let _ = release::of(&resp.version, resp.built);
        }
    }
    {
        let _guard = SeedGuard {
            seed,
            iteration,
            target: "EmptyResponses",
            bytes,
        };
        let _ = api::PressResponse::decode(bytes);
        let _ = api::CloseTerminalResponse::decode(bytes);
        let _ = api::SizeTerminalResponse::decode(bytes);
        let _ = api::TagTerminalResponse::decode(bytes);
    }
}

fn drive(seed: u64, runs: usize) {
    lune_protocol::stamp!();
    let since = Instant::now();
    let mut rng = Rng::new(seed);
    let seeds = corpus();
    for (index, valid) in seeds.iter().enumerate() {
        fuzz_all_server_messages(seed, index, valid, since);
    }
    for iteration in 0..runs {
        let bytes = match rng.next_usize(4) {
            0 => rng.random_bytes(512),
            1 => rng.random_wire(512, WIRE_DEPTH_MAX),
            2 => rng.mutate(&seeds, FUZZ_BYTES_MAX),
            _ => rng.mutate_wire(&seeds, FUZZ_BYTES_MAX),
        };
        fuzz_all_server_messages(seed, iteration, &bytes, since);
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    let Ok(raw) = env::var(name) else {
        return default;
    };
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
            .unwrap_or_else(|error| panic!("{name}={raw:?} is not a hex u64: {error}"))
    } else {
        trimmed
            .parse::<u64>()
            .unwrap_or_else(|error| panic!("{name}={raw:?} is not a u64: {error}"))
    }
}

#[test]
fn server_messages_decode_and_parse_within_bounds() {
    for seed in FIXED_SEEDS {
        drive(seed, SHORT_RUNS_PER_SEED);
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
    let listing = api::Listing::decode(seed_bytes).unwrap();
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
                cwd: "/w".to_owned(),
                program: Some(api::terminal::Program::Ended(api::Exit::default())),
                ..api::Terminal::default()
            })
            .collect(),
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
#[ignore = "long seeded fuzz run; set LUNE_FUZZ_SEED and LUNE_FUZZ_RUNS to control"]
fn server_messages_fuzz_long() {
    let seed = env_u64("LUNE_FUZZ_SEED", LONG_SEED_DEFAULT);
    let runs = usize::try_from(env_u64("LUNE_FUZZ_RUNS", LONG_RUNS_DEFAULT as u64)).unwrap();
    drive(seed, runs);
}
