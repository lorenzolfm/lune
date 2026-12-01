use std::collections::VecDeque;

pub(crate) const NOTICES_MAX: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mark(u64);

#[derive(Debug)]
struct Held {
    said: Mark,
    notice: String,
}

#[derive(Debug, Default)]
pub struct Notices {
    held: VecDeque<Held>,
    said: u64,
}

impl Notices {
    pub fn push(&mut self, notice: String) {
        assert!(!notice.is_empty(), "a notice says something");
        self.held.retain(|held| held.notice != notice);
        if self.held.len() == NOTICES_MAX {
            let oldest = self.held.pop_front();
            assert!(oldest.is_some(), "a full queue has an oldest notice");
        }
        self.said += 1;
        let said = Mark(self.said);
        self.held.push_back(Held { said, notice });
        assert!(
            self.held.len() <= NOTICES_MAX,
            "notices stay within their bound"
        );
        let newest = self.held.back().expect("a notice was just pushed");
        assert_eq!(
            self.held
                .iter()
                .filter(|held| held.notice == newest.notice)
                .count(),
            1,
            "a notice is held once"
        );
        assert!(
            self.held
                .iter()
                .zip(self.held.iter().skip(1))
                .all(|(older, newer)| older.said < newer.said),
            "notices are held in the order they were said"
        );
    }

    #[must_use]
    pub fn said(&self) -> Mark {
        Mark(self.said)
    }

    #[must_use]
    pub fn newest(&self) -> Option<&str> {
        self.held.back().map(|held| held.notice.as_str())
    }

    #[must_use]
    pub fn newest_since(&self, since: Mark) -> Option<&str> {
        self.held
            .back()
            .filter(|held| held.said > since)
            .map(|held| held.notice.as_str())
    }

    #[must_use]
    pub fn waiting(&self) -> usize {
        self.held.len().saturating_sub(1)
    }

    pub fn dismiss(&mut self) {
        self.held.pop_back();
    }

    #[must_use]
    pub fn forget(&mut self, notice: &str) -> bool {
        let before = self.held.len();
        self.held.retain(|held| held.notice != notice);
        let forgotten = before - self.held.len();
        assert!(forgotten <= 1, "a notice is held once");
        forgotten == 1
    }

    #[must_use]
    pub fn hint(&self, dismiss: char) -> Option<String> {
        self.newest()?;
        Some(match self.waiting() {
            0 => format!("{dismiss} dismisses"),
            waiting => format!("{dismiss} dismisses, {waiting} more"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(notices: &[&str]) -> Notices {
        let mut held = Notices::default();
        for notice in notices {
            held.push((*notice).to_owned());
        }
        held
    }

    #[test]
    fn every_notice_pushed_is_kept_and_the_newest_shows() {
        let mut notices = held(&["folds: unread", "news: unread"]);
        assert_eq!(notices.newest(), Some("news: unread"));
        assert_eq!(notices.waiting(), 1);
        notices.dismiss();
        assert_eq!(notices.newest(), Some("folds: unread"));
        assert_eq!(notices.waiting(), 0);
        notices.dismiss();
        assert_eq!(notices.newest(), None);
        notices.dismiss();
        assert_eq!(notices.newest(), None);
    }

    #[test]
    fn a_notice_said_again_moves_to_the_front_rather_than_twice() {
        let notices = held(&["a", "b", "a"]);
        assert_eq!(notices.newest(), Some("a"));
        assert_eq!(notices.waiting(), 1);
    }

    #[test]
    fn the_oldest_notice_goes_when_the_queue_is_full() {
        let said: Vec<String> = (0..=NOTICES_MAX).map(|n| n.to_string()).collect();
        let mut notices = held(&said.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(notices.waiting(), NOTICES_MAX - 1);
        while notices.waiting() > 0 {
            notices.dismiss();
        }
        assert_eq!(notices.newest(), Some("1"));
    }

    #[test]
    fn forgetting_a_notice_leaves_the_others() {
        let mut notices = held(&["a", "b", "c"]);
        assert!(notices.forget("b"));
        assert!(!notices.forget("b"));
        assert_eq!(notices.newest(), Some("c"));
        assert_eq!(notices.waiting(), 1);
    }

    #[test]
    fn only_a_notice_said_since_a_mark_is_newer_than_it() {
        let mut notices = held(&["a"]);
        let mark = notices.said();
        assert_eq!(notices.newest_since(mark), None);
        notices.push("b".to_owned());
        assert_eq!(notices.newest_since(mark), Some("b"));
        notices.dismiss();
        assert_eq!(notices.newest_since(mark), None);
        notices.push("a".to_owned());
        assert_eq!(
            notices.newest_since(mark),
            Some("a"),
            "a notice said again is new again"
        );
    }

    #[test]
    fn the_hint_counts_the_notices_behind_the_newest() {
        assert_eq!(Notices::default().hint('x'), None);
        assert_eq!(held(&["a"]).hint('x').as_deref(), Some("x dismisses"));
        assert_eq!(
            held(&["a", "b", "c"]).hint('x').as_deref(),
            Some("x dismisses, 2 more")
        );
    }
}
