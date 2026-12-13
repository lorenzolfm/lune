use lune_domain::flows::FlowBadgeKind;
use lune_protocol::moonlight;

use crate::model::FlowState;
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
        ink: moonlight::INK.into(),
        text: moonlight::TEXT.into(),
        surface: moonlight::SURFACE.into(),
        lifted: moonlight::LIFTED.into(),
        raised: moonlight::RAISED.into(),
        red: moonlight::RED.into(),
        green: moonlight::GREEN.into(),
        yellow: moonlight::YELLOW.into(),
        blue: moonlight::BLUE.into(),
        mauve: moonlight::MAUVE.into(),
        cyan: moonlight::CYAN.into(),
        peach: moonlight::PEACH.into(),
        mute: moonlight::MUTE.into(),
        accent: moonlight::ACCENT.into(),
    }
}

#[uniffi::export]
#[must_use]
pub fn flow_hue(state: FlowState) -> Rgb {
    match state {
        FlowState::Queued => FlowBadgeKind::Queued.hue().into(),
        FlowState::Running => FlowBadgeKind::Running.hue().into(),
        FlowState::WaitingInteractive => FlowBadgeKind::WaitingInteractive.hue().into(),
        FlowState::ConfirmMerge => FlowBadgeKind::ConfirmMerge.hue().into(),
        FlowState::Paused {
            notice_dismissed: false,
        } => FlowBadgeKind::Paused.hue().into(),
        FlowState::Paused {
            notice_dismissed: true,
        } => moonlight::MUTE.into(),
        FlowState::Merged => FlowBadgeKind::Merged.hue().into(),
        FlowState::ReadyToMerge | FlowState::Reviewed => FlowBadgeKind::ReadyToMerge.hue().into(),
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
        assert_eq!(named, moonlight::ALL.map(Rgb::from));
        assert_eq!(accent, Rgb::from(moonlight::ACCENT));
    }
}
