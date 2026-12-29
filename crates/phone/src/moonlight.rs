use lune_domain::flows::FlowBadgeKind;
use lune_protocol::moonlight::{ColorScheme, Contrast, Hue, Theme};

use crate::model::FlowState;
use crate::terminal::Rgb;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum MoonlightScheme {
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum MoonlightContrast {
    Standard,
    Increased,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum MoonlightHue {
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

impl From<Hue> for MoonlightHue {
    fn from(hue: Hue) -> MoonlightHue {
        match hue {
            Hue::Red => MoonlightHue::Red,
            Hue::Green => MoonlightHue::Green,
            Hue::Yellow => MoonlightHue::Yellow,
            Hue::Blue => MoonlightHue::Blue,
            Hue::Mauve => MoonlightHue::Mauve,
            Hue::Cyan => MoonlightHue::Cyan,
            Hue::Peach => MoonlightHue::Peach,
            Hue::Mute => MoonlightHue::Mute,
            Hue::Accent => MoonlightHue::Accent,
        }
    }
}

const fn scheme_of(scheme: MoonlightScheme) -> ColorScheme {
    match scheme {
        MoonlightScheme::Dark => ColorScheme::Dark,
        MoonlightScheme::Light => ColorScheme::Light,
    }
}

const fn contrast_of(contrast: MoonlightContrast) -> Contrast {
    match contrast {
        MoonlightContrast::Standard => Contrast::Standard,
        MoonlightContrast::Increased => Contrast::High,
    }
}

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
    pub rule: Rgb,
    pub edge: Rgb,
    pub accent: Rgb,
    pub fill_accent: Rgb,
    pub fill_blue: Rgb,
    pub fill_red: Rgb,
    pub fill_mute: Rgb,
    pub border: Rgb,
}

impl From<Theme> for Moonlight {
    fn from(theme: Theme) -> Moonlight {
        Moonlight {
            ink: theme.ink.into(),
            text: theme.text.into(),
            surface: theme.surface.into(),
            lifted: theme.lifted.into(),
            raised: theme.raised.into(),
            red: theme.red.into(),
            green: theme.green.into(),
            yellow: theme.yellow.into(),
            blue: theme.blue.into(),
            mauve: theme.mauve.into(),
            cyan: theme.cyan.into(),
            peach: theme.peach.into(),
            mute: theme.mute.into(),
            rule: theme.rule.into(),
            edge: theme.edge.into(),
            accent: theme.accent().into(),
            fill_accent: theme.fill_accent.into(),
            fill_blue: theme.fill_blue.into(),
            fill_red: theme.fill_red.into(),
            fill_mute: theme.fill_mute.into(),
            border: theme.border.into(),
        }
    }
}

#[uniffi::export]
#[must_use]
pub fn moonlight(scheme: MoonlightScheme, contrast: MoonlightContrast) -> Moonlight {
    Theme::of(scheme_of(scheme), contrast_of(contrast)).into()
}

#[uniffi::export]
#[must_use]
pub fn flow_hue(state: FlowState) -> MoonlightHue {
    let hue = match state {
        FlowState::Queued => FlowBadgeKind::Queued.hue(),
        FlowState::Running | FlowState::Landing => FlowBadgeKind::Running.hue(),
        FlowState::WaitingInteractive => FlowBadgeKind::WaitingInteractive.hue(),
        FlowState::Held {
            notice_dismissed: false,
        } => FlowBadgeKind::Held.hue(),
        FlowState::ConfirmMerge => FlowBadgeKind::ConfirmMerge.hue(),
        FlowState::Paused {
            notice_dismissed: false,
        } => FlowBadgeKind::Paused.hue(),
        FlowState::Held {
            notice_dismissed: true,
        }
        | FlowState::Paused {
            notice_dismissed: true,
        }
        | FlowState::WaitingForGithub
        | FlowState::WaitingForAgentQuota => Hue::Mute,
        FlowState::Merged => FlowBadgeKind::Merged.hue(),
        FlowState::ReadyToMerge => FlowBadgeKind::PrOpen.hue(),
        FlowState::Reviewed => FlowBadgeKind::Reviewed.hue(),
    };
    hue.into()
}

#[cfg(test)]
mod tests {
    use lune_protocol::moonlight;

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
            rule,
            edge,
            accent,
            fill_accent,
            fill_blue,
            fill_red,
            fill_mute,
            border,
        } = moonlight(MoonlightScheme::Dark, MoonlightContrast::Standard);
        let named = [
            ink, text, surface, lifted, raised, red, green, yellow, blue, mauve, cyan, peach, mute,
            rule, edge,
        ];
        assert_eq!(named, moonlight::ALL.map(Rgb::from));
        assert_eq!(accent, Rgb::from(moonlight::ACCENT));
        assert_eq!(fill_accent, Rgb::from(moonlight::DARK.fill_accent));
        assert_eq!(fill_blue, Rgb::from(moonlight::DARK.fill_blue));
        assert_eq!(fill_red, Rgb::from(moonlight::DARK.fill_red));
        assert_eq!(fill_mute, Rgb::from(moonlight::DARK.fill_mute));
        assert_eq!(border, Rgb::from(moonlight::DARK.border));
    }

    #[test]
    fn the_phone_asks_for_each_theme_by_appearance_and_contrast() {
        let asked = [
            (
                MoonlightScheme::Dark,
                MoonlightContrast::Standard,
                moonlight::DARK,
            ),
            (
                MoonlightScheme::Light,
                MoonlightContrast::Standard,
                moonlight::LIGHT,
            ),
            (
                MoonlightScheme::Dark,
                MoonlightContrast::Increased,
                moonlight::HIGH_CONTRAST_DARK,
            ),
            (
                MoonlightScheme::Light,
                MoonlightContrast::Increased,
                moonlight::HIGH_CONTRAST_LIGHT,
            ),
        ];
        for (scheme, contrast, theme) in asked {
            assert_eq!(moonlight(scheme, contrast), Moonlight::from(theme));
            assert_eq!(moonlight(scheme, contrast).accent, Rgb::from(theme.mauve));
        }
    }

    #[test]
    fn a_flow_wears_the_hue_of_its_badge() {
        assert_eq!(flow_hue(FlowState::Running), MoonlightHue::Cyan);
        assert_eq!(
            flow_hue(FlowState::WaitingInteractive),
            MoonlightHue::Accent
        );
        assert_eq!(
            flow_hue(FlowState::Paused {
                notice_dismissed: true
            }),
            MoonlightHue::Mute
        );
        assert_eq!(flow_hue(FlowState::WaitingForGithub), MoonlightHue::Mute);
        assert_eq!(
            flow_hue(FlowState::WaitingForAgentQuota),
            MoonlightHue::Mute
        );
        assert_eq!(flow_hue(FlowState::Landing), MoonlightHue::Cyan);
        assert_eq!(flow_hue(FlowState::Reviewed), MoonlightHue::Green);
        assert_eq!(
            flow_hue(FlowState::Held {
                notice_dismissed: false
            }),
            MoonlightHue::Green
        );
        assert_eq!(
            flow_hue(FlowState::Held {
                notice_dismissed: true
            }),
            MoonlightHue::Mute
        );
    }
}
