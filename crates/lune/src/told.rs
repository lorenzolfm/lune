use std::collections::HashMap;
use std::hash::Hash;

use lune_protocol::said::Said;

use crate::notices::Level;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    name: Option<String>,
    what: Said,
}

impl Words {
    #[must_use]
    pub fn plain(what: String) -> Option<Words> {
        Some(Words {
            name: None,
            what: Said::new(what)?,
        })
    }

    #[must_use]
    pub fn named(name: &str, what: String) -> Option<Words> {
        assert!(!name.is_empty(), "words are said of something with a name");
        Some(Words {
            name: Some(name.to_owned()),
            what: Said::new(what)?,
        })
    }

    fn whole(&self) -> Said {
        match &self.name {
            None => self.what.clone(),
            Some(name) => {
                Said::new(format!("{name} {}", self.what)).expect("named words say something")
            }
        }
    }
}

#[derive(Debug)]
pub struct Told<T> {
    said: HashMap<T, (Level, Said)>,
}

impl<T> Default for Told<T> {
    fn default() -> Self {
        Told {
            said: HashMap::new(),
        }
    }
}

impl<T: Hash + Eq> Told<T> {
    pub fn tell(
        &mut self,
        standing: impl IntoIterator<Item = (T, Level, Words)>,
        unseen: impl Fn(&T) -> bool,
    ) -> Vec<(Level, Said)> {
        let mut was = std::mem::take(&mut self.said);
        let mut news = Vec::new();
        for (topic, level, words) in standing {
            let same = was
                .remove(&topic)
                .is_some_and(|(was_level, was_what)| was_level == level && was_what == words.what);
            if !same {
                news.push((level, words.whole()));
            }
            let twice = self.said.insert(topic, (level, words.what));
            assert!(twice.is_none(), "a topic is told once a turn");
        }
        for (topic, kept) in was {
            if unseen(&topic) {
                let twice = self.said.insert(topic, kept);
                assert!(twice.is_none(), "an unseen topic did not stand this turn");
            }
        }
        assert!(
            news.len() <= self.said.len(),
            "only what still stands is told"
        );
        news
    }

    #[cfg(test)]
    fn holds(&self) -> usize {
        self.said.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(topic: u8, level: Level, text: &str) -> (u8, Level, Words) {
        let words = Words::plain(text.to_owned()).expect("a test says something");
        (topic, level, words)
    }

    const NOTHING: [(Level, &str); 0] = [];

    fn seen<T>(_: &T) -> bool {
        false
    }

    fn texts(news: &[(Level, Said)]) -> Vec<(Level, &str)> {
        news.iter()
            .map(|(level, text)| (*level, text.as_str()))
            .collect()
    }

    #[test]
    fn what_arises_is_told_once_while_it_stands() {
        let mut told = Told::default();
        let first = told.tell([says(1, Level::Error, "gone")], seen);
        assert_eq!(texts(&first), [(Level::Error, "gone")]);
        assert_eq!(
            texts(&told.tell([says(1, Level::Error, "gone")], seen)),
            NOTHING
        );
    }

    #[test]
    fn new_words_or_a_new_level_are_told_again() {
        let mut told = Told::default();
        let _ = told.tell([says(1, Level::Warn, "far")], seen);
        let worded = told.tell([says(1, Level::Warn, "farther")], seen);
        assert_eq!(texts(&worded), [(Level::Warn, "farther")]);
        let levelled = told.tell([says(1, Level::Error, "farther")], seen);
        assert_eq!(texts(&levelled), [(Level::Error, "farther")]);
    }

    #[test]
    fn a_new_name_tells_nothing_again_and_leads_the_next_news() {
        let mut told = Told::default();
        let named = |name: &str, what: &str| {
            let words = Words::named(name, what.to_owned()).expect("a test says something");
            (1, Level::Warn, words)
        };
        let first = told.tell([named("issue-7", "paused")], seen);
        assert_eq!(texts(&first), [(Level::Warn, "issue-7 paused")]);
        assert_eq!(
            texts(&told.tell([named("Cache proofs", "paused")], seen)),
            NOTHING
        );
        let next = told.tell([named("Cache proofs", "held")], seen);
        assert_eq!(texts(&next), [(Level::Warn, "Cache proofs held")]);
        assert_eq!(Words::named("issue-7", String::new()), None);
    }

    #[test]
    fn what_ends_and_comes_back_is_told_again() {
        let mut told = Told::default();
        let both = [says(1, Level::Error, "gone"), says(2, Level::Info, "here")];
        let _ = told.tell(both.clone(), seen);
        assert_eq!(
            texts(&told.tell([says(2, Level::Info, "here")], seen)),
            NOTHING
        );
        assert_eq!(told.holds(), 1);
        let back = told.tell(both, seen);
        assert_eq!(texts(&back), [(Level::Error, "gone")]);
    }

    #[test]
    fn an_unseen_topic_keeps_its_words_without_telling_them() {
        let mut told = Told::default();
        let _ = told.tell([says(1, Level::Error, "unreachable")], seen);
        let unseen = |topic: &u8| *topic == 1;
        assert_eq!(texts(&told.tell([], unseen)), NOTHING);
        assert_eq!(told.holds(), 1);
        assert_eq!(
            texts(&told.tell([says(1, Level::Error, "unreachable")], seen)),
            NOTHING
        );
        let _ = told.tell([], seen);
        assert_eq!(told.holds(), 0, "a seen topic that no longer stands goes");
        assert_eq!(texts(&told.tell([], |_: &u8| true)), NOTHING);
        assert_eq!(told.holds(), 0, "a topic never told holds nothing");
    }
}
