use std::collections::HashMap;
use std::num::NonZeroU16;

use crate::grapheme::Grapheme;
use crate::mux::v1::{Ending, PackedLine, PackedStyle};

pub const PACKED_STYLES_MAX: usize = 1_000_000;

const COLOUR_TAG_MASK: u32 = 0xFF00_0000;
const COLOUR_NONE: u32 = 0;
const COLOUR_PALETTE_TAG: u32 = 0x0100_0000;
const COLOUR_PALETTE_UNUSED_MASK: u32 = 0x00FF_FF00;
const COLOUR_RGB_TAG: u32 = 0x0200_0000;

const FLAG_BOLD: u32 = 1 << 0;
const FLAG_ITALIC: u32 = 1 << 1;
const FLAG_FAINT: u32 = 1 << 2;
const FLAG_BLINK: u32 = 1 << 3;
const FLAG_INVERSE: u32 = 1 << 4;
const FLAG_INVISIBLE: u32 = 1 << 5;
const FLAG_STRIKETHROUGH: u32 = 1 << 6;
const FLAG_OVERLINE: u32 = 1 << 7;
const UNDERLINE_SHIFT: u32 = 8;
const UNDERLINE_MASK: u32 = 0x7 << UNDERLINE_SHIFT;
const FLAGS_KNOWN_MASK: u32 = 0x7FF;

pub const OP_BLANK_RUN: u8 = 0x01;
pub const OP_ASCII_RUN: u8 = 0x02;
pub const OP_NARROW_GRAPHEME: u8 = 0x03;
pub const OP_WIDE_GRAPHEME: u8 = 0x04;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PackedEnding {
    Here,
    Wraps,
    WrapsWide,
}

impl PackedEnding {
    #[must_use]
    pub const fn to_api(self) -> Ending {
        match self {
            PackedEnding::Here => Ending::Here,
            PackedEnding::Wraps => Ending::Wraps,
            PackedEnding::WrapsWide => Ending::WrapsWide,
        }
    }

    pub fn from_api(raw: i32) -> Result<Self, String> {
        match Ending::try_from(raw) {
            Ok(Ending::Here) => Ok(PackedEnding::Here),
            Ok(Ending::Wraps) => Ok(PackedEnding::Wraps),
            Ok(Ending::WrapsWide) => Ok(PackedEnding::WrapsWide),
            Ok(Ending::Unspecified) | Err(_) => {
                Err("a row of a frame does not say how it ends".to_owned())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PackedColour {
    Palette(u8),
    Rgb([u8; 3]),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PackedUnderline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl PackedUnderline {
    #[must_use]
    pub const fn is_underlined(self) -> bool {
        !matches!(self, PackedUnderline::None)
    }

    const fn to_bits(self) -> u32 {
        match self {
            PackedUnderline::None => 0,
            PackedUnderline::Single => 1,
            PackedUnderline::Double => 2,
            PackedUnderline::Curly => 3,
            PackedUnderline::Dotted => 4,
            PackedUnderline::Dashed => 5,
        }
    }

    const fn from_bits(bits: u32) -> Option<Self> {
        match bits {
            0 => Some(PackedUnderline::None),
            1 => Some(PackedUnderline::Single),
            2 => Some(PackedUnderline::Double),
            3 => Some(PackedUnderline::Curly),
            4 => Some(PackedUnderline::Dotted),
            5 => Some(PackedUnderline::Dashed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent terminal SGR attribute"
)]
pub struct StyleSpec {
    pub foreground: Option<PackedColour>,
    pub background: Option<PackedColour>,
    pub underline_colour: Option<PackedColour>,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub blink: bool,
    pub inverse: bool,
    pub invisible: bool,
    pub strikethrough: bool,
    pub overline: bool,
    pub underline: PackedUnderline,
}

impl StyleSpec {
    pub const PLAIN: Self = Self {
        foreground: None,
        background: None,
        underline_colour: None,
        bold: false,
        italic: false,
        faint: false,
        blink: false,
        inverse: false,
        invisible: false,
        strikethrough: false,
        overline: false,
        underline: PackedUnderline::None,
    };
}

impl Default for StyleSpec {
    fn default() -> Self {
        Self::PLAIN
    }
}

#[must_use]
pub const fn encode_colour(colour: Option<PackedColour>) -> u32 {
    match colour {
        None => COLOUR_NONE,
        Some(PackedColour::Palette(index)) => COLOUR_PALETTE_TAG | (index as u32),
        Some(PackedColour::Rgb([red, green, blue])) => {
            COLOUR_RGB_TAG | ((red as u32) << 16) | ((green as u32) << 8) | (blue as u32)
        }
    }
}

pub fn decode_colour(raw: u32) -> Result<Option<PackedColour>, String> {
    if raw == COLOUR_NONE {
        return Ok(None);
    }
    match raw & COLOUR_TAG_MASK {
        COLOUR_PALETTE_TAG if (raw & COLOUR_PALETTE_UNUSED_MASK) == 0 => {
            Ok(Some(PackedColour::Palette((raw & 0xFF) as u8)))
        }
        COLOUR_RGB_TAG => {
            let red = ((raw >> 16) & 0xFF) as u8;
            let green = ((raw >> 8) & 0xFF) as u8;
            let blue = (raw & 0xFF) as u8;
            Ok(Some(PackedColour::Rgb([red, green, blue])))
        }
        _ => Err(format!("the packed colour 0x{raw:08x} is invalid")),
    }
}

#[must_use]
pub const fn encode_style(style: &StyleSpec) -> PackedStyle {
    let mut flags = (style.underline.to_bits() << UNDERLINE_SHIFT) & UNDERLINE_MASK;
    if style.bold {
        flags |= FLAG_BOLD;
    }
    if style.italic {
        flags |= FLAG_ITALIC;
    }
    if style.faint {
        flags |= FLAG_FAINT;
    }
    if style.blink {
        flags |= FLAG_BLINK;
    }
    if style.inverse {
        flags |= FLAG_INVERSE;
    }
    if style.invisible {
        flags |= FLAG_INVISIBLE;
    }
    if style.strikethrough {
        flags |= FLAG_STRIKETHROUGH;
    }
    if style.overline {
        flags |= FLAG_OVERLINE;
    }
    PackedStyle {
        foreground: encode_colour(style.foreground),
        background: encode_colour(style.background),
        underline_colour: encode_colour(style.underline_colour),
        flags,
    }
}

pub fn decode_style(style: &PackedStyle) -> Result<StyleSpec, String> {
    if (style.flags & !FLAGS_KNOWN_MASK) != 0 {
        return Err(format!(
            "a packed style has unknown attribute flags 0x{:x}",
            style.flags
        ));
    }
    let underline_bits = (style.flags & UNDERLINE_MASK) >> UNDERLINE_SHIFT;
    let underline = PackedUnderline::from_bits(underline_bits)
        .ok_or_else(|| format!("a packed style has invalid underline {underline_bits}"))?;
    Ok(StyleSpec {
        foreground: decode_colour(style.foreground)?,
        background: decode_colour(style.background)?,
        underline_colour: decode_colour(style.underline_colour)?,
        bold: (style.flags & FLAG_BOLD) != 0,
        italic: (style.flags & FLAG_ITALIC) != 0,
        faint: (style.flags & FLAG_FAINT) != 0,
        blink: (style.flags & FLAG_BLINK) != 0,
        inverse: (style.flags & FLAG_INVERSE) != 0,
        invisible: (style.flags & FLAG_INVISIBLE) != 0,
        strikethrough: (style.flags & FLAG_STRIKETHROUGH) != 0,
        overline: (style.flags & FLAG_OVERLINE) != 0,
        underline,
    })
}

pub fn decode_styles_with<S>(
    styles: &[PackedStyle],
    max_styles: usize,
    mut map: impl FnMut(StyleSpec) -> S,
) -> Result<Vec<S>, String> {
    let limit = max_styles.min(PACKED_STYLES_MAX);
    if styles.len() > limit {
        return Err(format!(
            "a packed frame has {} styles, over the limit of {limit}",
            styles.len()
        ));
    }
    let mut decoded = Vec::with_capacity(styles.len());
    for style in styles {
        decoded.push(map(decode_style(style)?));
    }
    Ok(decoded)
}

pub fn decode_styles(styles: &[PackedStyle]) -> Result<Vec<StyleSpec>, String> {
    decode_styles_with(styles, PACKED_STYLES_MAX, |spec| spec)
}

#[derive(Default)]
pub struct StyleTable {
    styles: Vec<PackedStyle>,
    index: HashMap<StyleSpec, u32>,
}

impl StyleTable {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, style: StyleSpec) -> u32 {
        if style == StyleSpec::PLAIN {
            return 0;
        }
        if let Some(&existing) = self.index.get(&style) {
            return existing;
        }
        let next = u32::try_from(self.styles.len() + 1).expect("packed style index fits in u32");
        assert!(
            self.styles.len() < PACKED_STYLES_MAX,
            "packed frame style table stays within PACKED_STYLES_MAX"
        );
        self.styles.push(encode_style(&style));
        self.index.insert(style, next);
        next
    }

    #[must_use]
    pub fn into_styles(self) -> Vec<PackedStyle> {
        self.styles
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellRef<'a> {
    Blank,
    Narrow(&'a Grapheme),
    Wide(&'a Grapheme),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodedCell {
    Blank,
    Narrow(Grapheme),
    Wide(Grapheme),
}

fn push_varint(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
            out.push(byte);
        } else {
            out.push(byte);
            break;
        }
    }
}

fn read_varint(input: &[u8], pos: &mut usize) -> Result<u32, String> {
    let mut result: u32 = 0;
    let mut shift: u32 = 0;
    for _ in 0..5 {
        let &byte = input
            .get(*pos)
            .ok_or_else(|| "a packed line op stream ended unexpectedly".to_owned())?;
        *pos += 1;
        let payload = u32::from(byte & 0x7F);
        if shift == 28 && payload > 0x0F {
            return Err("a packed line varint overflows u32".to_owned());
        }
        result |= payload << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err("a packed line varint is too long".to_owned())
}

fn is_printable_ascii_grapheme(grapheme: &str) -> Option<u8> {
    let bytes = grapheme.as_bytes();
    if bytes.len() == 1 && (0x20..=0x7E).contains(&bytes[0]) {
        Some(bytes[0])
    } else {
        None
    }
}

#[must_use]
pub fn encode_line<C>(
    ending: PackedEnding,
    cells: &[C],
    styles: &mut StyleTable,
    mut cell_of: impl FnMut(&C) -> (CellRef<'_>, StyleSpec),
) -> PackedLine {
    let mut trimmed_len = cells.len();
    while trimmed_len > 0 {
        let (cell, style) = cell_of(&cells[trimmed_len - 1]);
        if cell == CellRef::Blank && style == StyleSpec::PLAIN {
            trimmed_len -= 1;
        } else {
            break;
        }
    }
    let active = &cells[..trimmed_len];
    if active.is_empty() {
        return PackedLine {
            ending: ending.to_api().into(),
            text: Vec::new(),
            ops: Vec::new(),
        };
    }

    let text_bytes: usize = active
        .iter()
        .map(|item| match cell_of(item).0 {
            CellRef::Blank => 0,
            CellRef::Narrow(grapheme) | CellRef::Wide(grapheme) => grapheme.len(),
        })
        .sum();
    let mut text = Vec::with_capacity(text_bytes);
    let mut ops = Vec::with_capacity(active.len().min(64) * 3);

    let mut at = 0;
    while at < active.len() {
        let (cell, style) = cell_of(&active[at]);
        let style_index = styles.intern(style);
        match cell {
            CellRef::Blank => {
                let start = at;
                at += 1;
                while at < active.len() {
                    let (next_cell, next_style) = cell_of(&active[at]);
                    if next_cell == CellRef::Blank && next_style == style {
                        at += 1;
                    } else {
                        break;
                    }
                }
                let count = u32::try_from(at - start).expect("blank run length fits in u32");
                ops.push(OP_BLANK_RUN);
                push_varint(&mut ops, style_index);
                push_varint(&mut ops, count);
            }
            CellRef::Narrow(grapheme) => {
                if let Some(first_byte) = is_printable_ascii_grapheme(grapheme.as_str()) {
                    let start = at;
                    text.push(first_byte);
                    at += 1;
                    while at < active.len() {
                        let (next_cell, next_style) = cell_of(&active[at]);
                        if next_style != style {
                            break;
                        }
                        let CellRef::Narrow(next) = next_cell else {
                            break;
                        };
                        let Some(byte) = is_printable_ascii_grapheme(next.as_str()) else {
                            break;
                        };
                        text.push(byte);
                        at += 1;
                    }
                    let count = u32::try_from(at - start).expect("ascii run length fits in u32");
                    ops.push(OP_ASCII_RUN);
                    push_varint(&mut ops, style_index);
                    push_varint(&mut ops, count);
                } else {
                    let byte_len =
                        u32::try_from(grapheme.len()).expect("grapheme byte length fits in u32");
                    text.extend_from_slice(grapheme.as_bytes());
                    ops.push(OP_NARROW_GRAPHEME);
                    push_varint(&mut ops, style_index);
                    push_varint(&mut ops, byte_len);
                    at += 1;
                }
            }
            CellRef::Wide(grapheme) => {
                let byte_len =
                    u32::try_from(grapheme.len()).expect("grapheme byte length fits in u32");
                text.extend_from_slice(grapheme.as_bytes());
                ops.push(OP_WIDE_GRAPHEME);
                push_varint(&mut ops, style_index);
                push_varint(&mut ops, byte_len);
                at += 1;
            }
        }
    }

    PackedLine {
        ending: ending.to_api().into(),
        text,
        ops,
    }
}

pub fn decode_line<S>(
    line: &PackedLine,
    columns: NonZeroU16,
    styles: &[S],
    plain_style: &S,
    mut push: impl FnMut(DecodedCell, &S),
) -> Result<PackedEnding, String> {
    let ending = PackedEnding::from_api(line.ending)?;
    let reserved = usize::from(ending == PackedEnding::WrapsWide);
    let max_cols = usize::from(columns.get()) - reserved;
    let text_str = std::str::from_utf8(&line.text)
        .map_err(|_| "a packed line has invalid utf-8 text".to_owned())?;

    let mut op_pos = 0usize;
    let mut text_pos = 0usize;
    let mut taken = 0usize;

    while op_pos < line.ops.len() {
        let opcode = line.ops[op_pos];
        op_pos += 1;
        let style_index = read_varint(&line.ops, &mut op_pos)?;
        let style = if style_index == 0 {
            plain_style
        } else {
            let idx = usize::try_from(style_index - 1)
                .map_err(|_| format!("packed style index {style_index} is out of range"))?;
            styles
                .get(idx)
                .ok_or_else(|| format!("packed style index {style_index} is out of range"))?
        };
        match opcode {
            OP_BLANK_RUN => {
                let count = read_varint(&line.ops, &mut op_pos)?;
                let count = usize::try_from(count)
                    .map_err(|_| "blank run count overflows usize".to_owned())?;
                if count == 0 {
                    return Err("a packed blank run has zero length".to_owned());
                }
                let next_taken = taken
                    .checked_add(count)
                    .filter(|&total| total <= max_cols)
                    .ok_or_else(|| {
                        format!("a row of {columns} columns overflows with blank run of {count}")
                    })?;
                for _ in 0..count {
                    push(DecodedCell::Blank, style);
                }
                taken = next_taken;
            }
            OP_ASCII_RUN => {
                let len = read_varint(&line.ops, &mut op_pos)?;
                let len = usize::try_from(len)
                    .map_err(|_| "ascii run length overflows usize".to_owned())?;
                if len == 0 {
                    return Err("a packed ascii run has zero length".to_owned());
                }
                let next_taken = taken
                    .checked_add(len)
                    .filter(|&total| total <= max_cols)
                    .ok_or_else(|| {
                        format!("a row of {columns} columns overflows with ascii run of {len}")
                    })?;
                let next_text = text_pos
                    .checked_add(len)
                    .filter(|&end| end <= text_str.len())
                    .ok_or_else(|| "a packed ascii run reads past the line text".to_owned())?;
                let slice = text_str
                    .get(text_pos..next_text)
                    .ok_or_else(|| "a packed ascii run is not on utf-8 boundaries".to_owned())?;
                if !slice.bytes().all(|byte| (0x20..=0x7E).contains(&byte)) {
                    return Err("a packed ascii run contains non-printable bytes".to_owned());
                }
                for offset in 0..len {
                    let single = &slice[offset..=offset];
                    let grapheme = Grapheme::from_str(single).map_err(|error| error.to_string())?;
                    push(DecodedCell::Narrow(grapheme), style);
                }
                text_pos = next_text;
                taken = next_taken;
            }
            OP_NARROW_GRAPHEME => {
                let byte_len = read_varint(&line.ops, &mut op_pos)?;
                let byte_len = usize::try_from(byte_len)
                    .map_err(|_| "grapheme byte length overflows usize".to_owned())?;
                if byte_len == 0 {
                    return Err("a packed narrow grapheme has zero length".to_owned());
                }
                let next_taken = taken
                    .checked_add(1)
                    .filter(|&total| total <= max_cols)
                    .ok_or_else(|| {
                        format!("a row of {columns} columns overflows with a narrow grapheme")
                    })?;
                let next_text = text_pos
                    .checked_add(byte_len)
                    .filter(|&end| end <= text_str.len())
                    .ok_or_else(|| {
                        "a packed narrow grapheme reads past the line text".to_owned()
                    })?;
                let slice = text_str.get(text_pos..next_text).ok_or_else(|| {
                    "a packed narrow grapheme splits a utf-8 character".to_owned()
                })?;
                let grapheme = Grapheme::from_str(slice).map_err(|error| error.to_string())?;
                push(DecodedCell::Narrow(grapheme), style);
                text_pos = next_text;
                taken = next_taken;
            }
            OP_WIDE_GRAPHEME => {
                let byte_len = read_varint(&line.ops, &mut op_pos)?;
                let byte_len = usize::try_from(byte_len)
                    .map_err(|_| "grapheme byte length overflows usize".to_owned())?;
                if byte_len == 0 {
                    return Err("a packed wide grapheme has zero length".to_owned());
                }
                let next_taken = taken
                    .checked_add(2)
                    .filter(|&total| total <= max_cols)
                    .ok_or_else(|| {
                        format!("a row of {columns} columns overflows with a wide grapheme")
                    })?;
                let next_text = text_pos
                    .checked_add(byte_len)
                    .filter(|&end| end <= text_str.len())
                    .ok_or_else(|| "a packed wide grapheme reads past the line text".to_owned())?;
                let slice = text_str
                    .get(text_pos..next_text)
                    .ok_or_else(|| "a packed wide grapheme splits a utf-8 character".to_owned())?;
                let grapheme = Grapheme::from_str(slice).map_err(|error| error.to_string())?;
                push(DecodedCell::Wide(grapheme), style);
                text_pos = next_text;
                taken = next_taken;
            }
            unknown => {
                return Err(format!("a packed line has unknown opcode 0x{unknown:02x}"));
            }
        }
    }

    if text_pos != text_str.len() {
        return Err("a packed line has unconsumed trailing text bytes".to_owned());
    }

    for _ in taken..max_cols {
        push(DecodedCell::Blank, plain_style);
    }

    Ok(ending)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_round_trips_all_colours_attributes_and_underlines() {
        let underlines = [
            PackedUnderline::None,
            PackedUnderline::Single,
            PackedUnderline::Double,
            PackedUnderline::Curly,
            PackedUnderline::Dotted,
            PackedUnderline::Dashed,
        ];
        for underline in underlines {
            let spec = StyleSpec {
                foreground: Some(PackedColour::Palette(196)),
                background: Some(PackedColour::Rgb([12, 34, 56])),
                underline_colour: Some(PackedColour::Rgb([255, 0, 128])),
                bold: true,
                italic: true,
                faint: true,
                blink: true,
                inverse: true,
                invisible: true,
                strikethrough: true,
                overline: true,
                underline,
            };
            let encoded = encode_style(&spec);
            assert_eq!(decode_style(&encoded), Ok(spec));
        }
        assert_eq!(encode_style(&StyleSpec::PLAIN), PackedStyle::default());
        assert_eq!(decode_style(&PackedStyle::default()), Ok(StyleSpec::PLAIN));
    }

    #[test]
    fn style_rejects_invalid_colour_tags_and_flags() {
        assert!(decode_colour(0x0000_0001).is_err());
        assert!(decode_colour(0x0100_0100).is_err());
        assert!(decode_colour(0x0300_0000).is_err());
        assert!(
            decode_style(&PackedStyle {
                flags: 6 << UNDERLINE_SHIFT,
                ..PackedStyle::default()
            })
            .is_err()
        );
        assert!(
            decode_style(&PackedStyle {
                flags: 1 << 11,
                ..PackedStyle::default()
            })
            .is_err()
        );
    }

    #[test]
    fn line_round_trips_ascii_wide_trailing_blanks_and_wraps_wide() {
        let accent = StyleSpec {
            foreground: Some(PackedColour::Rgb([200, 100, 50])),
            bold: true,
            underline: PackedUnderline::Curly,
            ..StyleSpec::PLAIN
        };
        let a = Grapheme::from_str("a").unwrap();
        let b = Grapheme::from_str("b").unwrap();
        let cjk = Grapheme::from_str("日").unwrap();
        let combined = Grapheme::from_str("e\u{0301}").unwrap();
        let mut table = StyleTable::new();
        let cells = vec![
            (CellRef::Narrow(&a), accent),
            (CellRef::Narrow(&b), accent),
            (CellRef::Wide(&cjk), StyleSpec::PLAIN),
            (CellRef::Narrow(&combined), accent),
            (CellRef::Blank, accent),
            (CellRef::Blank, StyleSpec::PLAIN),
            (CellRef::Blank, StyleSpec::PLAIN),
        ];
        let packed = encode_line(
            PackedEnding::WrapsWide,
            &cells,
            &mut table,
            |&(cell, style)| (cell, style),
        );
        let styles = decode_styles(&table.into_styles()).unwrap();
        let mut decoded = Vec::new();
        let ending = decode_line(
            &packed,
            NonZeroU16::new(9).unwrap(),
            &styles,
            &StyleSpec::PLAIN,
            |cell, style| {
                decoded.push((cell, *style));
            },
        )
        .unwrap();
        assert_eq!(ending, PackedEnding::WrapsWide);
        assert_eq!(decoded.len(), 7);
        assert_eq!(decoded[0], (DecodedCell::Narrow(a), accent));
        assert_eq!(decoded[1], (DecodedCell::Narrow(b), accent));
        assert_eq!(decoded[2], (DecodedCell::Wide(cjk), StyleSpec::PLAIN));
        assert_eq!(decoded[3], (DecodedCell::Narrow(combined), accent));
        assert_eq!(decoded[4], (DecodedCell::Blank, accent));
        assert_eq!(decoded[5], (DecodedCell::Blank, StyleSpec::PLAIN));
        assert_eq!(decoded[6], (DecodedCell::Blank, StyleSpec::PLAIN));
    }

    #[test]
    fn style_table_handles_more_than_u16_max_styles_and_decode_enforces_frame_cap() {
        let mut table = StyleTable::new();
        let count = usize::from(u16::MAX) + 128;
        for index in 0..count {
            let red = ((index >> 16) & 0xFF) as u8;
            let green = ((index >> 8) & 0xFF) as u8;
            let blue = (index & 0xFF) as u8;
            let style = StyleSpec {
                foreground: Some(PackedColour::Rgb([red, green, blue])),
                ..StyleSpec::PLAIN
            };
            let interned = table.intern(style);
            assert_eq!(interned, u32::try_from(index + 1).unwrap());
        }
        let encoded = table.into_styles();
        assert_eq!(encoded.len(), count);
        let decoded = decode_styles(&encoded).unwrap();
        assert_eq!(decoded.len(), count);
        assert!(decode_styles_with(&encoded, 16, |spec| spec).is_err());
    }

    #[test]
    fn line_decode_rejects_malformed_ops_utf8_and_overflows() {
        let plain = &StyleSpec::PLAIN;
        let styles: &[StyleSpec] = &[];
        let cols = NonZeroU16::new(4).unwrap();
        let mut out = Vec::new();

        let bad_utf8 = PackedLine {
            ending: Ending::Here.into(),
            text: vec![0xFF],
            ops: vec![OP_NARROW_GRAPHEME, 0, 1],
        };
        assert!(decode_line(&bad_utf8, cols, styles, plain, |c, s| out.push((c, *s))).is_err());

        let bad_style = PackedLine {
            ending: Ending::Here.into(),
            text: Vec::new(),
            ops: vec![OP_BLANK_RUN, 1, 1],
        };
        assert!(decode_line(&bad_style, cols, styles, plain, |c, s| out.push((c, *s))).is_err());

        let overflow = PackedLine {
            ending: Ending::WrapsWide.into(),
            text: Vec::new(),
            ops: vec![OP_BLANK_RUN, 0, 4],
        };
        assert!(decode_line(&overflow, cols, styles, plain, |c, s| out.push((c, *s))).is_err());

        let split_utf8 = PackedLine {
            ending: Ending::Here.into(),
            text: "日".as_bytes().to_vec(),
            ops: vec![OP_WIDE_GRAPHEME, 0, 1],
        };
        assert!(decode_line(&split_utf8, cols, styles, plain, |c, s| out.push((c, *s))).is_err());

        let trailing_text = PackedLine {
            ending: Ending::Here.into(),
            text: b"ab".to_vec(),
            ops: vec![OP_ASCII_RUN, 0, 1],
        };
        assert!(
            decode_line(&trailing_text, cols, styles, plain, |c, s| out
                .push((c, *s)))
            .is_err()
        );

        let control_ascii = PackedLine {
            ending: Ending::Here.into(),
            text: vec![0x1b],
            ops: vec![OP_ASCII_RUN, 0, 1],
        };
        assert!(
            decode_line(&control_ascii, cols, styles, plain, |c, s| out
                .push((c, *s)))
            .is_err()
        );
    }
}
