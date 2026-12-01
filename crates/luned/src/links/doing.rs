use std::sync::{Mutex, PoisonError};

pub const DOINGS_MAX: usize = 8;

pub struct Doings {
    now: Mutex<Vec<String>>,
    tell: Option<Box<dyn Fn(Vec<String>) + Send + Sync>>,
}

#[must_use = "what is being done is done once its Doing drops"]
pub struct Doing<'a> {
    doings: &'a Doings,
    what: String,
}

impl Doings {
    #[must_use]
    pub const fn quiet() -> Doings {
        Doings {
            now: Mutex::new(Vec::new()),
            tell: None,
        }
    }

    #[must_use]
    pub fn telling(tell: impl Fn(Vec<String>) + Send + Sync + 'static) -> Doings {
        Doings {
            now: Mutex::new(Vec::new()),
            tell: Some(Box::new(tell)),
        }
    }

    pub fn doing(&self, what: impl Into<String>) -> Doing<'_> {
        let what = what.into();
        assert!(!what.trim().is_empty(), "what luned does is said in words");
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(
            now.len() < DOINGS_MAX,
            "a paste does a bounded number of things at once: {now:?}"
        );
        now.push(what.clone());
        self.tell(&now);
        Doing { doings: self, what }
    }

    fn tell(&self, now: &[String]) {
        if let Some(tell) = &self.tell {
            tell(now.to_vec());
        }
    }
}

impl Drop for Doing<'_> {
    fn drop(&mut self) {
        let Doing { doings, what } = self;
        let mut now = doings.now.lock().unwrap_or_else(PoisonError::into_inner);
        let at = now.iter().position(|it| it == what);
        let at = at.expect("a Doing is in the list until it drops");
        now.remove(at);
        doings.tell(&now);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn each_change_tells_all_that_is_being_done_now() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let doings = {
            let told = Arc::clone(&told);
            Doings::telling(move |now| told.lock().unwrap().push(now))
        };
        let asking = doings.doing("asking GitHub what #7 is");
        let fetching = doings.doing("fetching origin");
        drop(asking);
        let again = doings.doing("fetching origin");
        drop(fetching);
        drop(again);
        let told = told.lock().unwrap().clone();
        let fetching = || "fetching origin".to_owned();
        assert_eq!(
            told,
            [
                vec!["asking GitHub what #7 is".to_owned()],
                vec!["asking GitHub what #7 is".to_owned(), fetching()],
                vec![fetching()],
                vec![fetching(), fetching()],
                vec![fetching()],
                vec![],
            ]
        );
    }
}
