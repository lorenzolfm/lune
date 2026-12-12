use std::num::NonZeroU64;
use std::path::Path;

use lune_domain::projects::Dir;
pub use luned::skills::{Name, NameRef, Runs, Skill};

use crate::agents::Harness;
use crate::fuzzy::{Fuzzy, Score, SingleLine, TERM_BYTES_MAX, Typos};
use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::reach::{self, Luned};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AskId(NonZeroU64);

impl AskId {
    #[must_use]
    pub const fn first() -> Self {
        AskId(NonZeroU64::MIN)
    }

    #[must_use]
    pub fn next(self) -> Self {
        AskId(self.0.checked_add(1).expect("skills ask ids do not wrap"))
    }

    pub fn bump(last: &mut Option<Self>) -> Self {
        let next = last.map_or_else(Self::first, Self::next);
        *last = Some(next);
        next
    }

    #[cfg(test)]
    #[must_use]
    pub fn of(n: u64) -> Option<Self> {
        NonZeroU64::new(n).map(AskId)
    }
}

impl std::fmt::Display for AskId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

pub fn read(luned: &Path, on: &Machine, dir: &Dir, harness: Harness) -> Result<Vec<Skill>, String> {
    Luned::at(luned, on, reach::ANSWER).and_then(|mut luned| luned.skills(dir, harness))
}

pub fn find(
    on: &Machine,
    dir: &Dir,
    harness: Harness,
    luned: &Path,
    events: &Events,
    said: impl FnOnce(Result<Vec<Skill>, String>) -> Event + Send + 'static,
) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let (on, dir, luned) = (on.clone(), dir.clone(), luned.to_owned());
    slot.run_due(events, said, move |due| {
        due.pay(read(&luned, &on, &dir, harness));
    });
    Ok(())
}

type Fit = (bool, bool, Score);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    at: usize,
    hits: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skills {
    Finding,
    Found(Vec<Skill>),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Matched {
    Empty,
    Selected {
        first: Found,
        rest: Vec<Found>,
        at: usize,
    },
}

impl Matched {
    fn from_vec(found: Vec<Found>) -> Self {
        let mut iter = found.into_iter();
        let Some(first) = iter.next() else {
            return Matched::Empty;
        };
        Matched::Selected {
            first,
            rest: iter.collect(),
            at: 0,
        }
    }

    fn count(&self) -> usize {
        match self {
            Matched::Empty => 0,
            Matched::Selected { rest, .. } => 1 + rest.len(),
        }
    }

    fn selected(&self) -> Option<(usize, &Found)> {
        match self {
            Matched::Empty => None,
            Matched::Selected { first, rest, at } => {
                let entry = if *at == 0 { first } else { &rest[*at - 1] };
                Some((*at, entry))
            }
        }
    }

    fn move_by(&mut self, by: isize) {
        if let Matched::Selected { rest, at, .. } = self {
            *at = at.saturating_add_signed(by).min(rest.len());
        }
    }

    fn iter(&self) -> impl Iterator<Item = &Found> {
        let (first, rest) = match self {
            Matched::Empty => (None, &[][..]),
            Matched::Selected { first, rest, .. } => (Some(first), rest.as_slice()),
        };
        first.into_iter().chain(rest.iter())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Finding {
        ask: AskId,
        agent: Harness,
    },
    Failed(String),
    Found {
        skills: Vec<Skill>,
        matched: Matched,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct MatchedList<'a> {
    skills: &'a [Skill],
    first: &'a Found,
    rest: &'a [Found],
    selected: usize,
}

impl<'a> MatchedList<'a> {
    #[must_use]
    pub fn count(&self) -> usize {
        1 + self.rest.len()
    }

    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn iter(&self) -> impl Iterator<Item = (&'a Skill, &'a [usize])> {
        std::iter::once(self.first)
            .chain(self.rest.iter())
            .map(|found| (&self.skills[found.at], found.hits.as_slice()))
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Listing<'a> {
    Finding,
    Failed(&'a str),
    Empty,
    NoMatch,
    Matched(MatchedList<'a>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Search {
    dir: Dir,
    term: SingleLine<TERM_BYTES_MAX>,
    state: State,
}

impl Search {
    #[must_use]
    pub fn new(dir: Dir, ask: AskId, agent: Harness) -> Self {
        Search {
            dir,
            term: SingleLine::new(),
            state: State::Finding { ask, agent },
        }
    }

    #[must_use]
    pub fn dir(&self) -> &Dir {
        &self.dir
    }

    #[must_use]
    pub fn term(&self) -> &str {
        self.term.as_str()
    }

    #[must_use]
    pub fn total(&self) -> usize {
        match &self.state {
            State::Found { skills, .. } => skills.len(),
            State::Finding { .. } | State::Failed(_) => 0,
        }
    }

    #[must_use]
    pub fn listing(&self) -> Listing<'_> {
        match &self.state {
            State::Finding { .. } => Listing::Finding,
            State::Failed(why) => Listing::Failed(why),
            State::Found { skills, .. } if skills.is_empty() => Listing::Empty,
            State::Found {
                matched: Matched::Empty,
                ..
            } => Listing::NoMatch,
            State::Found {
                skills,
                matched: Matched::Selected { first, rest, at },
            } => Listing::Matched(MatchedList {
                skills,
                first,
                rest,
                selected: *at,
            }),
        }
    }

    #[must_use]
    pub fn count(&self) -> usize {
        match &self.state {
            State::Found { matched, .. } => matched.count(),
            State::Finding { .. } | State::Failed(_) => 0,
        }
    }

    #[must_use]
    pub fn selected(&self) -> Option<usize> {
        match &self.state {
            State::Found { matched, .. } => matched.selected().map(|(at, _)| at),
            State::Finding { .. } | State::Failed(_) => None,
        }
    }

    #[must_use]
    pub fn chosen(&self) -> Option<&Skill> {
        match &self.state {
            State::Found { skills, matched } => {
                let (_, entry) = matched.selected()?;
                Some(&skills[entry.at])
            }
            State::Finding { .. } | State::Failed(_) => None,
        }
    }

    pub fn refind(&mut self, ask: AskId, agent: Harness) {
        self.state = State::Finding { ask, agent };
    }

    #[must_use]
    pub fn expects(&self, ask: AskId, agent: Harness) -> bool {
        matches!(
            self.state,
            State::Finding {
                ask: expected_ask,
                agent: expected_agent,
            } if expected_ask == ask && expected_agent == agent
        )
    }

    pub fn fill(&mut self, ask: AskId, agent: Harness, skills: Result<Vec<Skill>, String>) -> bool {
        let State::Finding {
            ask: expected_ask,
            agent: expected_agent,
        } = self.state
        else {
            return false;
        };
        if expected_ask != ask || expected_agent != agent {
            return false;
        }
        self.state = match skills {
            Ok(skills) => State::Found {
                skills,
                matched: Matched::Empty,
            },
            Err(why) => State::Failed(why),
        };
        self.narrow();
        true
    }

    pub fn push(&mut self, c: char) {
        if self.term.push(c) {
            self.narrow();
        }
    }

    pub fn push_str(&mut self, text: &str) {
        if self.term.push_str(text) {
            self.narrow();
        }
    }

    pub fn pop(&mut self) -> bool {
        let popped = self.term.pop();
        if popped {
            self.narrow();
        }
        popped
    }

    pub fn select(&mut self, name: &Name) -> Option<&Skill> {
        let State::Found { skills, matched } = &mut self.state else {
            return None;
        };
        let pos = matched
            .iter()
            .position(|entry| skills[entry.at].name == *name)?;
        if let Matched::Selected { at, .. } = matched {
            *at = pos;
        }
        let (_, entry) = matched.selected()?;
        Some(&skills[entry.at])
    }

    pub fn move_by(&mut self, by: isize) {
        if let State::Found { matched, .. } = &mut self.state {
            matched.move_by(by);
        }
    }

    fn narrow(&mut self) {
        let State::Found { skills, matched } = &mut self.state else {
            return;
        };
        let term = self.term.as_str();
        let mut found: Vec<(Fit, Found)> = Typos::found(|typos| {
            let fuzzy = Fuzzy::new(term, typos);
            skills
                .iter()
                .enumerate()
                .filter_map(|(at, skill)| {
                    if term.is_empty() {
                        return Some((
                            (false, false, 0),
                            Found {
                                at,
                                hits: Vec::new(),
                            },
                        ));
                    }
                    let name = skill.name.as_str();
                    if let Some((score, hits)) = fuzzy.hits(name) {
                        return Some(((name == term, true, score), Found { at, hits }));
                    }
                    let score = fuzzy.score(&skill.description)?;
                    Some((
                        (false, false, score),
                        Found {
                            at,
                            hits: Vec::new(),
                        },
                    ))
                })
                .collect()
        });
        found.sort_by(|(a, one), (b, other)| b.cmp(a).then(one.at.cmp(&other.at)));
        let found: Vec<Found> = found.into_iter().map(|(_, found)| found).collect();
        assert!(found.len() <= skills.len());
        *matched = Matched::from_vec(found);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str, description: &str) -> Skill {
        let name = Name::new(name.to_owned()).expect("a name");
        Skill {
            name,
            description: description.to_owned(),
            runs: Runs::ForAnyone,
        }
    }

    fn names(search: &Search) -> Vec<&str> {
        match search.listing() {
            Listing::Matched(matched) => matched
                .iter()
                .map(|(skill, _)| skill.name.as_str())
                .collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_search_narrows_the_skills_to_the_best_match_first() {
        let first = AskId::first();
        let mut search = Search::new(Dir::parse("/w/lune").unwrap(), first, Harness::ClaudeCode);
        search.push('r');
        search.push('e');
        assert_eq!(search.count(), 0);
        assert!(search.chosen().is_none());
        assert!(!search.fill(first, Harness::Pi, Ok(Vec::new())));
        assert!(!search.fill(first.next(), Harness::ClaudeCode, Ok(Vec::new())));
        assert!(search.fill(
            first,
            Harness::ClaudeCode,
            Ok(vec![
                skill("code-review", "Review the changes since a fixed point."),
                skill("prototype", "Build a throwaway prototype."),
                skill("re", "Exactly the term."),
                skill("tigerstyle", "Review code as TigerBeetle writes it."),
            ]),
        ));
        search.push('v');
        assert_eq!(names(&search), ["code-review", "tigerstyle"]);
        assert_eq!(
            search.chosen().map(|skill| skill.name.as_str()),
            Some("code-review")
        );
        let Listing::Matched(matched) = search.listing() else {
            panic!("matching search lists matched skills");
        };
        let hits: Vec<&[usize]> = matched.iter().map(|(_, hits)| hits).collect();
        assert_eq!(hits, [&[5, 6, 7][..], &[]]);

        assert!(search.pop());
        assert_eq!(names(&search)[0], "re");
        search.move_by(1);
        assert_eq!(search.selected(), Some(1));
        search.move_by(9);
        assert_eq!(search.selected(), Some(3));
        assert!(search.pop());
        assert!(search.pop());
        assert!(!search.pop());
        assert_eq!(
            names(&search),
            ["code-review", "prototype", "re", "tigerstyle"]
        );
        "tigrestyle".chars().for_each(|c| search.push(c));
        assert_eq!(names(&search), ["tigerstyle"]);
        "tigrestyle".chars().for_each(|_| assert!(search.pop()));

        assert!(!search.fill(first, Harness::ClaudeCode, Ok(Vec::new())));
        assert_eq!(search.count(), 4);

        search.push_str("ti\n\tge");
        assert_eq!(search.term(), "tige");
        assert_eq!(names(&search), ["tigerstyle"]);

        let second = first.next();
        search.refind(second, Harness::ClaudeCode);
        assert_eq!(search.term(), "tige");
        assert_eq!(search.count(), 0);
        assert_eq!(search.selected(), None);
        assert!(search.chosen().is_none());
        assert!(
            !search.fill(first, Harness::ClaudeCode, Ok(Vec::new())),
            "stale ask reply is ignored after refind for the same harness"
        );
        assert!(matches!(search.listing(), Listing::Finding));
        assert!(search.fill(
            second,
            Harness::ClaudeCode,
            Ok(vec![skill("tigerstyle", "TigerStyle.")]),
        ));
        assert_eq!(names(&search), ["tigerstyle"]);
    }

    #[test]
    fn search_bounds_typed_and_pasted_terms_to_term_bytes_max() {
        let mut search = Search::new(
            Dir::parse("/w/lune").unwrap(),
            AskId::first(),
            Harness::ClaudeCode,
        );
        let flood = format!(
            "{}{}",
            "\n".repeat(SingleLine::<TERM_BYTES_MAX>::PASTE_CHARS_MAX),
            "ignored"
        );
        search.push_str(&flood);
        assert_eq!(search.term(), "");

        let oversized = "a".repeat(TERM_BYTES_MAX + 32);
        search.push_str(&oversized);
        assert_eq!(search.term().len(), TERM_BYTES_MAX);
        search.push('z');
        assert_eq!(search.term().len(), TERM_BYTES_MAX);
    }
}
