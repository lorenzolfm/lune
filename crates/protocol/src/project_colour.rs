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
pub const fn of(project: u64) -> Rgb {
    ALL[(project % ALL.len() as u64) as usize]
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
}
