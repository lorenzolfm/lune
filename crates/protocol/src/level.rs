use std::fmt;

pub const PROTOCOL: u32 = 1;

pub const PROTOCOL_MIN: u32 = 1;

const _: () = assert!(PROTOCOL_MIN >= 1, "a build of no level talks to none");
const _: () = assert!(PROTOCOL_MIN <= PROTOCOL, "a build talks to its own level");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Levels {
    level: u32,
    min: u32,
}

impl Levels {
    pub const OWN: Levels = Levels {
        level: PROTOCOL,
        min: PROTOCOL_MIN,
    };

    #[must_use]
    pub fn of(level: u32, min: u32) -> Option<Levels> {
        (min <= level).then_some(Levels { level, min })
    }

    #[must_use]
    pub fn level(self) -> u32 {
        self.level
    }

    #[must_use]
    pub fn min(self) -> u32 {
        self.min
    }

    #[must_use]
    pub fn fit(self, theirs: Levels) -> Fit {
        if theirs.level < self.min {
            Fit::Incompatible(Side::Behind)
        } else if self.level < theirs.min {
            Fit::Incompatible(Side::Ahead)
        } else {
            Fit::Compatible
        }
    }
}

impl fmt::Display for Levels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "protocol {}, talks to {} and up", self.level, self.min)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Compatible,
    Incompatible(Side),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Behind,
    Ahead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaks {
    Levels(Levels),
    Unsaid,
    Unread {
        level: Option<u32>,
        min: Option<u32>,
    },
}

impl Speaks {
    #[must_use]
    pub fn said(level: Option<u32>, min: Option<u32>) -> Speaks {
        match (level, min) {
            (None, None) => Speaks::Unsaid,
            (Some(level), Some(min)) => Levels::of(level, min).map_or(
                Speaks::Unread {
                    level: Some(level),
                    min: Some(min),
                },
                Speaks::Levels,
            ),
            (level, min) => Speaks::Unread { level, min },
        }
    }

    #[must_use]
    pub fn levels(self) -> Option<Levels> {
        match self {
            Speaks::Levels(levels) => Some(levels),
            Speaks::Unsaid | Speaks::Unread { .. } => None,
        }
    }

    #[must_use]
    pub fn fit(self) -> Fit {
        self.levels()
            .map_or(Fit::Incompatible(Side::Behind), |theirs| {
                Levels::OWN.fit(theirs)
            })
    }
}

impl fmt::Display for Speaks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let said =
            |number: Option<u32>| number.map_or_else(|| "none".to_owned(), |it| it.to_string());
        match self {
            Speaks::Levels(levels) => levels.fmt(f),
            Speaks::Unsaid => f.write_str("no protocol level, as builds before levels"),
            Speaks::Unread { level, min } => write!(
                f,
                "protocol {} talking to {} and up, which is no range",
                said(*level),
                said(*min)
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels(level: u32, min: u32) -> Levels {
        Levels::of(level, min).unwrap()
    }

    #[test]
    fn two_peers_talk_when_each_one_s_level_is_one_the_other_talks_to() {
        let own = levels(5, 3);
        assert_eq!(own.fit(own), Fit::Compatible);
        assert_eq!(own.fit(levels(3, 1)), Fit::Compatible);
        assert_eq!(own.fit(levels(9, 5)), Fit::Compatible);
        assert_eq!(own.fit(levels(2, 1)), Fit::Incompatible(Side::Behind));
        assert_eq!(own.fit(levels(9, 6)), Fit::Incompatible(Side::Ahead));
        for level in 0..12 {
            for min in 0..=level {
                let theirs = levels(level, min);
                let mutual = theirs.level >= own.min && own.level >= theirs.min;
                assert_eq!(own.fit(theirs) == Fit::Compatible, mutual, "{theirs:?}");
                let back = match own.fit(theirs) {
                    Fit::Compatible => Fit::Compatible,
                    Fit::Incompatible(Side::Behind) => Fit::Incompatible(Side::Ahead),
                    Fit::Incompatible(Side::Ahead) => Fit::Incompatible(Side::Behind),
                };
                assert_eq!(
                    theirs.fit(own),
                    back,
                    "{theirs:?} sees {own:?} the other way"
                );
            }
        }
    }

    #[test]
    fn a_peer_that_says_no_range_is_behind() {
        let behind = Fit::Incompatible(Side::Behind);
        assert_eq!(Levels::of(2, 3), None);
        assert_eq!(Speaks::said(None, None), Speaks::Unsaid);
        assert_eq!(Speaks::said(None, None).fit(), behind);
        assert_eq!(Speaks::said(Some(2), Some(3)).fit(), behind);
        assert_eq!(Speaks::said(Some(PROTOCOL), None).fit(), behind);
        assert_eq!(
            Speaks::said(Some(PROTOCOL), Some(PROTOCOL_MIN)),
            Speaks::Levels(Levels::OWN)
        );
        assert_eq!(Speaks::Levels(Levels::OWN).fit(), Fit::Compatible);
    }
}
