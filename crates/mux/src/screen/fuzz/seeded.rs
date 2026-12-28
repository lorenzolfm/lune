use std::collections::hash_map::RandomState;
use std::env;
use std::hash::{BuildHasher as _, Hasher as _};
use std::io::Write as _;
use std::ops::RangeInclusive;
use std::panic::{self, AssertUnwindSafe};

use super::{
    AssembledFrame, BottomSeen, COLUMNS_MAX, COLUMNS_MIN, DICTIONARY, ROWS_MAX, ROWS_MIN, Screen,
    ScrolledSeen, Size, View, check_bottom_frame, check_scrolled_frame, fuzz_key_fixed, write_both,
};
use crate::screen::{RgbColor, SCROLLBACK_BYTES_NONE};

const SCROLLBACK_BYTES_CHOICES: [usize; 4] = [SCROLLBACK_BYTES_NONE, 2_048, 4_096, 12_288];
const WRITE_BYTES_MAX: usize = 4_096;

const CHUNKS_PER_WRITE_MIN: usize = 1;
const CHUNKS_PER_WRITE_MAX: usize = 6;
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
    31,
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

const CSI_FINALS: &[u8] = b"HABCDEFGJKLMNPSTX@bdmrshl";

const RAW_ALPHABET: &[u8] = &[
    0x00, 0x07, 0x08, 0x09, 0x0a, 0x0d, 0x18, 0x1a, 0x1b, b' ', b'0', b'1', b'2', b'3', b';', b'?',
    b'>', b'[', b']', b'P', b'\\', b'~', b'a', b'm', b'r', b's', 0x7f, 0x80, 0xc3, 0xfe, 0xff,
];

const _: () = assert!(CHUNKS_PER_WRITE_MIN >= 1);
const _: () = assert!(CHUNKS_PER_WRITE_MIN <= CHUNKS_PER_WRITE_MAX);
const _: () = assert!(STEPS_SHORT <= STEPS_MAX);
const _: () = assert!(STEPS_LONG_DEFAULT <= STEPS_MAX);
const _: () = assert!(LONG_RUNS_DEFAULT <= LONG_RUNS_MAX);
const _: () = assert!(SHORT_SEEDS.len() >= 16);
const _: () = assert!(CSI_FINALS.len() >= 16);
const _: () = assert!(RAW_ALPHABET.len() >= 16);

struct Rng {
    state: [u64; 4],
}

impl Rng {
    fn new(seed: u64) -> Rng {
        let mut counter = seed;
        let mut state = [0; 4];
        for slot in &mut state {
            *slot = splitmix64(&mut counter);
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
    Size::new(columns, rows).expect("fuzz size is within 1..=SIDE_MAX")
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
        assert_eq!(exited.children().len(), reference_exited.children().len());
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
                self.size.columns(),
                self.size.rows(),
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
    let mut scrolled: Option<ScrolledSeen> = None;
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
