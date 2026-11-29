use lune_protocol::moonlight as palette;

use crate::terminal::Rgb;

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Moonlight {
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
    pub accent: Rgb,
}

#[uniffi::export]
#[must_use]
pub fn moonlight() -> Moonlight {
    Moonlight {
        ink: palette::INK.into(),
        text: palette::TEXT.into(),
        surface: palette::SURFACE.into(),
        lifted: palette::LIFTED.into(),
        raised: palette::RAISED.into(),
        red: palette::RED.into(),
        green: palette::GREEN.into(),
        yellow: palette::YELLOW.into(),
        blue: palette::BLUE.into(),
        mauve: palette::MAUVE.into(),
        cyan: palette::CYAN.into(),
        peach: palette::PEACH.into(),
        mute: palette::MUTE.into(),
        accent: palette::ACCENT.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phone_names_each_colour_lune_paints_with() {
        let Moonlight {
            ink,
            text,
            surface,
            lifted,
            raised,
            red,
            green,
            yellow,
            blue,
            mauve,
            cyan,
            peach,
            mute,
            accent,
        } = moonlight();
        let named = [
            ink, text, surface, lifted, raised, red, green, yellow, blue, mauve, cyan, peach, mute,
        ];
        assert_eq!(named, palette::ALL.map(Rgb::from));
        assert_eq!(accent, mauve);
    }
}
