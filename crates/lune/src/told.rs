use std::collections::HashMap;
use std::hash::Hash;

use lune_protocol::said::Said;

use crate::notices::Level;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Telling {
    Says(Level, Said),
    Holds,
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
    pub fn tell(&mut self, standing: impl IntoIterator<Item = (T, Telling)>) -> Vec<(Level, Said)> {
        let mut was = std::mem::take(&mut self.said);
        let mut news = Vec::new();
        for (topic, telling) in standing {
            let kept = match telling {
                Telling::Says(level, text) => {
                    let same = was.get(&topic).is_some_and(|(was_level, was_text)| {
                        (*was_level, was_text) == (level, &text)
                    });
                    if !same {
                        news.push((level, text.clone()));
                    }
                    Some((level, text))
                }
                Telling::Holds => was.remove(&topic),
            };
            if let Some(kept) = kept {
                let twice = self.said.insert(topic, kept);
                assert!(twice.is_none(), "a topic is told once a turn");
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

    fn says(level: Level, text: &str) -> Telling {
        Telling::Says(
            level,
            Said::new(text.to_owned()).expect("a test says something"),
        )
    }

    const NOTHING: [(Level, &str); 0] = [];

    fn texts(news: &[(Level, Said)]) -> Vec<(Level, &str)> {
        news.iter()
            .map(|(level, text)| (*level, text.as_str()))
            .collect()
    }

    #[test]
    fn what_arises_is_told_once_while_it_stands() {
        let mut told = Told::default();
        let first = told.tell([(1, says(Level::Error, "gone"))]);
        assert_eq!(texts(&first), [(Level::Error, "gone")]);
        assert_eq!(
            texts(&told.tell([(1, says(Level::Error, "gone"))])),
            NOTHING
        );
    }

    #[test]
    fn new_words_or_a_new_level_are_told_again() {
        let mut told = Told::default();
        let _ = told.tell([(1, says(Level::Warn, "far"))]);
        let worded = told.tell([(1, says(Level::Warn, "farther"))]);
        assert_eq!(texts(&worded), [(Level::Warn, "farther")]);
        let levelled = told.tell([(1, says(Level::Error, "farther"))]);
        assert_eq!(texts(&levelled), [(Level::Error, "farther")]);
    }

    #[test]
    fn what_ends_and_comes_back_is_told_again() {
        let mut told = Told::default();
        let _ = told.tell([
            (1, says(Level::Error, "gone")),
            (2, says(Level::Info, "here")),
        ]);
        assert_eq!(texts(&told.tell([(2, says(Level::Info, "here"))])), NOTHING);
        assert_eq!(told.holds(), 1);
        let back = told.tell([
            (1, says(Level::Error, "gone")),
            (2, says(Level::Info, "here")),
        ]);
        assert_eq!(texts(&back), [(Level::Error, "gone")]);
    }

    #[test]
    fn a_topic_that_holds_keeps_its_words_without_telling_them() {
        let mut told = Told::default();
        let _ = told.tell([(1, says(Level::Error, "unreachable"))]);
        assert_eq!(texts(&told.tell([(1, Telling::Holds)])), NOTHING);
        assert_eq!(told.holds(), 1);
        assert_eq!(
            texts(&told.tell([(1, says(Level::Error, "unreachable"))])),
            NOTHING
        );
        assert_eq!(texts(&told.tell([(2, Telling::Holds)])), NOTHING);
        assert_eq!(told.holds(), 0, "a topic never told holds nothing");
    }
}
