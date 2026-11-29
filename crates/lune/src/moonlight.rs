use lune_protocol::moonlight::{self as palette, Rgb};
use ratatui::style::Color;

const fn of(Rgb { red, green, blue }: Rgb) -> Color {
    Color::Rgb(red, green, blue)
}

pub const INK: Color = of(palette::INK);
pub const TEXT: Color = of(palette::TEXT);
pub const SURFACE: Color = of(palette::SURFACE);
pub const LIFTED: Color = of(palette::LIFTED);
pub const RAISED: Color = of(palette::RAISED);
pub const RED: Color = of(palette::RED);
pub const GREEN: Color = of(palette::GREEN);
pub const YELLOW: Color = of(palette::YELLOW);
pub const BLUE: Color = of(palette::BLUE);
pub const MAUVE: Color = of(palette::MAUVE);
pub const CYAN: Color = of(palette::CYAN);
pub const PEACH: Color = of(palette::PEACH);
pub const MUTE: Color = of(palette::MUTE);
pub const ACCENT: Color = of(palette::ACCENT);

#[cfg(test)]
pub const ALL: [Color; 13] = [
    INK, TEXT, SURFACE, LIFTED, RAISED, RED, GREEN, YELLOW, BLUE, MAUVE, CYAN, PEACH, MUTE,
];
