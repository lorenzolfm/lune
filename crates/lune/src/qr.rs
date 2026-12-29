struct VersionSpec {
    version: usize,
    data_codewords: usize,
    ec_per_block: usize,
    group1_blocks: usize,
    group1_data: usize,
    group2_blocks: usize,
    group2_data: usize,
    alignments: &'static [usize],
}

const VERSIONS: &[VersionSpec] = &[
    VersionSpec {
        version: 1,
        data_codewords: 19,
        ec_per_block: 7,
        group1_blocks: 1,
        group1_data: 19,
        group2_blocks: 0,
        group2_data: 0,
        alignments: &[],
    },
    VersionSpec {
        version: 2,
        data_codewords: 34,
        ec_per_block: 10,
        group1_blocks: 1,
        group1_data: 34,
        group2_blocks: 0,
        group2_data: 0,
        alignments: &[6, 18],
    },
    VersionSpec {
        version: 3,
        data_codewords: 55,
        ec_per_block: 15,
        group1_blocks: 1,
        group1_data: 55,
        group2_blocks: 0,
        group2_data: 0,
        alignments: &[6, 22],
    },
    VersionSpec {
        version: 4,
        data_codewords: 80,
        ec_per_block: 20,
        group1_blocks: 1,
        group1_data: 80,
        group2_blocks: 0,
        group2_data: 0,
        alignments: &[6, 26],
    },
    VersionSpec {
        version: 5,
        data_codewords: 108,
        ec_per_block: 26,
        group1_blocks: 1,
        group1_data: 108,
        group2_blocks: 0,
        group2_data: 0,
        alignments: &[6, 30],
    },
    VersionSpec {
        version: 6,
        data_codewords: 136,
        ec_per_block: 18,
        group1_blocks: 2,
        group1_data: 68,
        group2_blocks: 0,
        group2_data: 0,
        alignments: &[6, 34],
    },
    VersionSpec {
        version: 7,
        data_codewords: 156,
        ec_per_block: 20,
        group1_blocks: 2,
        group1_data: 78,
        group2_blocks: 0,
        group2_data: 0,
        alignments: &[6, 22, 38],
    },
    VersionSpec {
        version: 8,
        data_codewords: 194,
        ec_per_block: 24,
        group1_blocks: 2,
        group1_data: 97,
        group2_blocks: 0,
        group2_data: 0,
        alignments: &[6, 24, 42],
    },
    VersionSpec {
        version: 9,
        data_codewords: 232,
        ec_per_block: 30,
        group1_blocks: 2,
        group1_data: 116,
        group2_blocks: 0,
        group2_data: 0,
        alignments: &[6, 26, 46],
    },
    VersionSpec {
        version: 10,
        data_codewords: 274,
        ec_per_block: 18,
        group1_blocks: 2,
        group1_data: 68,
        group2_blocks: 2,
        group2_data: 69,
        alignments: &[6, 28, 50],
    },
];

#[derive(Debug, PartialEq, Eq)]
pub struct QrCode {
    size: usize,
    modules: Vec<bool>,
}

impl QrCode {
    pub fn encode(data: &[u8]) -> Result<Self, String> {
        let spec = select_version(data.len()).ok_or_else(|| {
            format!(
                "QR payload of {} bytes exceeds supported capacity",
                data.len()
            )
        })?;
        let codewords = build_codewords(data, spec);
        let size = spec.version * 4 + 17;
        let mut base = Grid::new(size);
        draw_function_patterns(&mut base, spec);
        draw_codewords(&mut base, &codewords);

        let mut best_mask = 0u8;
        let mut best_penalty = u32::MAX;
        let mut best_grid = base.clone();
        for mask in 0..8u8 {
            let mut candidate = base.clone();
            apply_mask(&mut candidate, mask);
            draw_format_bits(&mut candidate, mask);
            let penalty = penalty_score(&candidate);
            if penalty < best_penalty {
                best_penalty = penalty;
                best_mask = mask;
                best_grid = candidate;
            }
        }
        let _ = best_mask;
        assert!(size >= MIN_QR_SIZE);
        assert_eq!(best_grid.modules.len(), size * size);
        Ok(Self {
            size,
            modules: best_grid.modules,
        })
    }

    #[must_use]
    #[cfg(test)]
    pub fn size(&self) -> usize {
        self.size
    }

    #[must_use]
    pub fn rendered_width(&self) -> usize {
        assert!(self.size >= MIN_QR_SIZE);
        let width = self.size + QUIET * 2;
        assert!(width <= RENDERED_WIDTH_MAX);
        width
    }

    #[must_use]
    pub fn rendered_height(&self) -> usize {
        let width = self.rendered_width();
        assert!(width > 0);
        width.div_ceil(2)
    }

    #[must_use]
    pub fn is_dark(&self, row: usize, col: usize) -> bool {
        assert!(row < self.size);
        assert!(col < self.size);
        self.modules[row * self.size + col]
    }

    #[must_use]
    pub fn half_block_pair(&self, cell_row: usize, col: usize) -> (bool, bool) {
        let total = self.rendered_width();
        assert!(cell_row < self.rendered_height());
        assert!(col < total);
        let dark_at = |row: usize, c: usize| -> bool {
            if row < QUIET || c < QUIET || row >= QUIET + self.size || c >= QUIET + self.size {
                return false;
            }
            self.is_dark(row - QUIET, c - QUIET)
        };
        let top_row = cell_row * 2;
        let top = dark_at(top_row, col);
        let bottom = if top_row + 1 < total {
            dark_at(top_row + 1, col)
        } else {
            false
        };
        (top, bottom)
    }

    #[must_use]
    #[cfg(test)]
    pub fn render_half_blocks(&self) -> String {
        let total = self.rendered_width();
        let rows = self.rendered_height();
        let mut out = String::new();
        for cell_row in 0..rows {
            for col in 0..total {
                let (top_dark, bottom_dark) = self.half_block_pair(cell_row, col);
                let ch = match (!top_dark, !bottom_dark) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                };
                out.push(ch);
            }
            out.push('\n');
        }
        out
    }

    #[must_use]
    pub fn render_half_blocks_ansi(&self) -> String {
        const BLACK_ON_WHITE: &str = "\x1b[38;5;16;48;5;231m";
        const RESET: &str = "\x1b[0m";
        let total = self.rendered_width();
        let rows = self.rendered_height();
        let mut out =
            String::with_capacity(rows * (total * 3 + BLACK_ON_WHITE.len() + RESET.len() + 1));
        for cell_row in 0..rows {
            out.push_str(BLACK_ON_WHITE);
            for col in 0..total {
                let ch = half_block_char(self.half_block_pair(cell_row, col));
                out.push(ch);
            }
            out.push_str(RESET);
            out.push('\n');
        }
        assert_eq!(out.lines().count(), rows);
        out
    }
}

const MIN_QR_SIZE: usize = 21;
const QUIET: usize = 2;
pub const RENDERED_WIDTH_MAX: usize = (10 * 4 + 17) + QUIET * 2;

const _: () = {
    assert!(MIN_QR_SIZE == 21);
    assert!(QUIET >= 2);
    assert!(VERSIONS[VERSIONS.len() - 1].version * 4 + 17 + QUIET * 2 == RENDERED_WIDTH_MAX);
};

#[must_use]
pub fn half_block_char((top_dark, bottom_dark): (bool, bool)) -> char {
    match (top_dark, bottom_dark) {
        (true, true) => '█',
        (true, false) => '▀',
        (false, true) => '▄',
        (false, false) => ' ',
    }
}

#[derive(Clone)]
struct Grid {
    size: usize,
    modules: Vec<bool>,
    function: Vec<bool>,
}

impl Grid {
    fn new(size: usize) -> Self {
        Self {
            size,
            modules: vec![false; size * size],
            function: vec![false; size * size],
        }
    }

    fn set_function(&mut self, row: usize, col: usize, dark: bool) {
        let index = row * self.size + col;
        self.modules[index] = dark;
        self.function[index] = true;
    }

    fn set_data(&mut self, row: usize, col: usize, dark: bool) {
        let index = row * self.size + col;
        self.modules[index] = dark;
    }

    fn is_dark(&self, row: usize, col: usize) -> bool {
        self.modules[row * self.size + col]
    }

    fn is_function(&self, row: usize, col: usize) -> bool {
        self.function[row * self.size + col]
    }
}

fn select_version(byte_len: usize) -> Option<&'static VersionSpec> {
    for spec in VERSIONS {
        let count_bits = if spec.version <= 9 { 8 } else { 16 };
        let needed_bits = 4 + count_bits + byte_len * 8;
        if needed_bits <= spec.data_codewords * 8 {
            return Some(spec);
        }
    }
    None
}

fn build_codewords(data: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let mut bits: Vec<bool> = Vec::with_capacity(spec.data_codewords * 8);
    push_bits(&mut bits, 0b0100, 4);
    let count_bits = if spec.version <= 9 { 8 } else { 16 };
    push_bits(&mut bits, data.len() as u32, count_bits);
    for &byte in data {
        push_bits(&mut bits, u32::from(byte), 8);
    }
    let capacity_bits = spec.data_codewords * 8;
    let terminator = (capacity_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, terminator);
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }
    let mut data_bytes = Vec::with_capacity(spec.data_codewords);
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        data_bytes.push(byte);
    }
    let pad = [0xECu8, 0x11u8];
    let mut pad_index = 0;
    while data_bytes.len() < spec.data_codewords {
        data_bytes.push(pad[pad_index % 2]);
        pad_index += 1;
    }

    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.group1_blocks + spec.group2_blocks);
    let mut offset = 0;
    for _ in 0..spec.group1_blocks {
        data_blocks.push(&data_bytes[offset..offset + spec.group1_data]);
        offset += spec.group1_data;
    }
    for _ in 0..spec.group2_blocks {
        data_blocks.push(&data_bytes[offset..offset + spec.group2_data]);
        offset += spec.group2_data;
    }
    assert_eq!(offset, spec.data_codewords);

    let generator = rs_generator(spec.ec_per_block);
    let ec_blocks: Vec<Vec<u8>> = data_blocks
        .iter()
        .map(|block| rs_remainder(block, &generator))
        .collect();

    let max_data_len = spec.group1_data.max(spec.group2_data);
    let mut interleaved = Vec::with_capacity(
        spec.data_codewords + (spec.group1_blocks + spec.group2_blocks) * spec.ec_per_block,
    );
    for idx in 0..max_data_len {
        for block in &data_blocks {
            if let Some(&byte) = block.get(idx) {
                interleaved.push(byte);
            }
        }
    }
    for idx in 0..spec.ec_per_block {
        for block in &ec_blocks {
            interleaved.push(block[idx]);
        }
    }
    interleaved
}

fn push_bits(bits: &mut Vec<bool>, value: u32, count: usize) {
    for shift in (0..count).rev() {
        bits.push(((value >> shift) & 1) != 0);
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut result = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            result ^= a;
        }
        let carry = (a & 0x80) != 0;
        a <<= 1;
        if carry {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    result
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for idx in 0..degree {
            poly[idx] = gf_mul(poly[idx], root);
            if idx + 1 < degree {
                poly[idx] ^= poly[idx + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    poly
}

fn rs_remainder(data: &[u8], generator: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; generator.len()];
    for &byte in data {
        let factor = byte ^ rem[0];
        rem.rotate_left(1);
        if let Some(last) = rem.last_mut() {
            *last = 0;
        }
        for (slot, &coeff) in rem.iter_mut().zip(generator.iter()) {
            *slot ^= gf_mul(coeff, factor);
        }
    }
    rem
}

fn draw_function_patterns(grid: &mut Grid, spec: &VersionSpec) {
    let size = grid.size;
    for idx in 0..size {
        let dark = idx.is_multiple_of(2);
        grid.set_function(6, idx, dark);
        grid.set_function(idx, 6, dark);
    }

    draw_finder(grid, 3, 3);
    draw_finder(grid, 3, size - 4);
    draw_finder(grid, size - 4, 3);

    for &row in spec.alignments {
        for &col in spec.alignments {
            let on_finder =
                (row == 6 && (col == 6 || col == size - 7)) || (row == size - 7 && col == 6);
            if !on_finder {
                draw_alignment(grid, row, col);
            }
        }
    }

    draw_format_bits(grid, 0);
    if spec.version >= 7 {
        draw_version_bits(grid, spec.version);
    }
}

fn draw_finder(grid: &mut Grid, center_row: usize, center_col: usize) {
    let size = grid.size as isize;
    for dr in -4isize..=4 {
        for dc in -4isize..=4 {
            let r = center_row as isize + dr;
            let c = center_col as isize + dc;
            if r >= 0 && r < size && c >= 0 && c < size {
                let dist = dr.abs().max(dc.abs());
                let dark = dist != 2 && dist != 4;
                grid.set_function(r as usize, c as usize, dark);
            }
        }
    }
}

fn draw_alignment(grid: &mut Grid, center_row: usize, center_col: usize) {
    for dr in -2isize..=2 {
        for dc in -2isize..=2 {
            let dist = dr.abs().max(dc.abs());
            let dark = dist != 1;
            let r = (center_row as isize + dr) as usize;
            let c = (center_col as isize + dc) as usize;
            grid.set_function(r, c, dark);
        }
    }
}

fn draw_format_bits(grid: &mut Grid, mask: u8) {
    let data = (0b01u32 << 3) | u32::from(mask);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;
    let size = grid.size;

    for idx in 0..=5 {
        grid.set_function(8, idx, ((bits >> (14 - idx)) & 1) != 0);
    }
    grid.set_function(8, 7, ((bits >> 8) & 1) != 0);
    grid.set_function(8, 8, ((bits >> 7) & 1) != 0);
    grid.set_function(7, 8, ((bits >> 6) & 1) != 0);
    for idx in 9..15 {
        grid.set_function(14 - idx, 8, ((bits >> (14 - idx)) & 1) != 0);
    }

    for idx in 0..8 {
        grid.set_function(8, size - 1 - idx, ((bits >> idx) & 1) != 0);
    }
    for idx in 8..15 {
        grid.set_function(size - 15 + idx, 8, ((bits >> idx) & 1) != 0);
    }
    grid.set_function(size - 8, 8, true);
}

fn draw_version_bits(grid: &mut Grid, version: usize) {
    let mut rem = version as u32;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    let bits = ((version as u32) << 12) | rem;
    let size = grid.size;
    for idx in 0..18 {
        let dark = ((bits >> idx) & 1) != 0;
        let a = size - 11 + (idx % 3);
        let b = idx / 3;
        grid.set_function(a, b, dark);
        grid.set_function(b, a, dark);
    }
}

fn draw_codewords(grid: &mut Grid, codewords: &[u8]) {
    let size = grid.size;
    let mut bit_index = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = size as isize - 1;
    let mut upward = true;
    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let row = if upward { size - 1 - step } else { step };
            for delta in 0..2 {
                let col = (right - delta) as usize;
                if !grid.is_function(row, col) {
                    let dark = if bit_index < total_bits {
                        let byte = codewords[bit_index / 8];
                        let shift = 7 - (bit_index % 8);
                        ((byte >> shift) & 1) != 0
                    } else {
                        false
                    };
                    grid.set_data(row, col, dark);
                    bit_index += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn apply_mask(grid: &mut Grid, mask: u8) {
    let size = grid.size;
    for row in 0..size {
        for col in 0..size {
            if grid.is_function(row, col) {
                continue;
            }
            let invert = match mask {
                0 => (row + col).is_multiple_of(2),
                1 => row.is_multiple_of(2),
                2 => col.is_multiple_of(3),
                3 => (row + col).is_multiple_of(3),
                4 => (row / 2 + col / 3).is_multiple_of(2),
                5 => (row * col).is_multiple_of(2) && (row * col).is_multiple_of(3),
                6 => ((row * col) % 2 + (row * col) % 3).is_multiple_of(2),
                7 => ((row + col) % 2 + (row * col) % 3).is_multiple_of(2),
                _ => false,
            };
            if invert {
                let dark = grid.is_dark(row, col);
                grid.set_data(row, col, !dark);
            }
        }
    }
}

fn penalty_score(grid: &Grid) -> u32 {
    let size = grid.size;
    let mut score = 0u32;

    for row in 0..size {
        let mut run_color = grid.is_dark(row, 0);
        let mut run_len = 1u32;
        for col in 1..size {
            let color = grid.is_dark(row, col);
            if color == run_color {
                run_len += 1;
                if run_len == 5 {
                    score += 3;
                } else if run_len > 5 {
                    score += 1;
                }
            } else {
                run_color = color;
                run_len = 1;
            }
        }
    }

    for col in 0..size {
        let mut run_color = grid.is_dark(0, col);
        let mut run_len = 1u32;
        for row in 1..size {
            let color = grid.is_dark(row, col);
            if color == run_color {
                run_len += 1;
                if run_len == 5 {
                    score += 3;
                } else if run_len > 5 {
                    score += 1;
                }
            } else {
                run_color = color;
                run_len = 1;
            }
        }
    }

    for row in 0..size - 1 {
        for col in 0..size - 1 {
            let color = grid.is_dark(row, col);
            if color == grid.is_dark(row, col + 1)
                && color == grid.is_dark(row + 1, col)
                && color == grid.is_dark(row + 1, col + 1)
            {
                score += 3;
            }
        }
    }

    let dark_count = grid.modules.iter().filter(|&&m| m).count();
    let total = size * size;
    let k = ((dark_count * 20).abs_diff(total * 10)) / total;
    score += (k as u32) * 10;

    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_pairing_url_with_valid_finder_patterns_and_half_blocks() {
        let url = "lune://pair?host=mac.tail1234.ts.net&token=abcdefghijklmnopqrstuvwxyz012345";
        let qr = QrCode::encode(url.as_bytes()).unwrap();
        assert!(qr.size() >= 29);
        assert!(qr.is_dark(0, 0));
        assert!(qr.is_dark(3, 3));
        assert!(!qr.is_dark(1, 1));
        assert!(qr.is_dark(0, qr.size() - 1));
        assert!(qr.is_dark(qr.size() - 1, 0));
        assert!(qr.is_dark(qr.size() - 8, 8));

        let rendered = qr.render_half_blocks();
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), (qr.size() + 4).div_ceil(2));
        assert!(
            rendered
                .chars()
                .all(|ch| matches!(ch, '█' | '▀' | '▄' | ' ' | '\n'))
        );
    }

    #[test]
    fn rejects_payload_larger_than_supported_versions() {
        let huge = vec![b'a'; 300];
        assert!(QrCode::encode(&huge).is_err());
    }

    #[test]
    fn ansi_half_blocks_set_explicit_black_and_white_reset_per_line_and_preserve_quiet_zone() {
        let url = "lune://pair?host=mac.tail1234.ts.net&token=abcdefghijklmnopqrstuvwxyz012345";
        let qr = QrCode::encode(url.as_bytes()).unwrap();
        let rendered = qr.render_half_blocks_ansi();
        let lines: Vec<&str> = rendered.lines().collect();
        let width = qr.rendered_width();
        let height = qr.rendered_height();
        assert_eq!(width, qr.size() + 4);
        assert_eq!(lines.len(), height);

        let prefix = "\x1b[38;5;16;48;5;231m";
        let suffix = "\x1b[0m";
        for (row_idx, line) in lines.iter().enumerate() {
            assert!(
                line.starts_with(prefix),
                "row {row_idx} must set explicit black-on-white ANSI colors"
            );
            assert!(
                line.ends_with(suffix),
                "row {row_idx} must reset ANSI styling before newline"
            );
            let body = &line[prefix.len()..line.len() - suffix.len()];
            let cells: Vec<char> = body.chars().collect();
            assert_eq!(cells.len(), width);
            assert!(
                cells.iter().all(|ch| matches!(ch, '█' | '▀' | '▄' | ' ')),
                "row {row_idx} must contain only half-block glyphs"
            );
            assert_eq!(cells[0], ' ', "left quiet zone col 0 must be white");
            assert_eq!(cells[1], ' ', "left quiet zone col 1 must be white");
            assert_eq!(cells[width - 2], ' ', "right quiet zone must be white");
            assert_eq!(cells[width - 1], ' ', "right quiet zone must be white");
        }

        let top_body = &lines[0][prefix.len()..lines[0].len() - suffix.len()];
        assert!(
            top_body.chars().all(|ch| ch == ' '),
            "top 2-module quiet zone row must be solid white"
        );
        let bottom_body = &lines[height - 1][prefix.len()..lines[height - 1].len() - suffix.len()];
        assert!(
            bottom_body.chars().all(|ch| ch == ' '),
            "bottom quiet zone row must be solid white"
        );

        let finder_row = &lines[1][prefix.len()..lines[1].len() - suffix.len()];
        let finder_cells: Vec<char> = finder_row.chars().collect();
        assert_eq!(
            finder_cells[2],
            half_block_char((qr.is_dark(0, 0), qr.is_dark(1, 0)))
        );
    }
}
