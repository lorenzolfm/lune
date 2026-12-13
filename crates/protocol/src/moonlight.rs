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
pub const MUTE: Rgb = rgb(0x96, 0x92, 0xb0);

pub const ACCENT: Rgb = MAUVE;

pub const ALL: [Rgb; 13] = [
    INK, TEXT, SURFACE, LIFTED, RAISED, RED, GREEN, YELLOW, BLUE, MAUVE, CYAN, PEACH, MUTE,
];

#[cfg(test)]
mod tests {
    use super::*;

    fn linearize(channel: u8) -> f64 {
        let srgb = f64::from(channel) / 255.0;
        if srgb <= 0.04045 {
            srgb / 12.92
        } else {
            ((srgb + 0.055) / 1.055).powf(2.4)
        }
    }

    fn relative_luminance(colour: Rgb) -> f64 {
        0.2126 * linearize(colour.red)
            + 0.7152 * linearize(colour.green)
            + 0.0722 * linearize(colour.blue)
    }

    fn contrast_ratio(one: Rgb, other: Rgb) -> f64 {
        let first = relative_luminance(one);
        let second = relative_luminance(other);
        let (lighter, darker) = if first >= second {
            (first, second)
        } else {
            (second, first)
        };
        (lighter + 0.05) / (darker + 0.05)
    }

    #[test]
    fn every_foreground_colour_keeps_readable_contrast_on_the_moonlight_grounds() {
        let grounds = [INK, SURFACE, LIFTED, RAISED];
        let foregrounds = [
            ("TEXT", TEXT),
            ("RED", RED),
            ("GREEN", GREEN),
            ("YELLOW", YELLOW),
            ("BLUE", BLUE),
            ("MAUVE", MAUVE),
            ("CYAN", CYAN),
            ("PEACH", PEACH),
            ("MUTE", MUTE),
        ];
        assert_eq!(grounds.len() + foregrounds.len(), ALL.len());
        for colour in ALL {
            assert!(
                grounds.contains(&colour) || foregrounds.iter().any(|(_, fg)| *fg == colour),
                "{colour:?} in ALL is neither a ground nor a foreground"
            );
        }

        let floors = [
            ("INK", INK, 4.5),
            ("SURFACE", SURFACE, 4.5),
            ("LIFTED", LIFTED, 3.0),
        ];
        for (fg_name, fg) in foregrounds {
            for (bg_name, bg, floor) in floors {
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= floor,
                    "{fg_name} on {bg_name} has contrast {ratio:.2}:1, below {floor}:1"
                );
            }
        }
    }
}
