use std::fmt::Write as _;
use std::num::NonZeroU16;

use lune_domain::mux::OwnMade;
use lune_protocol::packed_frame::{DecodedCell, StyleSpec, decode_line, decode_styles};
use lune_waits::{Began, Lasted};
use prost::Message as _;

use crate::api;
use crate::asked::{Size, TerminalKey};
use crate::frame::{Flags, Scrollback, said, said_packed};
use crate::id::TerminalId;
use crate::screen::{Screen, Since, View};

const BENCH_ITERS: usize = 100;
const COLUMNS: u16 = 160;
const ROWS: u16 = 50;

fn claude_code_fixture() -> View {
    let size = Size::new(COLUMNS, ROWS).expect("valid 160x50 fixture size");
    let mut screen = Screen::new(size, 0).expect("screen initializes");
    let mut ansi = String::with_capacity(32 * 1024);

    let bg_code = "\x1b[48;2;24;26;34m";
    let fg_kw = "\x1b[38;2;198;120;221m";
    let fg_fn = "\x1b[38;2;97;175;239m";
    let fg_str = "\x1b[38;2;152;195;121m";
    let fg_num = "\x1b[38;2;209;154;102m";
    let fg_muted = "\x1b[38;2;127;132;142m";
    let fg_text = "\x1b[38;2;220;223;228m";
    let fg_accent = "\x1b[38;2;224;108;117m";
    let fg_diff_add = "\x1b[38;2;152;195;121m\x1b[48;2;30;52;38m";
    let fg_diff_del = "\x1b[38;2;224;108;117m\x1b[48;2;56;32;36m";
    let reset = "\x1b[0m";

    for row in 0..ROWS {
        if row > 0 {
            ansi.push_str("\r\n");
        }
        match row % 10 {
            0 => {
                let _ = write!(
                    ansi,
                    "{bg_code}{fg_muted}╭─ {fg_fn}crates/protocol/src/packed_frame.rs{fg_muted} ───────────────────────────────────────────────── line {fg_num}{:03}{fg_muted} ─╮{reset}",
                    row * 3 + 1
                );
            }
            1 => {
                let _ = write!(
                    ansi,
                    "{bg_code}{fg_muted}│ {fg_kw}pub fn {fg_fn}encode_line{fg_text}<I>(cells: I, table: &{fg_kw}mut{fg_text} StyleTable, text: &{fg_kw}mut{fg_text} Vec<u8>) -> usize{reset}"
                );
            }
            2 => {
                let _ = write!(
                    ansi,
                    "{fg_diff_add}+   let style_index = table.intern(style); {fg_muted}packed style table dedupes 24-bit RGB runs{reset}"
                );
            }
            3 => {
                let _ = write!(
                    ansi,
                    "{fg_diff_del}-   glyphs.push(api::Glyph {{ shows: Some(Narrow {{ grapheme }}), style: Some(rgb) }});{reset}"
                );
            }
            4 => {
                let _ = write!(
                    ansi,
                    "{bg_code}{fg_muted}│     {fg_kw}match{fg_text} cell {{ CellRef::Narrow(grapheme) => {fg_str}\"inline <= 22 bytes\"{fg_text}, _ => {fg_num}0{fg_text} }}{reset}"
                );
            }
            5 => {
                let _ = write!(
                    ansi,
                    "{fg_accent}● {fg_text}Claude Code{fg_muted} · {fg_str}Streaming terminal frame benchmark fixture{fg_muted} · {fg_num}160x50{fg_muted} · {fg_fn}RGB 60%{reset}"
                );
            }
            6 => {
                let _ = write!(
                    ansi,
                    "{bg_code}{fg_text}    Status: {fg_str}✓ passed{fg_text}  {fg_muted}日本語ワイド文字テスト{fg_text}  {fg_fn}encode/decode{fg_muted}  {fg_num}24-bit RGB{reset}"
                );
            }
            7 => {
                let _ = write!(
                    ansi,
                    "{bg_code}{fg_muted}│   {fg_kw}for{fg_text} col {fg_kw}in{fg_text} {fg_num}0{fg_text}..columns {{ emit_op(ops, style_idx, text_len); }}                                    {reset}"
                );
            }
            8 => {
                let _ = write!(
                    ansi,
                    "{bg_code}{fg_muted}╰────────────────────────────────────────────────────────────────────────────────────────────────────╯{reset}"
                );
            }
            _ => {
                let _ = write!(
                    ansi,
                    "{fg_muted}  > {fg_text}cargo test -p lune-protocol -p lune-mux -p luned --lib{reset}"
                );
            }
        }
    }

    screen
        .write(ansi.as_bytes())
        .expect("fixture writes cleanly");
    screen.drawn().expect("fixture view reads").view().clone()
}

fn fixture_key() -> TerminalKey {
    TerminalKey {
        id: TerminalId::parse("id", 1).expect("valid terminal id"),
        made: OwnMade::from_nanos(1_700_000_000_000_000_000),
    }
}

fn fixture_flags() -> Flags {
    Flags {
        clusters: true,
        tracks: false,
        scrollback: Scrollback::at_bottom(120).expect("valid scrollback"),
    }
}

fn decode_packed_cells(frame: &api::PackedFrame) -> (usize, usize) {
    let styles = decode_styles(&frame.styles).expect("valid packed styles");
    let columns =
        NonZeroU16::new(u16::try_from(frame.size.as_ref().expect("size").columns).unwrap())
            .expect("nonzero fixture columns");
    let Some(api::packed_frame::Rows::Whole(whole)) = frame.rows.as_ref() else {
        panic!("expected whole packed frame");
    };
    let mut cell_count = 0usize;
    let mut heap_graphemes = 0usize;
    for line in &whole.lines {
        decode_line(line, columns, &styles, &StyleSpec::PLAIN, |cell, _| {
            cell_count += 1;
            if let DecodedCell::Narrow(grapheme) | DecodedCell::Wide(grapheme) = cell
                && grapheme.as_str().len() > 22
            {
                heap_graphemes += 1;
            }
        })
        .expect("valid packed line");
    }
    (cell_count, heap_graphemes)
}

fn count_legacy_string_allocs(frame: &api::Frame) -> usize {
    let Some(api::frame::Rows::Whole(whole)) = frame.rows.as_ref() else {
        return 0;
    };
    whole
        .lines
        .iter()
        .flat_map(|line| line.glyphs.iter())
        .filter(|glyph| {
            matches!(
                glyph.shows,
                Some(api::glyph::Shows::Narrow(_) | api::glyph::Shows::Wide(_))
            )
        })
        .count()
}

fn percentile(samples: &mut [Lasted], num: usize, den: usize) -> Lasted {
    samples.sort_unstable();
    let idx = (samples.len() * num) / den;
    samples[idx.min(samples.len() - 1)]
}

#[test]
fn packed_frame_reduces_wire_size_on_claude_code_fixture() {
    let view = claude_code_fixture();
    let key = fixture_key();
    let flags = fixture_flags();

    let legacy = api::ToViewer {
        event: Some(api::to_viewer::Event::Frame(said(
            key,
            &view,
            &Since::Whole,
            flags,
        ))),
    };
    let packed = api::PackedToViewer {
        event: Some(api::packed_to_viewer::Event::Frame(said_packed(
            key,
            &view,
            &Since::Whole,
            flags,
        ))),
    };

    let legacy_bytes = legacy.encoded_len();
    let packed_bytes = packed.encoded_len();

    assert!(
        packed_bytes < 15_000,
        "packed frame must be <15 KB on 160x50 fixture, got {packed_bytes} bytes (legacy={legacy_bytes})"
    );
    assert!(
        legacy_bytes >= packed_bytes * 15,
        "packed frame must achieve >=15x wire reduction (legacy={legacy_bytes}, packed={packed_bytes})"
    );

    let Some(api::packed_to_viewer::Event::Frame(packed_frame)) = packed.event.as_ref() else {
        panic!("expected packed frame");
    };
    let (_, heap_graphemes) = decode_packed_cells(packed_frame);
    assert_eq!(
        heap_graphemes, 0,
        "fixture graphemes decode inline without heap strings"
    );
}

#[test]
#[ignore = "benchmark; run with -- --ignored --nocapture"]
fn bench_packed_vs_legacy_claude_code_frame() {
    let view = claude_code_fixture();
    let key = fixture_key();
    let flags = fixture_flags();

    let mut legacy_encode_times = Vec::with_capacity(BENCH_ITERS);
    let mut packed_encode_times = Vec::with_capacity(BENCH_ITERS);
    let mut legacy_decode_times = Vec::with_capacity(BENCH_ITERS);
    let mut packed_decode_times = Vec::with_capacity(BENCH_ITERS);

    let mut legacy_wire_bytes = 0usize;
    let mut packed_wire_bytes = 0usize;
    let mut legacy_string_allocs = 0usize;
    let mut packed_heap_graphemes = 0usize;

    for _ in 0..BENCH_ITERS {
        let start = Began::now();
        let legacy_msg = api::ToViewer {
            event: Some(api::to_viewer::Event::Frame(said(
                key,
                &view,
                &Since::Whole,
                flags,
            ))),
        };
        let legacy_buf = legacy_msg.encode_to_vec();
        legacy_encode_times.push(start.lasted());
        legacy_wire_bytes = legacy_buf.len();

        let start = Began::now();
        let decoded_legacy = api::ToViewer::decode(legacy_buf.as_slice()).expect("decode legacy");
        if let Some(api::to_viewer::Event::Frame(frame)) = decoded_legacy.event.as_ref() {
            legacy_string_allocs = count_legacy_string_allocs(frame);
        }
        legacy_decode_times.push(start.lasted());

        let start = Began::now();
        let packed_msg = api::PackedToViewer {
            event: Some(api::packed_to_viewer::Event::Frame(said_packed(
                key,
                &view,
                &Since::Whole,
                flags,
            ))),
        };
        let packed_buf = packed_msg.encode_to_vec();
        packed_encode_times.push(start.lasted());
        packed_wire_bytes = packed_buf.len();

        let start = Began::now();
        let decoded_packed =
            api::PackedToViewer::decode(packed_buf.as_slice()).expect("decode packed");
        if let Some(api::packed_to_viewer::Event::Frame(frame)) = decoded_packed.event.as_ref() {
            let (_, heap) = decode_packed_cells(frame);
            packed_heap_graphemes = heap;
        }
        packed_decode_times.push(start.lasted());
    }

    let ratio = legacy_wire_bytes as f64 / packed_wire_bytes as f64;
    let leg_enc_p50 = percentile(&mut legacy_encode_times, 50, 100);
    let pak_enc_p50 = percentile(&mut packed_encode_times, 50, 100);
    let leg_dec_p50 = percentile(&mut legacy_decode_times, 50, 100);
    let pak_dec_p50 = percentile(&mut packed_decode_times, 50, 100);

    eprintln!(
        "160x50 Claude Code fixture ({BENCH_ITERS} iters):\n\
         wire bytes:   legacy={legacy_wire_bytes} B, packed={packed_wire_bytes} B ({ratio:.1}x smaller)\n\
         encode p50:   legacy={leg_enc_p50:?}, packed={pak_enc_p50:?}\n\
         decode p50:   legacy={leg_dec_p50:?}, packed={pak_dec_p50:?}\n\
         cell strings: legacy={legacy_string_allocs} String allocs/frame, packed={packed_heap_graphemes} heap graphemes/frame"
    );
}
