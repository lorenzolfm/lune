use luned::Directory;
pub use luned::skills::{Name, Runs, Skill};

use crate::agents::Harness;
use crate::fuzzy::{Fuzzy, Score, TERM_BYTES_MAX, Typos};
use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::reach::{self, Luned};

const PASTE_CHARS_MAX: usize = TERM_BYTES_MAX * 4;

const _: () = assert!(PASTE_CHARS_MAX >= TERM_BYTES_MAX);

pub fn read(on: &Machine, dir: &Directory, harness: Harness) -> Result<Vec<Skill>, String> {
    Luned::on(on, reach::ANSWER).and_then(|mut luned| luned.skills(dir, harness))
}

pub fn find(
    on: &Machine,
    dir: &Directory,
    harness: Harness,
    events: &Events,
    said: impl FnOnce(Result<Vec<Skill>, String>) -> Event + Send + 'static,
) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let (on, dir) = (on.clone(), dir.clone());
    slot.run_due(events, said, move |due| {
        due.pay(read(&on, &dir, harness));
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
pub struct Search {
    dir: Directory,
    term: String,
    skills: Skills,
    found: Vec<Found>,
    selected: usize,
}

impl Search {
    pub fn new(dir: Directory) -> Self {
        let (term, found) = (String::new(), Vec::new());
        Search {
            dir,
            term,
            skills: Skills::Finding,
            found,
            selected: 0,
        }
    }

    pub fn dir(&self) -> &Directory {
        &self.dir
    }

    pub fn term(&self) -> &str {
        &self.term
    }

    pub fn skills(&self) -> &Skills {
        &self.skills
    }

    pub fn found(&self) -> impl Iterator<Item = (&Skill, &[usize])> {
        let skills = match &self.skills {
            Skills::Found(skills) => skills.as_slice(),
            Skills::Finding | Skills::Failed(_) => &[],
        };
        self.found
            .iter()
            .filter_map(|found| Some((skills.get(found.at)?, found.hits.as_slice())))
    }

    pub fn count(&self) -> usize {
        self.found.len()
    }

    pub fn selected(&self) -> Option<usize> {
        (self.selected < self.found.len()).then_some(self.selected)
    }

    pub fn chosen(&self) -> Option<&Skill> {
        self.found().nth(self.selected).map(|(skill, _)| skill)
    }

    pub fn refind(&mut self) {
        self.skills = Skills::Finding;
        self.narrow();
    }

    pub fn fill(&mut self, skills: Result<Vec<Skill>, String>) -> bool {
        if self.skills != Skills::Finding {
            return false;
        }
        self.skills = match skills {
            Ok(skills) => Skills::Found(skills),
            Err(why) => Skills::Failed(why),
        };
        self.narrow();
        true
    }

    pub fn push(&mut self, c: char) {
        assert!(self.term.len() <= TERM_BYTES_MAX);
        if c.is_control() || self.term.len().saturating_add(c.len_utf8()) > TERM_BYTES_MAX {
            return;
        }
        self.term.push(c);
        assert!(self.term.len() <= TERM_BYTES_MAX);
        self.narrow();
    }

    pub fn push_str(&mut self, text: &str) {
        assert!(self.term.len() <= TERM_BYTES_MAX);
        let before = self.term.len();
        for c in text.chars().take(PASTE_CHARS_MAX) {
            if c.is_control() {
                continue;
            }
            if self.term.len().saturating_add(c.len_utf8()) > TERM_BYTES_MAX {
                break;
            }
            self.term.push(c);
        }
        assert!(self.term.len() <= TERM_BYTES_MAX);
        if self.term.len() != before {
            self.narrow();
        }
    }

    pub fn pop(&mut self) -> bool {
        let popped = self.term.pop().is_some();
        if popped {
            self.narrow();
        }
        popped
    }

    pub fn select(&mut self, name: &Name) -> bool {
        let at = self.found().position(|(skill, _)| skill.name == *name);
        if let Some(at) = at {
            self.selected = at;
        }
        at.is_some()
    }

    pub fn move_by(&mut self, by: isize) {
        let last = self.found.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(by).min(last);
    }

    fn narrow(&mut self) {
        let Skills::Found(skills) = &self.skills else {
            self.found.clear();
            self.selected = 0;
            assert_eq!(self.found.len(), 0);
            assert_eq!(self.selected, 0);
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
        self.found = found.into_iter().map(|(_, found)| found).collect();
        self.selected = 0;
        assert!(self.found.len() <= skills.len());
        assert_eq!(self.selected, 0);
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
        search
            .found()
            .map(|(skill, _)| skill.name.as_str())
            .collect()
    }

    #[test]
    fn a_search_narrows_the_skills_to_the_best_match_first() {
        let mut search = Search::new(Directory::parse("/w/lune".to_owned()).unwrap());
        search.push('r');
        search.push('e');
        assert_eq!(search.count(), 0);
        assert!(search.chosen().is_none());
        assert!(search.fill(Ok(vec![
            skill("code-review", "Review the changes since a fixed point."),
            skill("prototype", "Build a throwaway prototype."),
            skill("re", "Exactly the term."),
            skill("tigerstyle", "Review code as TigerBeetle writes it."),
        ])));
        search.push('v');
        assert_eq!(names(&search), ["code-review", "tigerstyle"]);
        assert_eq!(
            search.chosen().map(|skill| skill.name.as_str()),
            Some("code-review")
        );
        let hits: Vec<&[usize]> = search.found().map(|(_, hits)| hits).collect();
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

        assert!(!search.fill(Ok(Vec::new())));
        assert_eq!(search.count(), 4);

        search.push_str("ti\n\tge");
        assert_eq!(search.term(), "tige");
        assert_eq!(names(&search), ["tigerstyle"]);

        search.refind();
        assert_eq!(search.term(), "tige");
        assert_eq!(search.count(), 0);
        assert_eq!(search.selected(), None);
        assert!(search.chosen().is_none());
    }

    #[test]
    fn search_bounds_typed_and_pasted_terms_to_term_bytes_max() {
        let mut search = Search::new(Directory::parse("/w/lune".to_owned()).unwrap());
        let flood = format!("{}{}", "\n".repeat(PASTE_CHARS_MAX), "ignored");
        search.push_str(&flood);
        assert_eq!(search.term(), "");

        let oversized = "a".repeat(TERM_BYTES_MAX + 32);
        search.push_str(&oversized);
        assert_eq!(search.term().len(), TERM_BYTES_MAX);
        search.push('z');
        assert_eq!(search.term().len(), TERM_BYTES_MAX);
    }
}
