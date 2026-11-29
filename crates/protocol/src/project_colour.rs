use crate::moonlight::{self, Rgb};

pub const ALL: [Rgb; 6] = [
    moonlight::BLUE,
    moonlight::YELLOW,
    moonlight::MAUVE,
    moonlight::CYAN,
    moonlight::PEACH,
    moonlight::GREEN,
];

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
    fn no_two_projects_in_a_row_of_six_share_a_colour() {
        let distinct: std::collections::HashSet<Rgb> = ALL.into_iter().collect();
        assert_eq!(distinct.len(), ALL.len());
    }
}
