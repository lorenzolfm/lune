use crate::moonlight::{Hue, THEMES, Theme};

pub const ALL: [Hue; 6] = [
    Hue::Blue,
    Hue::Yellow,
    Hue::Mauve,
    Hue::Cyan,
    Hue::Peach,
    Hue::Green,
];

const _: () = {
    let mut at = 0;
    while at < THEMES.len() {
        assert!(apart(&ALL, THEMES[at]));
        at += 1;
    }
};

const fn apart(hues: &[Hue], theme: Theme) -> bool {
    let mut at = 0;
    while at < hues.len() {
        let mut next = at + 1;
        while next < hues.len() {
            if theme.hue(hues[at]).same(theme.hue(hues[next])) {
                return false;
            }
            next += 1;
        }
        at += 1;
    }
    true
}

#[must_use]
pub fn of(project: u64) -> Hue {
    let count = u64::try_from(ALL.len()).expect("six colours");
    let at = usize::try_from(project % count).expect("an index below six");
    ALL[at]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moonlight::DARK;

    #[test]
    fn a_project_s_colour_turns_on_its_id_through_six() {
        let seen: Vec<Hue> = (0..8).map(of).collect();
        assert_eq!(
            seen,
            [
                Hue::Blue,
                Hue::Yellow,
                Hue::Mauve,
                Hue::Cyan,
                Hue::Peach,
                Hue::Green,
                Hue::Blue,
                Hue::Yellow
            ]
        );
        assert_eq!(of(u64::MAX), of(u64::MAX % 6));
    }

    #[test]
    fn hues_with_a_repeat_are_not_apart() {
        assert!(!apart(&[Hue::Blue, Hue::Yellow, Hue::Blue], DARK));
    }
}
