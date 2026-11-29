#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

const fn rgb(red: u8, green: u8, blue: u8) -> Rgb {
    Rgb { red, green, blue }
}

pub const INK: Rgb = rgb(0x1c, 0x1b, 0x29);
pub const TEXT: Rgb = rgb(0xe2, 0xe0, 0xef);
pub const SURFACE: Rgb = rgb(0x2d, 0x2b, 0x3d);
pub const LIFTED: Rgb = rgb(0x3b, 0x38, 0x53);
pub const RAISED: Rgb = rgb(0x4c, 0x48, 0x6a);
pub const RED: Rgb = rgb(0xff, 0x8f, 0xa3);
pub const GREEN: Rgb = rgb(0xa8, 0xe6, 0xa3);
pub const YELLOW: Rgb = rgb(0xf7, 0xd8, 0x8b);
pub const BLUE: Rgb = rgb(0x8c, 0xb4, 0xff);
pub const MAUVE: Rgb = rgb(0xc6, 0xa7, 0xff);
pub const CYAN: Rgb = rgb(0x86, 0xe1, 0xfc);
pub const PEACH: Rgb = rgb(0xf8, 0xb4, 0x8c);
pub const MUTE: Rgb = rgb(0x7f, 0x7b, 0x99);

pub const ACCENT: Rgb = MAUVE;

pub const ALL: [Rgb; 13] = [
    INK, TEXT, SURFACE, LIFTED, RAISED, RED, GREEN, YELLOW, BLUE, MAUVE, CYAN, PEACH, MUTE,
];
