use lune_protocol::moonlight::{self, Rgb};
use lune_protocol::project_colour;
use ratatui::style::Color;

pub const fn colour_of(Rgb { red, green, blue }: Rgb) -> Color {
    Color::Rgb(red, green, blue)
}

pub const INK: Color = colour_of(moonlight::INK);
pub const TEXT: Color = colour_of(moonlight::TEXT);
pub const SURFACE: Color = colour_of(moonlight::SURFACE);
pub const LIFTED: Color = colour_of(moonlight::LIFTED);
pub const RAISED: Color = colour_of(moonlight::RAISED);
pub const RED: Color = colour_of(moonlight::RED);
pub const GREEN: Color = colour_of(moonlight::GREEN);
pub const YELLOW: Color = colour_of(moonlight::YELLOW);
pub const BLUE: Color = colour_of(moonlight::BLUE);
pub const MAUVE: Color = colour_of(moonlight::MAUVE);
pub const CYAN: Color = colour_of(moonlight::CYAN);
pub const PEACH: Color = colour_of(moonlight::PEACH);
pub const MUTE: Color = colour_of(moonlight::MUTE);
pub const ACCENT: Color = colour_of(moonlight::ACCENT);

pub fn project(id: u64) -> Color {
    colour_of(project_colour::of(id))
}

#[cfg(test)]
pub fn all() -> [Color; 13] {
    moonlight::ALL.map(colour_of)
}
