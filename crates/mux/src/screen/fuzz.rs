#[cfg(test)]
mod seeded;

use libghostty_vt::RenderState;
use libghostty_vt::render::{CellIterator, RowIterator};
use lune_protocol::grapheme::Grapheme;
use lune_protocol::made::Made;

use super::{
    Draw, Ending, Pushed, RowPoint, RowShift, Screen, ScrolledView, Since, Size, View, lines,
    read_row, read_styled_row,
};
use crate::api;
use crate::asked::{SIDE_MAX, TerminalKey};
use crate::frame::{self, Flags, Scrollback};
use crate::id::TerminalId;
use crate::marks::RESUME_REPORTS_PER_TURN_MAX;

const COLUMNS_MIN: u16 = 1;
const COLUMNS_MAX: u16 = 12;
const ROWS_MIN: u16 = 1;
const ROWS_MAX: u16 = 6;

const INPUT_BYTES_MAX: usize = 4_096;
const STEPS_MAX: usize = 128;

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

const _: () = assert!(COLUMNS_MIN >= 1);
const _: () = assert!(COLUMNS_MIN <= COLUMNS_MAX);
const _: () = assert!(COLUMNS_MAX <= SIDE_MAX);
const _: () = assert!(ROWS_MIN >= 1);
const _: () = assert!(ROWS_MIN <= ROWS_MAX);
const _: () = assert!(ROWS_MAX <= SIDE_MAX);
const _: () = assert!(DICTIONARY.len() >= 32);
const _: () = assert!(DICTIONARY.len() <= u8::MAX as usize + 1);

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

fn lines_before(previous: Option<&AssembledFrame>, size: Size) -> Result<Vec<api::Line>, String> {
    let previous = previous.ok_or("a delta frame arrived before any whole frame")?;
    if previous.size != size {
        return Err(format!(
            "delta frame size {size:?} differs from previous {:?}",
            previous.size
        ));
    }
    Ok(previous.lines.clone())
}

fn replace_rows(lines: &mut [api::Line], rows: &[api::Row], columns: u16) -> Result<(), String> {
    let row_count = lines.len();
    if rows.len() > row_count {
        return Err(format!(
            "delta frame has {} rows for {row_count} rows",
            rows.len()
        ));
    }
    let mut previous_index: Option<usize> = None;
    for row in rows {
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
            .ok_or_else(|| format!("delta row {index} has no line"))?;
        validate_wire_line(line, columns)?;
        lines[index] = line.clone();
    }
    Ok(())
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
        api::frame::Rows::Changed(api::Changed { rows }) => {
            let mut next = lines_before(previous, size)?;
            replace_rows(&mut next, rows, columns)?;
            next
        }
        api::frame::Rows::Scrolled(api::Scrolled { by, rows }) => {
            let mut next = lines_before(previous, size)?;
            let shift = RowShift::within(*by, size.rows()).map_err(|error| error.to_string())?;
            shift.rotate(&mut next);
            replace_rows(&mut next, rows, columns)?;
            let said = rows.iter().map(|row| row.index as usize);
            shift
                .said_by(said, row_count)
                .map_err(|error| error.to_string())?;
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

struct ScrolledSeen {
    scrolled: ScrolledView,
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
        let legacy = [
            drawn.since_changed(previous.draw),
            drawn.view().since_changed(&previous.seen.view),
        ];
        for since in &legacy {
            assert!(
                !matches!(since, Since::Scrolled { .. }),
                "a legacy viewer got {since:?}"
            );
        }
        let viewed = drawn.view().since(&previous.seen.view);
        for since in legacy.iter().chain([&viewed]) {
            let frame = frame::said(key, drawn.view(), since, flags);
            let applied = apply_frame(Some(&previous.seen.frame), &frame)
                .expect("a bottom frame applies cleanly over the previous one");
            assert_eq!(
                applied, *expected_whole,
                "{since:?} applied over the previous frame diverged from the whole frame"
            );
        }
    }

    watcher.insert(BottomSeen {
        draw: drawn.draw(),
        seen: Seen {
            view: whole_view.clone(),
            frame: applied,
        },
    })
}

fn check_row_reads(screen: &Screen) {
    let terminal = screen.answering.terminal();
    let (columns, rows) = screen.size.get();
    let mut render = RenderState::new().expect("create a render state");
    let snapshot = render.update(terminal).expect("render the whole screen");
    let mut row_iterator = RowIterator::new().expect("create a row iterator");
    let mut cell_iterator = CellIterator::new().expect("create a cell iterator");
    let mut text = String::new();
    let mut cells = Vec::new();
    let rendered = lines(
        &mut row_iterator.update(&snapshot).expect("iterate the rows"),
        &mut cell_iterator,
        &mut text,
        &mut cells,
        usize::from(columns),
        usize::from(rows),
    )
    .expect("read the rendered rows");
    for (y, expected) in (0..u32::from(rows)).zip(&rendered) {
        let row = RowPoint::Active(y);
        let styled = read_styled_row(terminal, columns, row, &mut text, &mut cells)
            .expect("read a styled row");
        assert_eq!(&styled, expected, "row {y} diverged from its render");
        let plain =
            read_row(terminal, columns, row, &mut text, &mut cells).expect("read a plain row");
        assert_eq!(plain.ending(), expected.ending());
        assert!(
            plain
                .cells()
                .iter()
                .map(|cell| &cell.glyph)
                .eq(expected.cells().iter().map(|cell| &cell.glyph)),
            "plain row {y} diverged from its render"
        );
    }
}

fn check_bottom_frame<'w>(
    key: TerminalKey,
    screen: &mut Screen,
    reference: &mut Screen,
    watcher: &'w mut Option<BottomSeen>,
    lagging: Option<&mut Option<BottomSeen>>,
    scrolled: Option<&ScrolledSeen>,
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
        let return_since = drawn.view().since(seen.scrolled.view());
        let return_frame = frame::said(key, drawn.view(), &return_since, flags);
        let applied_return = apply_frame(Some(&seen.frame), &return_frame)
            .expect("returning from scrollback to bottom frame applies cleanly");
        assert_eq!(
            applied_return, expected_whole,
            "returning from scrollback frame diverged from whole frame"
        );
    }
    check_row_reads(reference);
    updated
}

fn check_scrolled_frame(
    key: TerminalKey,
    screen: &mut Screen,
    back: usize,
    watcher: &mut Option<ScrolledSeen>,
) -> View {
    let scrollback = screen.scrollback();
    assert!(back > 0);
    assert!(back <= scrollback);
    let cached = watcher.as_ref().map(|before| &before.scrolled);
    let scrolled = screen
        .scrolled_from(back, cached)
        .expect("screen scrolls back cleanly");
    let view = scrolled.view();
    assert_view_lines_valid(view, screen.size());
    let flags = Flags {
        clusters: screen.clusters(),
        tracks: screen.tracks_mouse(),
        scrollback: Scrollback::scrolled(back, scrollback)
            .expect("scrolled offset is within scrollback"),
    };
    let (since, previous_frame) = match watcher.as_ref() {
        None => (Since::Whole, None),
        Some(before) => {
            let since = scrolled.since(&before.scrolled);
            if before.scrolled.view().size() != screen.size() {
                assert_eq!(
                    since,
                    Since::Whole,
                    "a scrolled size change must produce Since::Whole"
                );
            }
            (since, Some(&before.frame))
        }
    };
    let incremental = frame::said(key, view, &since, flags);
    let expected_wire = frame::said(key, view, &Since::Whole, flags);
    let expected_whole =
        apply_frame(None, &expected_wire).expect("whole scrolled frame applies cleanly");
    let applied = apply_frame(previous_frame, &incremental)
        .expect("incremental scrolled frame applies cleanly");
    assert_eq!(
        applied, expected_whole,
        "scrolled changed-row frame diverged from whole frame"
    );
    if let Some(before) = watcher.as_ref() {
        let legacy = scrolled.since_changed(&before.scrolled);
        assert!(
            !matches!(legacy, Since::Scrolled { .. }),
            "a legacy scrolled viewer got {legacy:?}"
        );
        let legacy_frame = frame::said(key, view, &legacy, flags);
        let applied_legacy = apply_frame(Some(&before.frame), &legacy_frame)
            .expect("legacy scrolled frame applies cleanly");
        assert_eq!(
            applied_legacy, expected_whole,
            "legacy scrolled frame diverged from whole frame"
        );
    }
    let cloned = view.clone();
    *watcher = Some(ScrolledSeen {
        scrolled,
        frame: applied,
    });
    cloned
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

fn size(byte: u8) -> Size {
    let columns = COLUMNS_MIN + u16::from(byte) % COLUMNS_MAX;
    let rows = ROWS_MIN + u16::from(byte) / COLUMNS_MAX % ROWS_MAX;
    Size::new(columns, rows).expect("small nonzero screen")
}

enum Step<'a> {
    Write(&'a [u8]),
    Resize(Size),
    Scroll(u8),
    Draw,
}

fn steps(mut data: &[u8]) -> impl Iterator<Item = Step<'_>> {
    data = &data[..data.len().min(INPUT_BYTES_MAX)];
    std::iter::from_fn(move || {
        let (&op, rest) = data.split_first()?;
        data = rest;
        Some(match op {
            0 => Step::Draw,
            1..=3 => {
                let (&argument, rest) = data.split_first()?;
                data = rest;
                match op {
                    1 => Step::Resize(size(argument)),
                    2 => Step::Scroll(argument),
                    _ => Step::Write(DICTIONARY[usize::from(argument) % DICTIONARY.len()]),
                }
            }
            _ => {
                let (bytes, rest) = data.split_at(usize::from(op - 3).min(data.len()));
                data = rest;
                Step::Write(bytes)
            }
        })
    })
    .take(STEPS_MAX)
}

fn small_screen() -> Screen {
    Screen::new(Size::new(8, 3).expect("valid size"), 12_288).expect("create an 8 by 3 screen")
}

pub fn screen_write(data: &[u8]) {
    let mut screen = small_screen();
    for step in steps(data) {
        match step {
            Step::Write(bytes) => {
                screen.write(bytes).expect("screen accepts program output");
            }
            Step::Resize(size) => {
                screen.resize(size).expect("resize a small screen");
                assert_eq!(screen.size(), size);
            }
            Step::Scroll(offset) if screen.scrollback() > 0 => {
                let back = 1 + usize::from(offset) % screen.scrollback();
                let view = screen.scrolled(back).expect("scroll within history");
                assert_view_lines_valid(&view, screen.size());
            }
            Step::Scroll(_) => {}
            Step::Draw => {
                let size = screen.size();
                assert_view_lines_valid(screen.drawn().expect("draw screen").view(), size);
            }
        }
    }
    let size = screen.size();
    assert_view_lines_valid(screen.drawn().expect("draw final screen").view(), size);
}

pub fn frame_delta(data: &[u8]) {
    let key = fuzz_key_fixed();
    let mut screen = small_screen();
    let mut reference = small_screen();
    let mut bottom = None;
    let mut lagging = None;
    let mut scrolled = None;
    check_bottom_frame(
        key,
        &mut screen,
        &mut reference,
        &mut bottom,
        Some(&mut lagging),
        None,
    );
    let mut draw_count: usize = 0;
    for step in steps(data) {
        match step {
            Step::Write(bytes) => write_both(&mut screen, &mut reference, bytes),
            Step::Resize(size) => {
                let answers = screen.resize(size).expect("resize screen");
                assert_eq!(answers, reference.resize(size).expect("resize reference"));
                assert_eq!(screen.size(), size);
                assert_eq!(reference.size(), size);
                assert_eq!(screen.scrollback(), reference.scrollback());
            }
            Step::Scroll(offset) if screen.scrollback() > 0 => {
                let back = 1 + usize::from(offset) % screen.scrollback();
                let view = check_scrolled_frame(key, &mut screen, back, &mut scrolled);
                assert_eq!(view, reference.scrolled(back).expect("scroll reference"));
            }
            Step::Scroll(_) => {}
            Step::Draw => {
                draw_count += 1;
                assert!(draw_count <= STEPS_MAX);
                let catch_up = draw_count.is_multiple_of(2).then_some(&mut lagging);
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
    }
    check_bottom_frame(
        key,
        &mut screen,
        &mut reference,
        &mut bottom,
        Some(&mut lagging),
        scrolled.as_ref(),
    );
}

#[cfg(test)]
mod tests {
    use super::{DICTIONARY, INPUT_BYTES_MAX, STEPS_MAX, Step, frame_delta, screen_write, steps};

    #[test]
    fn steps_bound_work_and_handle_truncated_writes_and_arguments() {
        assert_eq!(steps(&[0; STEPS_MAX + 1]).count(), STEPS_MAX);
        let bytes: usize = steps(&[255; INPUT_BYTES_MAX + 1])
            .map(|step| match step {
                Step::Write(payload) => 1 + payload.len(),
                _ => panic!("expected a raw write"),
            })
            .sum();
        assert_eq!(bytes, INPUT_BYTES_MAX);
        for op in 1..=3 {
            assert!(steps(&[op]).next().is_none());
        }
        assert!(matches!(steps(&[255, 42]).next(), Some(Step::Write([42]))));
        assert!(
            matches!(steps(&[3, 0]).next(), Some(Step::Write(bytes)) if bytes == DICTIONARY[0])
        );
    }

    #[test]
    fn both_targets_replay_split_escapes_scrollback_and_resize() {
        let data = b"\x05\x1b[\x09?2004h\x0b1\n2\n3\n4\n\x02\x00\x00\x01\x19\x03\x0d";
        screen_write(data);
        frame_delta(data);
        let batched = b"\x07ab\r\n\x04c\x00\x07d\r\ne\x01\x2a\x07fg\r\n\x00\x04h\x00";
        screen_write(batched);
        frame_delta(batched);
    }
}
