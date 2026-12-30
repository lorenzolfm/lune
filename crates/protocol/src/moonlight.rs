#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

const fn rgb(red: u8, green: u8, blue: u8) -> Rgb {
    Rgb { red, green, blue }
}

const LIGHT_LUMINANCE_MIN: f64 = 0.179;

pub const READABLE_CONTRAST_MIN: f64 = 4.5;
pub const NON_TEXT_CONTRAST_MIN: f64 = 3.0;

impl Rgb {
    #[must_use]
    pub const fn new(red: u8, green: u8, blue: u8) -> Rgb {
        rgb(red, green, blue)
    }

    #[must_use]
    pub const fn same(self, other: Rgb) -> bool {
        self.red == other.red && self.green == other.green && self.blue == other.blue
    }

    #[must_use]
    pub fn luminance(self) -> f64 {
        fn linear(channel: u8) -> f64 {
            let srgb = f64::from(channel) / 255.0;
            let linear = if srgb <= 0.04045 {
                srgb / 12.92
            } else {
                ((srgb + 0.055) / 1.055).powf(2.4)
            };
            assert!((0.0..=1.0).contains(&linear));
            linear
        }
        let luminance =
            0.2126 * linear(self.red) + 0.7152 * linear(self.green) + 0.0722 * linear(self.blue);
        assert!((0.0..=1.0).contains(&luminance));
        luminance
    }

    #[must_use]
    pub fn contrast(self, other: Rgb) -> f64 {
        let one = self.luminance();
        let two = other.luminance();
        let (lighter, darker) = if one >= two { (one, two) } else { (two, one) };
        let ratio = (lighter + 0.05) / (darker + 0.05);
        assert!((1.0..=21.0).contains(&ratio));
        ratio
    }

    #[must_use]
    pub fn scheme(self) -> ColorScheme {
        if self.luminance() > LIGHT_LUMINANCE_MIN {
            ColorScheme::Light
        } else {
            ColorScheme::Dark
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorScheme {
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Contrast {
    Standard,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hue {
    Red,
    Green,
    Yellow,
    Blue,
    Mauve,
    Cyan,
    Peach,
    Mute,
    Accent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Theme {
    pub ink: Rgb,
    pub text: Rgb,
    pub surface: Rgb,
    pub lifted: Rgb,
    pub raised: Rgb,
    pub red: Rgb,
    pub green: Rgb,
    pub yellow: Rgb,
    pub blue: Rgb,
    pub mauve: Rgb,
    pub cyan: Rgb,
    pub peach: Rgb,
    pub mute: Rgb,
    pub rule: Rgb,
    pub edge: Rgb,
    pub fill_accent: Rgb,
    pub fill_blue: Rgb,
    pub fill_red: Rgb,
    pub fill_mute: Rgb,
    pub border: Rgb,
}

impl Theme {
    #[must_use]
    pub const fn of(scheme: ColorScheme, contrast: Contrast) -> Theme {
        match (scheme, contrast) {
            (ColorScheme::Dark, Contrast::Standard) => DARK,
            (ColorScheme::Light, Contrast::Standard) => LIGHT,
            (ColorScheme::Dark, Contrast::High) => HIGH_CONTRAST_DARK,
            (ColorScheme::Light, Contrast::High) => HIGH_CONTRAST_LIGHT,
        }
    }

    #[must_use]
    pub const fn accent(self) -> Rgb {
        self.mauve
    }

    #[must_use]
    pub const fn hue(self, hue: Hue) -> Rgb {
        match hue {
            Hue::Red => self.red,
            Hue::Green => self.green,
            Hue::Yellow => self.yellow,
            Hue::Blue => self.blue,
            Hue::Mauve => self.mauve,
            Hue::Cyan => self.cyan,
            Hue::Peach => self.peach,
            Hue::Mute => self.mute,
            Hue::Accent => self.accent(),
        }
    }

    #[must_use]
    pub fn readable_on(self, foreground: Rgb, ground: Rgb) -> Rgb {
        if foreground.contrast(ground) >= READABLE_CONTRAST_MIN {
            return foreground;
        }
        if self.text.contrast(ground) >= self.ink.contrast(ground) {
            self.text
        } else {
            self.ink
        }
    }

    #[must_use]
    pub const fn all(self) -> [Rgb; 15] {
        [
            self.ink,
            self.text,
            self.surface,
            self.lifted,
            self.raised,
            self.red,
            self.green,
            self.yellow,
            self.blue,
            self.mauve,
            self.cyan,
            self.peach,
            self.mute,
            self.rule,
            self.edge,
        ]
    }
}

pub const DARK: Theme = Theme {
    ink: rgb(0x1c, 0x1b, 0x29),
    text: rgb(0xe2, 0xe0, 0xef),
    surface: rgb(0x2d, 0x2b, 0x3d),
    lifted: rgb(0x3b, 0x38, 0x53),
    raised: rgb(0x4c, 0x48, 0x6a),
    red: rgb(0xff, 0x8f, 0xa3),
    green: rgb(0xa8, 0xe6, 0xa3),
    yellow: rgb(0xf7, 0xd8, 0x8b),
    blue: rgb(0x8c, 0xb4, 0xff),
    mauve: rgb(0xc6, 0xa7, 0xff),
    cyan: rgb(0x86, 0xe1, 0xfc),
    peach: rgb(0xf8, 0xb4, 0x8c),
    mute: rgb(0x96, 0x92, 0xb0),
    rule: rgb(0x7b, 0x77, 0x96),
    edge: rgb(0xa2, 0x9e, 0xbd),
    fill_accent: rgb(0x6d, 0x42, 0xb8),
    fill_blue: rgb(0x28, 0x5c, 0xb8),
    fill_red: rgb(0xb8, 0x28, 0x4c),
    fill_mute: rgb(0x5f, 0x5b, 0x7a),
    border: rgb(0x8c, 0x87, 0xa8),
};

pub const LIGHT: Theme = Theme {
    ink: rgb(0xf8, 0xf7, 0xfc),
    text: rgb(0x1c, 0x1b, 0x29),
    surface: rgb(0xee, 0xec, 0xf6),
    lifted: rgb(0xe2, 0xdf, 0xf0),
    raised: rgb(0xd4, 0xd0, 0xe6),
    red: rgb(0xa6, 0x1b, 0x3e),
    green: rgb(0x19, 0x61, 0x2e),
    yellow: rgb(0x73, 0x50, 0x00),
    blue: rgb(0x1b, 0x4f, 0xa8),
    mauve: rgb(0x62, 0x33, 0xa8),
    cyan: rgb(0x0b, 0x5e, 0x73),
    peach: rgb(0x8f, 0x3b, 0x0d),
    mute: rgb(0x5f, 0x5b, 0x7a),
    rule: rgb(0x7f, 0x7b, 0x9a),
    edge: rgb(0x69, 0x65, 0x84),
    fill_accent: rgb(0x62, 0x33, 0xa8),
    fill_blue: rgb(0x1b, 0x4f, 0xa8),
    fill_red: rgb(0xa6, 0x1b, 0x3e),
    fill_mute: rgb(0x5f, 0x5b, 0x7a),
    border: rgb(0x6d, 0x69, 0x88),
};

pub const HIGH_CONTRAST_DARK: Theme = Theme {
    ink: rgb(0x0c, 0x0b, 0x14),
    text: rgb(0xff, 0xff, 0xff),
    surface: rgb(0x17, 0x16, 0x24),
    lifted: rgb(0x22, 0x20, 0x36),
    raised: rgb(0x2e, 0x2b, 0x47),
    red: rgb(0xff, 0xb8, 0xc6),
    green: rgb(0xb8, 0xf5, 0xb3),
    yellow: rgb(0xff, 0xe6, 0x99),
    blue: rgb(0xb3, 0xd1, 0xff),
    mauve: rgb(0xde, 0xc9, 0xff),
    cyan: rgb(0x9e, 0xea, 0xff),
    peach: rgb(0xff, 0xc7, 0xa6),
    mute: rgb(0xae, 0xaa, 0xcb),
    rule: rgb(0x88, 0x84, 0xa6),
    edge: rgb(0xa4, 0xa0, 0xc2),
    fill_accent: rgb(0x5a, 0x2d, 0xa3),
    fill_blue: rgb(0x18, 0x4b, 0xa3),
    fill_red: rgb(0x9e, 0x16, 0x38),
    fill_mute: rgb(0x4b, 0x47, 0x64),
    border: rgb(0x92, 0x8e, 0xb0),
};

pub const HIGH_CONTRAST_LIGHT: Theme = Theme {
    ink: rgb(0xff, 0xff, 0xff),
    text: rgb(0x09, 0x08, 0x12),
    surface: rgb(0xf4, 0xf3, 0xfa),
    lifted: rgb(0xe9, 0xe7, 0xf5),
    raised: rgb(0xdc, 0xd9, 0xed),
    red: rgb(0x85, 0x0d, 0x2b),
    green: rgb(0x0e, 0x47, 0x1e),
    yellow: rgb(0x57, 0x3b, 0x00),
    blue: rgb(0x0f, 0x39, 0x82),
    mauve: rgb(0x48, 0x1c, 0x8a),
    cyan: rgb(0x06, 0x44, 0x54),
    peach: rgb(0x73, 0x2c, 0x05),
    mute: rgb(0x4b, 0x47, 0x64),
    rule: rgb(0x6b, 0x67, 0x86),
    edge: rgb(0x56, 0x52, 0x71),
    fill_accent: rgb(0x48, 0x1c, 0x8a),
    fill_blue: rgb(0x0f, 0x39, 0x82),
    fill_red: rgb(0x85, 0x0d, 0x2b),
    fill_mute: rgb(0x4b, 0x47, 0x64),
    border: rgb(0x57, 0x53, 0x70),
};

pub const THEMES: [Theme; 4] = [DARK, LIGHT, HIGH_CONTRAST_DARK, HIGH_CONTRAST_LIGHT];

pub const INK: Rgb = DARK.ink;
pub const TEXT: Rgb = DARK.text;
pub const SURFACE: Rgb = DARK.surface;
pub const LIFTED: Rgb = DARK.lifted;
pub const RAISED: Rgb = DARK.raised;
pub const RED: Rgb = DARK.red;
pub const GREEN: Rgb = DARK.green;
pub const YELLOW: Rgb = DARK.yellow;
pub const BLUE: Rgb = DARK.blue;
pub const MAUVE: Rgb = DARK.mauve;
pub const CYAN: Rgb = DARK.cyan;
pub const PEACH: Rgb = DARK.peach;
pub const MUTE: Rgb = DARK.mute;
pub const RULE: Rgb = DARK.rule;
pub const EDGE: Rgb = DARK.edge;

pub const ACCENT: Rgb = DARK.accent();

pub const ALL: [Rgb; 15] = DARK.all();

const fn apart(colours: &[Rgb]) -> bool {
    let mut first = 0;
    while first < colours.len() {
        let mut second = first + 1;
        while second < colours.len() {
            if colours[first].same(colours[second]) {
                return false;
            }
            second += 1;
        }
        first += 1;
    }
    true
}

const _: () = {
    let mut at = 0;
    while at < THEMES.len() {
        assert!(apart(&THEMES[at].all()));
        at += 1;
    }
};

#[cfg(test)]
mod tests {
    use super::*;

    const MUTE_UNDER_TEXT_MIN: f64 = 2.0;

    #[test]
    fn dark_moonlight_keeps_its_set_values() {
        assert_eq!(
            DARK.all(),
            [
                rgb(0x1c, 0x1b, 0x29),
                rgb(0xe2, 0xe0, 0xef),
                rgb(0x2d, 0x2b, 0x3d),
                rgb(0x3b, 0x38, 0x53),
                rgb(0x4c, 0x48, 0x6a),
                rgb(0xff, 0x8f, 0xa3),
                rgb(0xa8, 0xe6, 0xa3),
                rgb(0xf7, 0xd8, 0x8b),
                rgb(0x8c, 0xb4, 0xff),
                rgb(0xc6, 0xa7, 0xff),
                rgb(0x86, 0xe1, 0xfc),
                rgb(0xf8, 0xb4, 0x8c),
                rgb(0x96, 0x92, 0xb0),
                rgb(0x7b, 0x77, 0x96),
                rgb(0xa2, 0x9e, 0xbd),
            ]
        );
        assert_eq!(ACCENT, MAUVE);
        assert_eq!(ALL, DARK.all());
        assert_eq!(Theme::of(ColorScheme::Dark, Contrast::Standard), DARK);
    }

    #[test]
    fn contrast_ratio_matches_wcag_endpoints_and_symmetry() {
        let black = rgb(0x00, 0x00, 0x00);
        let white = rgb(0xff, 0xff, 0xff);
        assert!((black.contrast(white) - 21.0).abs() < 1e-12);
        assert!((white.contrast(black) - 21.0).abs() < 1e-12);
        assert!((INK.contrast(INK) - 1.0).abs() < 1e-12);
        assert!(INK.contrast(SURFACE) < 3.0);
        assert!(rgb(0x7f, 0x7b, 0x99).contrast(SURFACE) < 4.5);
    }

    #[test]
    fn each_theme_is_picked_by_its_scheme_and_contrast() {
        let picked = [
            (ColorScheme::Dark, Contrast::Standard, DARK),
            (ColorScheme::Light, Contrast::Standard, LIGHT),
            (ColorScheme::Dark, Contrast::High, HIGH_CONTRAST_DARK),
            (ColorScheme::Light, Contrast::High, HIGH_CONTRAST_LIGHT),
        ];
        for (scheme, contrast, theme) in picked {
            assert_eq!(Theme::of(scheme, contrast), theme);
            assert_eq!(theme.ink.scheme(), scheme, "{scheme:?} {contrast:?}");
        }
        assert_eq!(THEMES.len(), picked.len());
    }

    #[test]
    fn a_background_is_light_or_dark_by_its_luminance() {
        assert_eq!(rgb(0xff, 0xff, 0xff).scheme(), ColorScheme::Light);
        assert_eq!(rgb(0xfd, 0xf6, 0xe3).scheme(), ColorScheme::Light);
        assert_eq!(rgb(0x00, 0x00, 0x00).scheme(), ColorScheme::Dark);
        assert_eq!(rgb(0x28, 0x28, 0x28).scheme(), ColorScheme::Dark);
        assert_eq!(rgb(0x00, 0x2b, 0x36).scheme(), ColorScheme::Dark);
    }

    #[test]
    fn every_hue_names_its_colour_in_each_theme() {
        for theme in THEMES {
            assert_eq!(theme.hue(Hue::Red), theme.red);
            assert_eq!(theme.hue(Hue::Green), theme.green);
            assert_eq!(theme.hue(Hue::Yellow), theme.yellow);
            assert_eq!(theme.hue(Hue::Blue), theme.blue);
            assert_eq!(theme.hue(Hue::Mauve), theme.mauve);
            assert_eq!(theme.hue(Hue::Cyan), theme.cyan);
            assert_eq!(theme.hue(Hue::Peach), theme.peach);
            assert_eq!(theme.hue(Hue::Mute), theme.mute);
            assert_eq!(theme.hue(Hue::Accent), theme.mauve);
        }
    }

    fn foregrounds(theme: Theme) -> [(&'static str, Rgb); 9] {
        [
            ("TEXT", theme.text),
            ("RED", theme.red),
            ("GREEN", theme.green),
            ("YELLOW", theme.yellow),
            ("BLUE", theme.blue),
            ("MAUVE", theme.mauve),
            ("CYAN", theme.cyan),
            ("PEACH", theme.peach),
            ("MUTE", theme.mute),
        ]
    }

    fn grounds(theme: Theme) -> [(&'static str, Rgb); 4] {
        [
            ("INK", theme.ink),
            ("SURFACE", theme.surface),
            ("LIFTED", theme.lifted),
            ("RAISED", theme.raised),
        ]
    }

    fn strokes(theme: Theme) -> [(&'static str, Rgb); 2] {
        [("RULE", theme.rule), ("EDGE", theme.edge)]
    }

    #[test]
    fn every_colour_of_a_theme_is_a_ground_a_foreground_or_a_stroke_once() {
        for theme in THEMES {
            let named: Vec<Rgb> = grounds(theme)
                .into_iter()
                .chain(foregrounds(theme))
                .chain(strokes(theme))
                .map(|(_, colour)| colour)
                .collect();
            assert_eq!(named.len(), theme.all().len());
            for colour in theme.all() {
                let hits = named.iter().filter(|named| **named == colour).count();
                assert_eq!(hits, 1, "{colour:?} must appear once");
            }
        }
    }

    #[test]
    fn every_foreground_colour_keeps_readable_contrast_on_its_theme_s_grounds() {
        let standard = [("INK", 4.5), ("SURFACE", 4.5), ("LIFTED", 3.0)];
        let high = [
            ("INK", 7.0),
            ("SURFACE", 7.0),
            ("LIFTED", 7.0),
            ("RAISED", 4.5),
        ];
        let floors: [(Theme, &[(&str, f64)]); 4] = [
            (DARK, &standard),
            (LIGHT, &[("INK", 4.5), ("SURFACE", 4.5), ("LIFTED", 4.5)]),
            (HIGH_CONTRAST_DARK, &high),
            (HIGH_CONTRAST_LIGHT, &high),
        ];
        assert_eq!(floors.len(), THEMES.len());
        for (theme, floors) in floors {
            for (ground_name, floor) in floors {
                assert!(*floor >= 3.0);
                let (_, ground) = grounds(theme)
                    .into_iter()
                    .find(|(name, _)| name == ground_name)
                    .expect("each floor names a ground");
                for (foreground_name, foreground) in foregrounds(theme) {
                    let ratio = foreground.contrast(ground);
                    let required = if *ground_name == "LIFTED" && foreground_name != "MUTE" {
                        floor.max(READABLE_CONTRAST_MIN)
                    } else {
                        *floor
                    };
                    assert!(
                        ratio >= required,
                        "{foreground_name} on {ground_name} in {:?} has contrast {ratio:.2}:1, \
                         below {required}:1",
                        theme.ink
                    );
                }
            }
            for (ground_name, ground) in grounds(theme) {
                for (foreground_name, foreground) in foregrounds(theme) {
                    let safe = theme.readable_on(foreground, ground);
                    let ratio = safe.contrast(ground);
                    assert!(
                        ratio >= READABLE_CONTRAST_MIN,
                        "readable_on({foreground_name}, {ground_name}) in {:?} has contrast \
                         {ratio:.2}:1, below {READABLE_CONTRAST_MIN}:1",
                        theme.ink
                    );
                    if foreground.contrast(ground) >= READABLE_CONTRAST_MIN {
                        assert_eq!(
                            safe, foreground,
                            "readable_on should keep passing {foreground_name} on {ground_name}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn muted_text_stays_visibly_secondary_to_text_in_every_theme() {
        for theme in THEMES {
            let ratio = theme.mute.contrast(theme.text);
            assert!(
                ratio >= MUTE_UNDER_TEXT_MIN,
                "MUTE against TEXT in {:?} is {ratio:.2}:1, below {MUTE_UNDER_TEXT_MIN}:1",
                theme.ink
            );
        }
    }

    #[test]
    fn every_stroke_colour_keeps_non_text_contrast_on_its_theme_s_grounds() {
        let floors = [
            (DARK, NON_TEXT_CONTRAST_MIN),
            (LIGHT, NON_TEXT_CONTRAST_MIN),
            (HIGH_CONTRAST_DARK, READABLE_CONTRAST_MIN),
            (HIGH_CONTRAST_LIGHT, READABLE_CONTRAST_MIN),
        ];
        assert_eq!(floors.len(), THEMES.len());
        for (theme, floor) in floors {
            assert!(floor >= NON_TEXT_CONTRAST_MIN);
            for (ground_name, ground) in [("INK", theme.ink), ("SURFACE", theme.surface)] {
                let ratio = theme.rule.contrast(ground);
                assert!(
                    ratio >= floor,
                    "RULE on {ground_name} in {:?} has contrast {ratio:.2}:1, below {floor}:1",
                    theme.ink
                );
                let mute_ratio = theme.mute.contrast(ground);
                assert!(
                    ratio < mute_ratio,
                    "RULE on {ground_name} in {:?} ({ratio:.2}:1) must stay quieter than MUTE ({mute_ratio:.2}:1)",
                    theme.ink
                );
            }
            for (ground_name, ground) in [("RAISED", theme.raised), ("LIFTED", theme.lifted)] {
                let ratio = theme.edge.contrast(ground);
                assert!(
                    ratio >= floor,
                    "EDGE on {ground_name} in {:?} has contrast {ratio:.2}:1, below {floor}:1",
                    theme.ink
                );
                let text_ratio = theme.text.contrast(ground);
                assert!(
                    ratio < text_ratio,
                    "EDGE on {ground_name} in {:?} ({ratio:.2}:1) must stay quieter than TEXT ({text_ratio:.2}:1)",
                    theme.ink
                );
            }
        }
    }

    fn blend_over(foreground: Rgb, ground: Rgb, alpha: f64) -> Rgb {
        fn channel(fg: u8, bg: u8, alpha: f64) -> u8 {
            let blended = f64::from(fg) * alpha + f64::from(bg) * (1.0 - alpha);
            assert!((0.0..=255.0).contains(&blended));
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "blended channel is asserted within 0..=255"
            )]
            let rounded = blended.round() as u8;
            rounded
        }
        assert!((0.0..=1.0).contains(&alpha));
        rgb(
            channel(foreground.red, ground.red, alpha),
            channel(foreground.green, ground.green, alpha),
            channel(foreground.blue, ground.blue, alpha),
        )
    }

    #[test]
    fn solid_fills_keep_readable_contrast_against_white_in_every_theme() {
        let white = rgb(0xff, 0xff, 0xff);
        let floors = [
            ("DARK", DARK, 4.5),
            ("LIGHT", LIGHT, 4.5),
            ("HIGH_CONTRAST_DARK", HIGH_CONTRAST_DARK, 7.0),
            ("HIGH_CONTRAST_LIGHT", HIGH_CONTRAST_LIGHT, 7.0),
        ];
        assert_eq!(floors.len(), THEMES.len());
        for (theme_name, theme, floor) in floors {
            let fills = [
                ("FILL_ACCENT", theme.fill_accent),
                ("FILL_BLUE", theme.fill_blue),
                ("FILL_RED", theme.fill_red),
                ("FILL_MUTE", theme.fill_mute),
            ];
            for (fill_name, fill) in fills {
                let ratio = white.contrast(fill);
                assert!(
                    ratio >= floor,
                    "WHITE on {fill_name} in {theme_name} has contrast {ratio:.2}:1, \
                     below {floor}:1"
                );
            }
        }
    }

    #[test]
    fn alpha_composited_status_pills_keep_readable_contrast_on_ink_and_surface() {
        const PILL_ALPHA: f64 = 0.16;
        let hues = [
            Hue::Red,
            Hue::Green,
            Hue::Yellow,
            Hue::Blue,
            Hue::Mauve,
            Hue::Cyan,
            Hue::Peach,
            Hue::Mute,
            Hue::Accent,
        ];
        for theme in THEMES {
            for (ground_name, ground) in [("INK", theme.ink), ("SURFACE", theme.surface)] {
                for hue in hues {
                    let tint = theme.hue(hue);
                    let composite = blend_over(tint, ground, PILL_ALPHA);
                    let foreground = if hue == Hue::Mute { theme.text } else { tint };
                    let ratio = foreground.contrast(composite);
                    assert!(
                        ratio >= READABLE_CONTRAST_MIN,
                        "{hue:?} pill on {ground_name} in {:?} has contrast {ratio:.2}:1, \
                         below {READABLE_CONTRAST_MIN}:1",
                        theme.ink
                    );
                }
            }
        }
    }

    #[test]
    fn control_borders_keep_distinct_contrast_against_adjacent_grounds() {
        let floors = [
            ("DARK", DARK, 3.0),
            ("LIGHT", LIGHT, 3.0),
            ("HIGH_CONTRAST_DARK", HIGH_CONTRAST_DARK, 4.5),
            ("HIGH_CONTRAST_LIGHT", HIGH_CONTRAST_LIGHT, 4.5),
        ];
        assert_eq!(floors.len(), THEMES.len());
        for (theme_name, theme, floor) in floors {
            for (ground_name, ground) in [
                ("INK", theme.ink),
                ("SURFACE", theme.surface),
                ("LIFTED", theme.lifted),
            ] {
                let ratio = theme.border.contrast(ground);
                assert!(
                    ratio >= floor,
                    "BORDER on {ground_name} in {theme_name} has contrast {ratio:.2}:1, \
                     below {floor}:1"
                );
            }
        }
    }
}
