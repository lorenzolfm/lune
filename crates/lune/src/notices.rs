use std::collections::VecDeque;

pub const NOTICES_MAX: usize = 8;

#[derive(Debug, Default)]
pub struct Notices {
    held: VecDeque<String>,
}

impl Notices {
    pub fn push(&mut self, notice: String) {
        self.held.retain(|held| *held != notice);
        if self.held.len() == NOTICES_MAX {
            let _oldest = self.held.pop_front();
        }
        self.held.push_back(notice);
        assert!(
            self.held.len() <= NOTICES_MAX,
            "notices stay within their bound"
        );
    }

    #[must_use]
    pub fn newest(&self) -> Option<&str> {
        self.held.back().map(String::as_str)
    }

    #[must_use]
    pub fn more(&self) -> usize {
        self.held.len().saturating_sub(1)
    }

    #[must_use]
    pub fn dismiss(&mut self) -> bool {
        self.held.pop_back().is_some()
    }

    #[must_use]
    pub fn forget(&mut self, notice: &str) -> bool {
        let before = self.held.len();
        self.held.retain(|held| held != notice);
        self.held.len() < before
    }

    #[must_use]
    pub fn hint(&self, dismiss: char) -> Option<String> {
        self.newest()?;
        Some(match self.more() {
            0 => format!("{dismiss} dismisses"),
            more => format!("{dismiss} dismisses, {more} more"),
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
        assert_eq!(notices.more(), 1);
        assert!(notices.dismiss());
        assert_eq!(notices.newest(), Some("folds: unread"));
        assert_eq!(notices.more(), 0);
        assert!(notices.dismiss());
        assert_eq!(notices.newest(), None);
        assert!(!notices.dismiss());
    }

    #[test]
    fn a_notice_said_again_moves_to_the_front_rather_than_twice() {
        let notices = held(&["a", "b", "a"]);
        assert_eq!(notices.newest(), Some("a"));
        assert_eq!(notices.more(), 1);
    }

    #[test]
    fn the_oldest_notice_goes_when_the_queue_is_full() {
        let said: Vec<String> = (0..=NOTICES_MAX).map(|n| n.to_string()).collect();
        let mut notices = held(&said.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(notices.more(), NOTICES_MAX - 1);
        while notices.more() > 0 {
            assert!(notices.dismiss());
        }
        assert_eq!(notices.newest(), Some("1"));
    }

    #[test]
    fn forgetting_a_notice_leaves_the_others() {
        let mut notices = held(&["a", "b", "c"]);
        assert!(notices.forget("b"));
        assert!(!notices.forget("b"));
        assert_eq!(notices.newest(), Some("c"));
        assert_eq!(notices.more(), 1);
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
