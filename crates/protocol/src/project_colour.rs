use crate::moonlight::{self, Rgb};

pub const ALL: [Rgb; 6] = [
    moonlight::BLUE,
    moonlight::YELLOW,
    moonlight::MAUVE,
    moonlight::CYAN,
    moonlight::PEACH,
    moonlight::GREEN,
];

const _: () = assert!(apart(&ALL));

const fn same(one: Rgb, other: Rgb) -> bool {
    one.red == other.red && one.green == other.green && one.blue == other.blue
}

const fn apart(hues: &[Rgb]) -> bool {
    let mut at = 0;
    while at < hues.len() {
        let mut next = at + 1;
        while next < hues.len() {
            if same(hues[at], hues[next]) {
                return false;
            }
            next += 1;
        }
        at += 1;
    }
    true
}

#[must_use]
pub fn of(project: u64) -> Rgb {
    let count = u64::try_from(ALL.len()).expect("six colours");
    let at = usize::try_from(project % count).expect("an index below six");
    ALL[at]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moonlight::{BLUE, CYAN, GREEN, MAUVE, PEACH, YELLOW};

    #[test]
    fn a_project_s_colour_turns_on_its_id_through_six() {
        let seen: Vec<Rgb> = (0..8).map(of).collect();
        assert_eq!(
            seen,
            [BLUE, YELLOW, MAUVE, CYAN, PEACH, GREEN, BLUE, YELLOW]
        );
        assert_eq!(of(u64::MAX), of(u64::MAX % 6));
    }

    #[test]
    fn hues_with_a_repeat_are_not_apart() {
        assert!(!apart(&[BLUE, YELLOW, BLUE]));
    }
}
