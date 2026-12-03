use std::collections::hash_map::RandomState;
use std::env;
use std::hash::{BuildHasher as _, Hasher as _};
use std::io::Write as _;
use std::num::NonZeroU16;
use std::ops::RangeInclusive;
use std::panic::{self, AssertUnwindSafe};

use lune_protocol::grapheme::Grapheme;
use lune_protocol::made::Made;

use super::{Draw, Ending, Pushed, RgbColor, SCROLLBACK_BYTES_NONE, Screen, Since, Size, View};
use crate::api;
use crate::asked::{SIDE_MAX, TerminalKey};
use crate::frame::{self, Flags, Scrollback};
use crate::id::TerminalId;
use crate::marks::RESUME_REPORTS_PER_TURN_MAX;

const COLUMNS_MIN: u16 = 1;
const COLUMNS_MAX: u16 = 12;
const ROWS_MIN: u16 = 1;
const ROWS_MAX: u16 = 6;

const SCROLLBACK_BYTES_CHOICES: [usize; 4] = [SCROLLBACK_BYTES_NONE, 2_048, 4_096, 12_288];

const CHUNKS_PER_WRITE_MIN: usize = 1;
const CHUNKS_PER_WRITE_MAX: usize = 6;
const WRITE_BYTES_MAX: usize = 4_096;
const RAW_BYTES_MAX: usize = 8;
const CSI_PARAMETERS_COUNT_MAX: usize = 3;
const CSI_PARAMETER_VALUE_MAX: u16 = 15;

const LONG_RUNS_DEFAULT: usize = 5_000;
const LONG_RUNS_MAX: usize = 10_000_000;
const STEPS_SHORT: usize = 100;
const STEPS_LONG_DEFAULT: usize = 120;
const STEPS_MAX: usize = 10_000;

const SEED_ENV: &str = "LUNE_MUX_FUZZ_SEED";
const RUNS_ENV: &str = "LUNE_MUX_FUZZ_RUNS";
const STEPS_ENV: &str = "LUNE_MUX_FUZZ_STEPS";

const SHORT_SEEDS: &[u64] = &[
    0,
    1,
    2,
    3,
    4,
    5,
    7,
    13,
    21,
    42,
    64,
    99,
    128,
    255,
    384,
    390,
    512,
    760,
    967,
    1014,
    1015,
    2027,
    7501,
    7577,
    0x0000_0000_0001_0001,
    0x0123_4567_89ab_cdef,
    0x1234_5678_9abc_def0,
    0x5eed_f00d_1337_c0de,
    0x9e37_79b9_7f4a_7c15,
    0xdead_beef_cafe_babe,
    0xfedc_ba98_7654_3210,
    0xffff_ffff_ffff_ffff,
];

const DICTIONARY: &[&[u8]] = &[
    b"a",
    b" ",
    b"hello",
    b"0123456789abcdef",
    b"\r",
    b"\n",
    b"\r\n",
    b"\t",
    b"\x08",
    b"\x07",
    b"\x0b",
    b"\x0c",
    b"\x00",
    "中".as_bytes(),
    "日本語".as_bytes(),
    "한글".as_bytes(),
    "👍".as_bytes(),
    "👍🏽".as_bytes(),
    "👨\u{200d}👩\u{200d}👧".as_bytes(),
    "e\u{0301}".as_bytes(),
    "☺\u{200d}👍".as_bytes(),
    "👍\u{fe0e}".as_bytes(),
    "👍\u{fe0f}".as_bytes(),
    "🇺🇸".as_bytes(),
    "\u{0301}".as_bytes(),
    "\u{200d}".as_bytes(),
    "\u{fe0e}".as_bytes(),
    "\u{fe0f}".as_bytes(),
    "🏽".as_bytes(),
    b"\xff",
    b"\xfe\x80",
    b"\xc3",
    b"\x1b[H",
    b"\x1b[1;1H",
    b"\x1b[2;3H",
    b"\x1b[99;99H",
    b"\x1b[A",
    b"\x1b[B",
    b"\x1b[C",
    b"\x1b[D",
    b"\x1b[999C",
    b"\x1b[E",
    b"\x1b[F",
    b"\x1b[G",
    b"\x1b[d",
    b"\x1b[s",
    b"\x1b[u",
    b"\x1b7",
    b"\x1b8",
    b"\x1b[J",
    b"\x1b[0J",
    b"\x1b[1J",
    b"\x1b[2J",
    b"\x1b[3J",
    b"\x1b[K",
    b"\x1b[0K",
    b"\x1b[1K",
    b"\x1b[2K",
    b"\x1b[L",
    b"\x1b[2L",
    b"\x1b[M",
    b"\x1b[2M",
    b"\x1b[@",
    b"\x1b[2@",
    b"\x1b[P",
    b"\x1b[2P",
    b"\x1b[X",
    b"\x1b[2X",
    b"\x1b[S",
    b"\x1b[2S",
    b"\x1b[T",
    b"\x1b[2T",
    b"\x1bD",
    b"\x1bM",
    b"\x1bE",
    b"\x1b[b",
    b"\x1b[2b",
    b"\x1b[3b",
    b"\x1b[8b",
    b"\x1b[0m",
    b"\x1b[1m",
    b"\x1b[2m",
    b"\x1b[3m",
    b"\x1b[4m",
    b"\x1b[4:2m",
    b"\x1b[4:3m",
    b"\x1b[4:4m",
    b"\x1b[4:5m",
    b"\x1b[5m",
    b"\x1b[7m",
    b"\x1b[8m",
    b"\x1b[9m",
    b"\x1b[53m",
    b"\x1b[31m",
    b"\x1b[44m",
    b"\x1b[38;5;200m",
    b"\x1b[48;5;12m",
    b"\x1b[38;2;1;2;3m",
    b"\x1b[48;2;9;8;7m",
    b"\x1b[58;2;255;0;128m",
    b"\x1b[59m",
    b"\x1b[?25h",
    b"\x1b[?25l",
    b"\x1b[0 q",
    b"\x1b[1 q",
    b"\x1b[2 q",
    b"\x1b[3 q",
    b"\x1b[4 q",
    b"\x1b[5 q",
    b"\x1b[6 q",
    b"\x1b[?7h",
    b"\x1b[?7l",
    b"\x1b[?6h",
    b"\x1b[?6l",
    b"\x1b[?45h",
    b"\x1b[?45l",
    b"\x1b[4h",
    b"\x1b[4l",
    b"\x1b[?40h",
    b"\x1b[?40l",
    b"\x1b[?3h",
    b"\x1b[?3l",
    b"\x1b[?2027h",
    b"\x1b[?2027l",
    b"\x1b[?2026h",
    b"\x1b[?2026l",
    b"\x1b[?2048h",
    b"\x1b[?2048l",
    b"\x1b[?1000h",
    b"\x1b[?1000l",
    b"\x1b[?1002h",
    b"\x1b[?1003h",
    b"\x1b[?1006h",
    b"\x1b[?1006l",
    b"\x1b[?1004h",
    b"\x1b[?1004l",
    b"\x1b[?1007h",
    b"\x1b[?1007l",
    b"\x1b[c",
    b"\x1b[>c",
    b"\x1b[>q",
    b"\x1b[6n",
    b"\x1b[5n",
    b"\x1bc",
    b"\x1b[!p",
    b"\x1b[r",
    b"\x1b[1;2r",
    b"\x1b[1;3r",
    b"\x1b[2;4r",
    b"\x1b[2;3r",
    b"\x1b[?69h",
    b"\x1b[?69l",
    b"\x1b[1;3s",
    b"\x1b[2;5s",
    b"\x1b[3;9s",
    b"\x1b[?47h",
    b"\x1b[?47l",
    b"\x1b[?1047h",
    b"\x1b[?1047l",
    b"\x1b[?1049h",
    b"\x1b[?1049l",
    b"\x1b[?2004h",
    b"\x1b[?2004l",
    b"\x1b[200~",
    b"\x1b[201~",
    b"\x1b[200~pasted\r\nline\x1b[201~",
    "\x1b[200~👍🏽中\x1b[201~".as_bytes(),
    b"\x1b]0;title\x07",
    "\x1b]2;日本語\x1b\\".as_bytes(),
    b"\x7f",
    "\u{0080}".as_bytes(),
    "\u{009b}".as_bytes(),
    b"\x1b]0;\xfe\x07",
    b"\x1b]7;file://host/tmp\x07",
    b"\x1b]7;file://h/\xfe\x07",
    b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\",
    b"\x1b]52;c;aGVsbG8=\x07",
    b"\x1b]52;;Y2Fmw6k=\x1b\\",
    b"\x1b]52;c;\x07",
    b"\x1b]52;c;?\x07",
    b"\x1b]52;p;aGVsbG8=\x07",
    b"\x1b]52;c;!!!\x07",
    b"\x1b]52;;Y2Fm6Q==\x1b\\",
    b"\x1b]5522;type=write:id=a\x1b\\",
    b"\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;SGk=\x1b\\",
    b"\x1b]5522;type=wdata\x1b\\",
    b"\x1b]5522;type=write:loc=primary:id=b\x1b\\",
    b"\x1b]133;A\x07",
    b"\x1b]133;A;click_events=1\x1b\\",
    b"\x1b]133;B\x07",
    b"\x1b]133;C\x07",
    b"\x1b]133;C;cmdline=ls -l\x07",
    b"\x1b]133;C;cmdline_url=caf%C3%A9\x1b\\",
    b"\x1b]133;C;cmdline_url=%FF\x07",
    b"\x1b]133;D\x07",
    b"\x1b]133;D;0\x07",
    b"\x1b]133;D;-1\x1b\\",
    b"\x1b]133;D;bad\x07",
    b"\x1b]7501;?\x1b\\",
    b"\x1b]7501;state=working:app=claude-code:progress=42\x07",
    b"\x1b]7501;state=blocked:kind=permission:msg=YWxsb3c=\x1b\\",
    b"\x1b]7501;state=working:id=agent/step:title=c3Vi\x07",
    b"\x1b]7501;state=done:id=agent\x07",
    b"\x1b]7501;state=error:id=agent/step\x1b\\",
    b"\x1b]7501;state=idle:app=pi\x07",
    b"\x1b]7501;state=clear:id=agent\x07",
    b"\x1b]7501;state=clear\x07",
    b"\x1b]7501;state=bogus:id=a/b/c/d/e/f/g/h/i\x07",
    b"\x1b]7501;state=working:progress=999\x07",
    b"\x1b]7577;pid=1:time=1:clear=1\x07",
    b"\x1b]7577;pid=1:argv=a:mac=00\x1b\\",
    b"\x1b]133;A\x18",
    b"\x1b]52;c;abc\x1a",
    b"\x1b]",
    b"\x1b]133;",
    b"\x1b]7501;",
    b"\x1bP+q544e\x1b\\",
    b"\x1bP$q\"q\x1b\\",
    b"\x1bP$qm\x1b\\",
    b"\x1bP$qr\x1b\\",
    b"\x1bP=1s\x1b\\",
    b"\x1bP=2s\x1b\\",
    b"\x1bP1$r0m\x1b\\",
    b"\x1bPfoo\x18",
    b"\x1bP1;2|abc\x1b\\",
    b"\x1b]10;?\x07",
    b"\x1b]11;?\x1b\\",
    b"\x1b]10;rgb:11/22/33\x07",
    b"\x1b_Gi=1,a=q;\x1b\\",
    b"\x1b^pm\x1b\\",
    b"\x1bXsos\x1b\\",
    b"\x1b(0",
    b"\x1b(B",
    b"\x0e",
    b"\x0f",
    b"\x1bH",
    b"\x1b[g",
    b"\x1b[3g",
    b"\x1b[I",
    b"\x1b[Z",
    b"\x1b\\",
];

const CSI_FINALS: &[u8] = b"HABCDEFGJKLMNPSTX@bdmrshl";

const RAW_ALPHABET: &[u8] = &[
    0x00, 0x07, 0x08, 0x09, 0x0a, 0x0d, 0x18, 0x1a, 0x1b, b' ', b'0', b'1', b'2', b'3', b';', b'?',
    b'>', b'[', b']', b'P', b'\\', b'~', b'a', b'm', b'r', b's', 0x7f, 0x80, 0xc3, 0xfe, 0xff,
];

const _: () = assert!(COLUMNS_MIN >= 1);
const _: () = assert!(COLUMNS_MIN <= COLUMNS_MAX);
const _: () = assert!(COLUMNS_MAX <= SIDE_MAX);
const _: () = assert!(ROWS_MIN >= 1);
const _: () = assert!(ROWS_MIN <= ROWS_MAX);
const _: () = assert!(ROWS_MAX <= SIDE_MAX);
const _: () = assert!(CHUNKS_PER_WRITE_MIN >= 1);
const _: () = assert!(CHUNKS_PER_WRITE_MIN <= CHUNKS_PER_WRITE_MAX);
const _: () = assert!(STEPS_SHORT <= STEPS_MAX);
const _: () = assert!(STEPS_LONG_DEFAULT <= STEPS_MAX);
const _: () = assert!(LONG_RUNS_DEFAULT <= LONG_RUNS_MAX);
const _: () = assert!(SHORT_SEEDS.len() >= 16);
const _: () = assert!(DICTIONARY.len() >= 32);
const _: () = assert!(CSI_FINALS.len() >= 16);
const _: () = assert!(RAW_ALPHABET.len() >= 16);

struct Rng {
    state: [u64; 4],
}

impl Rng {
    fn new(seed: u64) -> Rng {
        let mut mixed = seed;
        let mut state = [0; 4];
        for slot in &mut state {
            mixed = splitmix64(&mut mixed);
            *slot = mixed;
        }
        assert!(state != [0; 4], "splitmix64 produces non-zero state");
        Rng { state }
    }

    fn next_u64(&mut self) -> u64 {
        assert_ne!(self.state, [0; 4]);
        let result = self.state[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let shifted = self.state[1] << 17;
        self.state[2] ^= self.state[0];
        self.state[3] ^= self.state[1];
        self.state[1] ^= self.state[2];
        self.state[0] ^= self.state[3];
        self.state[2] ^= shifted;
        self.state[3] = self.state[3].rotate_left(45);
        result
    }

    fn below(&mut self, bound: usize) -> usize {
        assert!(bound > 0);
        let bound_u64 = u64::try_from(bound).expect("bound fits u64");
        let chosen = usize::try_from(self.next_u64() % bound_u64).expect("remainder fits usize");
        assert!(chosen < bound);
        chosen
    }

    fn range_u16(&mut self, range: RangeInclusive<u16>) -> u16 {
        let min = *range.start();
        let max = *range.end();
        assert!(min <= max);
        let span = usize::from(max - min) + 1;
        let offset = u16::try_from(self.below(span)).expect("offset fits u16");
        let value = min + offset;
        assert!(value >= min);
        assert!(value <= max);
        value
    }

    fn range_usize(&mut self, range: RangeInclusive<usize>) -> usize {
        let min = *range.start();
        let max = *range.end();
        assert!(min <= max);
        let span = (max - min).checked_add(1).expect("range span fits usize");
        let value = min + self.below(span);
        assert!(value >= min);
        assert!(value <= max);
        value
    }

    fn chance(&mut self, numerator: usize, denominator: usize) -> bool {
        assert!(denominator > 0);
        assert!(numerator <= denominator);
        self.below(denominator) < numerator
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        assert!(!items.is_empty());
        let index = self.below(items.len());
        &items[index]
    }
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn fuzz_size(rng: &mut Rng) -> Size {
    let columns = rng.range_u16(COLUMNS_MIN..=COLUMNS_MAX);
    let rows = rng.range_u16(ROWS_MIN..=ROWS_MAX);
    Size {
        columns: NonZeroU16::new(columns).expect("columns are non-zero"),
        rows: NonZeroU16::new(rows).expect("rows are non-zero"),
    }
}

fn fuzz_key_fixed() -> TerminalKey {
    let mut last = None;
    let id = TerminalId::next(&mut last);
    let key = TerminalKey {
        id,
        made: Made::from_nanos(1),
    };
    assert_eq!(key.id.said(), 1);
    assert_eq!(key.made.nanos(), 1);
    key
}

fn append_dynamic_csi(rng: &mut Rng, out: &mut Vec<u8>) {
    let start = out.len();
    out.extend_from_slice(b"\x1b[");
    match rng.below(5) {
        0 => out.push(b'?'),
        1 => out.push(b'>'),
        _ => {}
    }
    let parameter_count = rng.below(CSI_PARAMETERS_COUNT_MAX + 1);
    for index in 0..parameter_count {
        if index > 0 {
            out.push(b';');
        }
        let value = rng.range_u16(0..=CSI_PARAMETER_VALUE_MAX);
        write!(out, "{value}").expect("writing a u16 to Vec<u8> never fails");
    }
    out.push(*rng.pick(CSI_FINALS));
    assert!(out.len() >= start + 3);
}

fn append_dynamic_region(rng: &mut Rng, out: &mut Vec<u8>) {
    let start = out.len();
    let first = rng.range_u16(0..=ROWS_MAX + 2);
    let second = rng.range_u16(0..=COLUMNS_MAX + 2);
    if rng.chance(1, 2) {
        write!(out, "\x1b[{first};{second}r").expect("writing region to Vec<u8> never fails");
    } else {
        write!(out, "\x1b[?69h\x1b[{first};{second}s")
            .expect("writing margins to Vec<u8> never fails");
    }
    assert!(out.len() > start);
}

fn append_raw_bytes(rng: &mut Rng, out: &mut Vec<u8>) {
    let count = rng.range_usize(1..=RAW_BYTES_MAX);
    let start = out.len();
    for _ in 0..count {
        out.push(*rng.pick(RAW_ALPHABET));
    }
    assert_eq!(out.len() - start, count);
}

#[derive(Clone, Copy)]
enum ChunkKind {
    Dictionary,
    DynamicCsi,
    DynamicRegion,
    RawBytes,
}

const CHUNK_WEIGHTS: &[ChunkKind] = &[
    ChunkKind::Dictionary,
    ChunkKind::Dictionary,
    ChunkKind::Dictionary,
    ChunkKind::Dictionary,
    ChunkKind::Dictionary,
    ChunkKind::Dictionary,
    ChunkKind::Dictionary,
    ChunkKind::DynamicCsi,
    ChunkKind::DynamicRegion,
    ChunkKind::RawBytes,
];

#[derive(Clone, Copy)]
enum StepKind {
    Write,
    Draw,
    Resize,
    Scroll,
    Auxiliary,
}

const STEP_WEIGHTS: &[StepKind] = &[
    StepKind::Write,
    StepKind::Write,
    StepKind::Write,
    StepKind::Write,
    StepKind::Write,
    StepKind::Write,
    StepKind::Write,
    StepKind::Write,
    StepKind::Write,
    StepKind::Write,
    StepKind::Write,
    StepKind::Draw,
    StepKind::Draw,
    StepKind::Draw,
    StepKind::Draw,
    StepKind::Draw,
    StepKind::Resize,
    StepKind::Resize,
    StepKind::Scroll,
    StepKind::Auxiliary,
];

fn build_write_payload(rng: &mut Rng, out: &mut Vec<u8>) {
    out.clear();
    let chunk_count = rng.range_usize(CHUNKS_PER_WRITE_MIN..=CHUNKS_PER_WRITE_MAX);
    for _ in 0..chunk_count {
        match *rng.pick(CHUNK_WEIGHTS) {
            ChunkKind::Dictionary => out.extend_from_slice(rng.pick(DICTIONARY)),
            ChunkKind::DynamicCsi => append_dynamic_csi(rng, out),
            ChunkKind::DynamicRegion => append_dynamic_region(rng, out),
            ChunkKind::RawBytes => append_raw_bytes(rng, out),
        }
        if out.len() >= WRITE_BYTES_MAX {
            out.truncate(WRITE_BYTES_MAX);
            break;
        }
    }
    assert!(out.len() <= WRITE_BYTES_MAX);
    assert_ne!(out.as_slice(), b"");
}

fn validate_wire_colour(colour: Option<&api::Colour>) -> Result<(), String> {
    let Some(colour) = colour else {
        return Ok(());
    };
    let is = colour.is.as_ref().ok_or("a wire colour is empty")?;
    match is {
        api::colour::Is::Palette(index) => {
            if u8::try_from(*index).is_err() {
                return Err(format!("palette index {index} exceeds u8"));
            }
        }
        api::colour::Is::Rgb(rgb) => {
            if u8::try_from(rgb.red).is_err() {
                return Err(format!("rgb red {} exceeds u8", rgb.red));
            }
            if u8::try_from(rgb.green).is_err() {
                return Err(format!("rgb green {} exceeds u8", rgb.green));
            }
            if u8::try_from(rgb.blue).is_err() {
                return Err(format!("rgb blue {} exceeds u8", rgb.blue));
            }
        }
    }
    Ok(())
}

fn validate_wire_line(line: &api::Line, columns: u16) -> Result<(), String> {
    assert!(columns >= 1);
    assert!(columns <= SIDE_MAX);
    let ending = api::Ending::try_from(line.ending)
        .map_err(|_| format!("invalid ending {}", line.ending))?;
    if ending == api::Ending::Unspecified {
        return Err("line ending is unspecified".to_owned());
    }
    let column_count = usize::from(columns);
    if line.glyphs.len() > column_count {
        return Err(format!(
            "wire line has {} glyphs for {columns} columns",
            line.glyphs.len()
        ));
    }
    let mut taken: usize = 0;
    for glyph in &line.glyphs {
        let shows = glyph.shows.as_ref().ok_or("glyph shows nothing")?;
        let width = match shows {
            api::glyph::Shows::Blank(api::Blank {}) => 1,
            api::glyph::Shows::Narrow(api::Narrow { grapheme }) => {
                Grapheme::new(grapheme.clone()).map_err(|error| error.to_string())?;
                1
            }
            api::glyph::Shows::Wide(api::Wide { grapheme }) => {
                Grapheme::new(grapheme.clone()).map_err(|error| error.to_string())?;
                2
            }
        };
        if let Some(style) = &glyph.style {
            let underline = api::Underline::try_from(style.underline)
                .map_err(|_| format!("invalid underline {}", style.underline))?;
            if underline == api::Underline::Unspecified {
                return Err("glyph underline is unspecified".to_owned());
            }
            validate_wire_colour(style.foreground.as_ref())?;
            validate_wire_colour(style.background.as_ref())?;
            validate_wire_colour(style.underline_colour.as_ref())?;
        }
        taken += width;
    }
    let total = taken + usize::from(ending == api::Ending::WrapsWide);
    if total != column_count {
        return Err(format!(
            "wire line width {total} does not match {columns} columns"
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
struct AssembledFrame {
    terminal: TerminalKey,
    size: Size,
    lines: Vec<api::Line>,
    cursor: Option<api::Cursor>,
    clusters: bool,
    mouse_tracking: bool,
    scrolled_back: u32,
    scrollback: u32,
}

fn apply_frame(
    previous: Option<&AssembledFrame>,
    frame: &api::Frame,
) -> Result<AssembledFrame, String> {
    let terminal = TerminalKey::parse("frame.terminal", frame.terminal)
        .map_err(|status| status.message().to_owned())?;
    if frame.scrolled_back > frame.scrollback {
        return Err(format!(
            "frame scrolled_back {} exceeds scrollback {}",
            frame.scrolled_back, frame.scrollback
        ));
    }
    let size =
        Size::parse("frame.size", frame.size).map_err(|status| status.message().to_owned())?;
    let (columns, rows) = size.get();
    if let Some(cursor) = &frame.cursor {
        if cursor.row >= u32::from(rows) {
            return Err(format!("cursor row {} out of {} rows", cursor.row, rows));
        }
        if cursor.column >= u32::from(columns) {
            return Err(format!(
                "cursor column {} out of {} columns",
                cursor.column, columns
            ));
        }
        let shape = api::CursorShape::try_from(cursor.shape)
            .map_err(|_| format!("invalid cursor shape {}", cursor.shape))?;
        if shape == api::CursorShape::Unspecified {
            return Err("cursor shape is unspecified".to_owned());
        }
    }
    let row_count = usize::from(rows);
    let lines = match frame.rows.as_ref().ok_or("frame has no rows")? {
        api::frame::Rows::Whole(api::Whole { lines }) => {
            if lines.len() != row_count {
                return Err(format!(
                    "whole frame has {} lines for {row_count} rows",
                    lines.len()
                ));
            }
            for line in lines {
                validate_wire_line(line, columns)?;
            }
            lines.clone()
        }
        api::frame::Rows::Changed(api::Changed { rows: changed }) => {
            let previous = previous.ok_or("changed frame arrived before any whole frame")?;
            if previous.size != size {
                return Err(format!(
                    "changed frame size {size:?} differs from previous {:?}",
                    previous.size
                ));
            }
            if changed.len() > row_count {
                return Err(format!(
                    "changed frame has {} rows for {row_count} rows",
                    changed.len()
                ));
            }
            let mut next = previous.lines.clone();
            let mut previous_index: Option<usize> = None;
            for row in changed {
                let index = usize::try_from(row.index)
                    .map_err(|_| format!("row index {} overflows usize", row.index))?;
                if index >= row_count {
                    return Err(format!("row index {index} out of {row_count}"));
                }
                if let Some(last) = previous_index
                    && index <= last
                {
                    return Err(format!("row indices not ascending: {index} after {last}"));
                }
                previous_index = Some(index);
                let line = row
                    .line
                    .as_ref()
                    .ok_or_else(|| format!("changed row {index} has no line"))?;
                validate_wire_line(line, columns)?;
                next[index] = line.clone();
            }
            next
        }
    };
    assert_eq!(lines.len(), row_count);
    Ok(AssembledFrame {
        terminal,
        size,
        lines,
        cursor: frame.cursor,
        clusters: frame.clusters,
        mouse_tracking: frame.mouse_tracking,
        scrolled_back: frame.scrolled_back,
        scrollback: frame.scrollback,
    })
}

fn assert_view_lines_valid(view: &View, expected_size: Size) {
    assert_eq!(view.size(), expected_size);
    let (columns, rows) = expected_size.get();
    assert_eq!(view.lines().len(), usize::from(rows));
    for line in view.lines() {
        let taken: usize = line.cells().iter().map(|cell| cell.glyph.columns()).sum();
        let total = taken + usize::from(line.ending() == Ending::WrapsWide);
        assert_eq!(total, usize::from(columns));
    }
    if let Some(cursor) = view.cursor() {
        assert!(cursor.row < rows);
        assert!(cursor.column < columns);
    }
}

struct Seen {
    view: View,
    frame: AssembledFrame,
}

struct BottomSeen {
    draw: Draw,
    seen: Seen,
}

fn check_watcher_against_drawn<'w>(
    key: TerminalKey,
    drawn: &super::Drawn<'_>,
    whole_view: &View,
    expected_whole: &AssembledFrame,
    flags: Flags,
    watcher: &'w mut Option<BottomSeen>,
) -> &'w BottomSeen {
    let expected_size = whole_view.size();
    let (since, previous_frame) = match watcher.as_ref() {
        None => (Since::Whole, None),
        Some(previous) => {
            let since = drawn.since(previous.draw);
            if previous.seen.view.size() != expected_size {
                assert_eq!(
                    since,
                    Since::Whole,
                    "a size change must produce Since::Whole"
                );
            }
            (since, Some(&previous.seen.frame))
        }
    };

    let incremental = frame::said(key, drawn.view(), &since, flags);
    let applied = apply_frame(previous_frame, &incremental)
        .expect("incremental bottom frame applies cleanly");
    assert_eq!(
        applied, *expected_whole,
        "changed-row frame applied over previous frame diverged from whole frame"
    );

    if let Some(previous) = watcher.as_ref() {
        let diff_since = drawn.view().since(&previous.seen.view);
        let diff_frame = frame::said(key, drawn.view(), &diff_since, flags);
        let applied_diff = apply_frame(Some(&previous.seen.frame), &diff_frame)
            .expect("View::since bottom frame applies cleanly");
        assert_eq!(
            applied_diff, *expected_whole,
            "View::since frame applied over previous frame diverged from whole frame"
        );
    }

    watcher.insert(BottomSeen {
        draw: drawn.draw(),
        seen: Seen {
            view: whole_view.clone(),
            frame: applied,
        },
    })
}

fn check_bottom_frame<'w>(
    key: TerminalKey,
    screen: &mut Screen,
    reference: &mut Screen,
    watcher: &'w mut Option<BottomSeen>,
    lagging: Option<&mut Option<BottomSeen>>,
    scrolled: Option<&Seen>,
) -> &'w BottomSeen {
    assert_eq!(screen.size(), reference.size());
    let expected_size = screen.size();
    let scrollback = screen.scrollback();
    let flags = Flags {
        clusters: screen.clusters(),
        tracks: screen.tracks_mouse(),
        scrollback: Scrollback::at_bottom(scrollback).expect("scrollback fits u32"),
    };
    assert_eq!(flags.clusters, reference.clusters());
    assert_eq!(flags.tracks, reference.tracks_mouse());
    assert_eq!(scrollback, reference.scrollback());

    let drawn = screen.drawn().expect("screen draws cleanly");
    let whole_view = reference.whole().expect("reference reads whole view");
    assert_view_lines_valid(drawn.view(), expected_size);
    assert_eq!(
        drawn.view(),
        &whole_view,
        "dirty-row view diverged from full-screen read"
    );

    let expected_wire = frame::said(key, &whole_view, &Since::Whole, flags);
    let expected_whole =
        apply_frame(None, &expected_wire).expect("whole bottom frame applies cleanly");
    let updated =
        check_watcher_against_drawn(key, &drawn, &whole_view, &expected_whole, flags, watcher);
    if let Some(lagging) = lagging {
        check_watcher_against_drawn(key, &drawn, &whole_view, &expected_whole, flags, lagging);
    }
    if let Some(seen) = scrolled {
        let return_since = drawn.view().since(&seen.view);
        let return_frame = frame::said(key, drawn.view(), &return_since, flags);
        let applied_return = apply_frame(Some(&seen.frame), &return_frame)
            .expect("returning from scrollback to bottom frame applies cleanly");
        assert_eq!(
            applied_return, expected_whole,
            "returning from scrollback frame diverged from whole frame"
        );
    }
    updated
}

fn check_scrolled_frame(
    key: TerminalKey,
    screen: &mut Screen,
    back: usize,
    watcher: &mut Option<Seen>,
) -> View {
    let scrollback = screen.scrollback();
    assert!(back > 0);
    assert!(back <= scrollback);
    let view = screen.scrolled(back).expect("screen scrolls back cleanly");
    assert_view_lines_valid(&view, screen.size());
    let flags = Flags {
        clusters: screen.clusters(),
        tracks: screen.tracks_mouse(),
        scrollback: Scrollback::scrolled(back, scrollback)
            .expect("scrolled offset is within scrollback"),
    };
    let (since, previous_frame) = match watcher.as_ref() {
        None => (Since::Whole, None),
        Some(before) => (view.since(&before.view), Some(&before.frame)),
    };
    let incremental = frame::said(key, &view, &since, flags);
    let expected_wire = frame::said(key, &view, &Since::Whole, flags);
    let expected_whole =
        apply_frame(None, &expected_wire).expect("whole scrolled frame applies cleanly");
    let applied = apply_frame(previous_frame, &incremental)
        .expect("incremental scrolled frame applies cleanly");
    assert_eq!(
        applied, expected_whole,
        "scrolled changed-row frame diverged from whole frame"
    );
    *watcher = Some(Seen {
        view: view.clone(),
        frame: applied,
    });
    view
}

fn write_both(screen: &mut Screen, reference: &mut Screen, bytes: &[u8]) {
    let scrollback_before = screen.scrollback();
    assert_eq!(scrollback_before, reference.scrollback());
    let wrote_screen = screen.write(bytes).expect("screen write succeeds");
    let wrote_reference = reference.write(bytes).expect("reference write succeeds");
    assert_eq!(wrote_screen.answers, wrote_reference.answers);
    assert_eq!(wrote_screen.marks, wrote_reference.marks);
    assert_eq!(wrote_screen.resume_reports, wrote_reference.resume_reports);
    assert_eq!(wrote_screen.copied, wrote_reference.copied);
    assert_eq!(wrote_screen.pushed, wrote_reference.pushed);
    assert!(wrote_screen.resume_reports.len() <= RESUME_REPORTS_PER_TURN_MAX);
    assert_eq!(screen.size(), reference.size());
    assert_eq!(screen.scrollback(), reference.scrollback());
    if let Pushed::Rows(rows) = wrote_screen.pushed {
        assert!(rows <= screen.scrollback());
        if scrollback_before == 0 {
            assert_eq!(rows, screen.scrollback());
        }
    }
}

fn check_auxiliary_reads(screen: &mut Screen, reference: &mut Screen, rng: &mut Rng) {
    let looked = screen.looked().expect("screen.looked succeeds");
    let reference_looked = reference.looked().expect("reference.looked succeeds");
    assert_eq!(looked, reference_looked);

    let dumped = screen.dumped_screen().expect("dumped_screen succeeds");
    let reference_dumped = reference
        .dumped_screen()
        .expect("reference dumped_screen succeeds");
    assert_eq!(dumped, reference_dumped);

    let dumped_text = screen.dumped_text().expect("dumped_text succeeds");
    let reference_dumped_text = reference
        .dumped_text()
        .expect("reference dumped_text succeeds");
    assert_eq!(dumped_text, reference_dumped_text);

    assert_eq!(screen.title(), reference.title());
    assert_eq!(screen.pwd(), reference.pwd());
    assert_eq!(
        screen.program_statuses_version(),
        reference.program_statuses_version()
    );

    let pasted = screen.paste("line1\nline2").expect("paste encodes cleanly");
    let reference_pasted = reference
        .paste("line1\nline2")
        .expect("reference paste encodes cleanly");
    assert_eq!(pasted, reference_pasted);
    assert_ne!(pasted.as_slice(), b"");

    let focused = rng.chance(1, 2);
    let focus = screen.focus(focused).expect("focus encodes cleanly");
    let reference_focus = reference
        .focus(focused)
        .expect("reference focus encodes cleanly");
    assert_eq!(focus, reference_focus);

    if rng.chance(1, 4) {
        let foreground = rng.chance(1, 2).then(|| RgbColor {
            r: u8::try_from(rng.below(256)).expect("channel fits u8"),
            g: u8::try_from(rng.below(256)).expect("channel fits u8"),
            b: u8::try_from(rng.below(256)).expect("channel fits u8"),
        });
        let background = rng.chance(1, 2).then(|| RgbColor {
            r: u8::try_from(rng.below(256)).expect("channel fits u8"),
            g: u8::try_from(rng.below(256)).expect("channel fits u8"),
            b: u8::try_from(rng.below(256)).expect("channel fits u8"),
        });
        screen
            .colour(foreground, background)
            .expect("screen.colour succeeds");
        reference
            .colour(foreground, background)
            .expect("reference.colour succeeds");
    }

    if rng.chance(1, 6) {
        let exited = screen.program_exited();
        let reference_exited = reference.program_exited();
        assert_eq!(exited.root.is_some(), reference_exited.root.is_some());
        assert_eq!(exited.children.len(), reference_exited.children.len());
    }

    if screen.syncs() && rng.chance(1, 2) {
        screen.unsync().expect("screen.unsync succeeds");
        reference.unsync().expect("reference.unsync succeeds");
        assert!(!screen.syncs());
        assert!(!reference.syncs());
    }
}

struct SeedGuard {
    seed: u64,
    step: usize,
    steps: usize,
    size: Size,
    scrollback_bytes: usize,
}

impl Drop for SeedGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "screen fuzz panicked at seed={} step={}/{} size={}x{} scrollback_bytes={}; \
                 reproduce with {SEED_ENV}={} {RUNS_ENV}=1 {STEPS_ENV}={}",
                self.seed,
                self.step,
                self.steps,
                self.size.columns,
                self.size.rows,
                self.scrollback_bytes,
                self.seed,
                self.steps,
            );
        }
    }
}

fn run_seed(seed: u64, steps: usize) -> (View, AssembledFrame) {
    assert!(steps > 0);
    assert!(steps <= STEPS_MAX);
    let mut rng = Rng::new(seed);
    let initial_size = fuzz_size(&mut rng);
    let scrollback_bytes = *rng.pick(&SCROLLBACK_BYTES_CHOICES);
    let key = fuzz_key_fixed();

    let mut guard = SeedGuard {
        seed,
        step: 0,
        steps,
        size: initial_size,
        scrollback_bytes,
    };

    let mut screen = Screen::new(initial_size, scrollback_bytes).expect("screen created");
    let mut reference = Screen::new(initial_size, scrollback_bytes).expect("reference created");
    let mut bottom: Option<BottomSeen> = None;
    let mut lagging: Option<BottomSeen> = None;
    let mut scrolled: Option<Seen> = None;
    let mut payload = Vec::with_capacity(WRITE_BYTES_MAX);

    check_bottom_frame(
        key,
        &mut screen,
        &mut reference,
        &mut bottom,
        Some(&mut lagging),
        scrolled.as_ref(),
    );

    for step in 0..steps {
        guard.step = step;
        guard.size = screen.size();
        match *rng.pick(STEP_WEIGHTS) {
            StepKind::Write => {
                build_write_payload(&mut rng, &mut payload);
                if payload.len() >= 2 && rng.chance(1, 3) {
                    let split = rng.range_usize(1..=(payload.len() - 1));
                    write_both(&mut screen, &mut reference, &payload[..split]);
                    write_both(&mut screen, &mut reference, &payload[split..]);
                } else {
                    write_both(&mut screen, &mut reference, &payload);
                }
            }
            StepKind::Draw => {
                let catch_up = rng.chance(1, 3).then_some(&mut lagging);
                check_bottom_frame(
                    key,
                    &mut screen,
                    &mut reference,
                    &mut bottom,
                    catch_up,
                    scrolled.as_ref(),
                );
            }
            StepKind::Resize => {
                let next_size = fuzz_size(&mut rng);
                let answers = screen.resize(next_size).expect("screen resize succeeds");
                let reference_answers = reference
                    .resize(next_size)
                    .expect("reference resize succeeds");
                assert_eq!(answers, reference_answers);
                assert_eq!(screen.size(), next_size);
                assert_eq!(reference.size(), next_size);
                assert_eq!(screen.scrollback(), reference.scrollback());
            }
            StepKind::Scroll => {
                let scrollback = screen.scrollback();
                assert_eq!(scrollback, reference.scrollback());
                if scrollback > 0 {
                    let back = rng.range_usize(1..=scrollback);
                    let reference_scrolled = reference
                        .scrolled(back)
                        .expect("reference scrolls back cleanly");
                    let got_scrolled = check_scrolled_frame(key, &mut screen, back, &mut scrolled);
                    assert_eq!(got_scrolled, reference_scrolled);
                    assert_eq!(screen.scrollback(), reference.scrollback());
                } else {
                    let catch_up = rng.chance(1, 3).then_some(&mut lagging);
                    check_bottom_frame(
                        key,
                        &mut screen,
                        &mut reference,
                        &mut bottom,
                        catch_up,
                        scrolled.as_ref(),
                    );
                }
            }
            StepKind::Auxiliary => {
                check_auxiliary_reads(&mut screen, &mut reference, &mut rng);
            }
        }
    }

    guard.step = steps;
    guard.size = screen.size();
    let final_bottom = check_bottom_frame(
        key,
        &mut screen,
        &mut reference,
        &mut bottom,
        Some(&mut lagging),
        scrolled.as_ref(),
    );
    (
        final_bottom.seen.view.clone(),
        final_bottom.seen.frame.clone(),
    )
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

fn run_with_seed_report<T>(seed: u64, steps: usize, run: impl FnOnce() -> T) -> T {
    assert!(steps > 0);
    assert!(steps <= STEPS_MAX);
    match panic::catch_unwind(AssertUnwindSafe(run)) {
        Ok(value) => value,
        Err(payload) => {
            let detail = panic_message(payload.as_ref());
            panic!(
                "screen fuzz failed for seed {seed} \
                 (reproduce with {SEED_ENV}={seed} {RUNS_ENV}=1 {STEPS_ENV}={steps}): {detail}"
            );
        }
    }
}

fn check_seed(seed: u64, steps: usize) {
    assert!(steps > 0);
    assert!(steps <= STEPS_MAX);
    let _ = run_with_seed_report(seed, steps, || run_seed(seed, steps));
}

fn parse_seed(raw: &str) -> u64 {
    let trimmed = raw.trim();
    assert!(!trimmed.is_empty(), "{SEED_ENV} must not be empty");
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
            .unwrap_or_else(|error| panic!("invalid hex {SEED_ENV}={raw:?}: {error}"))
    } else {
        trimmed
            .parse::<u64>()
            .unwrap_or_else(|error| panic!("invalid {SEED_ENV}={raw:?}: {error}"))
    }
}

fn env_seed() -> u64 {
    match env::var(SEED_ENV) {
        Ok(raw) => parse_seed(&raw),
        Err(env::VarError::NotPresent) => RandomState::new().build_hasher().finish(),
        Err(error) => panic!("could not read {SEED_ENV}: {error}"),
    }
}

fn env_usize(name: &str, default: usize, max: usize) -> usize {
    assert!(default >= 1);
    assert!(default <= max);
    match env::var(name) {
        Ok(raw) => {
            let value = raw
                .trim()
                .parse::<usize>()
                .unwrap_or_else(|error| panic!("invalid {name}={raw:?}: {error}"));
            assert!(value >= 1, "{name} must be at least 1");
            assert!(value <= max, "{name}={value} exceeds max {max}");
            value
        }
        Err(env::VarError::NotPresent) => default,
        Err(error) => panic!("could not read {name}: {error}"),
    }
}

#[test]
fn screen_and_frames_hold_invariants_on_fixed_seeds() {
    for &seed in SHORT_SEEDS {
        check_seed(seed, STEPS_SHORT);
    }
}

#[test]
fn a_seed_replays_the_same_screen_and_frame() {
    let first = run_seed(1014, STEPS_SHORT);
    let second = run_seed(1014, STEPS_SHORT);
    assert_eq!(first, second);
}

#[test]
fn a_failing_fuzz_run_reports_the_seed_that_reproduces_it() {
    let seed = 0x1014_u64;
    let outcome = panic::catch_unwind(|| {
        run_with_seed_report(seed, STEPS_SHORT, || {
            panic!("synthetic invariant break");
        });
    });
    let error = outcome.expect_err("a failing run must panic");
    let message = panic_message(error.as_ref());
    assert!(
        message.contains(&format!("{SEED_ENV}={seed}")),
        "panic message omitted reproducing seed: {message}"
    );
    assert!(
        message.contains("synthetic invariant break"),
        "panic message omitted inner failure: {message}"
    );
}

#[test]
#[ignore = "long fuzz sweep; set LUNE_MUX_FUZZ_SEED, LUNE_MUX_FUZZ_RUNS, LUNE_MUX_FUZZ_STEPS"]
fn screen_and_frames_hold_invariants_across_many_seeds() {
    let start_seed = env_seed();
    let runs = env_usize(RUNS_ENV, LONG_RUNS_DEFAULT, LONG_RUNS_MAX);
    let steps = env_usize(STEPS_ENV, STEPS_LONG_DEFAULT, STEPS_MAX);
    eprintln!("running screen fuzz: {SEED_ENV}={start_seed} {RUNS_ENV}={runs} {STEPS_ENV}={steps}");
    for offset in 0..runs {
        let seed = start_seed.wrapping_add(u64::try_from(offset).expect("offset fits u64"));
        check_seed(seed, steps);
    }
}
