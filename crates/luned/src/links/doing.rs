use std::sync::{Mutex, PoisonError};

use crate::api::paste_response;

pub const DOINGS_MAX: usize = 8;

pub struct Doings {
    now: Mutex<Now>,
    tell: Option<Box<dyn Fn(paste_response::Doing) + Send + Sync>>,
}

#[derive(Default)]
struct Now {
    doing: Vec<String>,
    stopped: Vec<String>,
}

#[must_use = "a Doing dropped before it is finished tells that its step stopped"]
pub struct Doing<'a> {
    doings: &'a Doings,
    what: String,
    finished: bool,
}

impl Doings {
    #[must_use]
    pub const fn quiet() -> Doings {
        Doings {
            now: Mutex::new(Now {
                doing: Vec::new(),
                stopped: Vec::new(),
            }),
            tell: None,
        }
    }

    #[must_use]
    pub fn telling(tell: impl Fn(paste_response::Doing) + Send + Sync + 'static) -> Doings {
        Doings {
            now: Mutex::new(Now::default()),
            tell: Some(Box::new(tell)),
        }
    }

    pub fn doing(&self, what: impl Into<String>) -> Doing<'_> {
        let what = what.into();
        assert!(!what.trim().is_empty(), "what luned does is said in words");
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(
            now.doing.len() < DOINGS_MAX,
            "a paste does a bounded number of things at once: {:?}",
            now.doing
        );
        now.stopped.retain(|it| *it != what);
        now.doing.push(what.clone());
        self.tell(&now);
        Doing {
            doings: self,
            what,
            finished: false,
        }
    }

    fn tell(&self, now: &Now) {
        assert!(now.doing.len() <= DOINGS_MAX);
        assert!(now.stopped.len() <= DOINGS_MAX);
        assert!(
            now.stopped.iter().all(|it| !now.doing.contains(it)),
            "a step that goes on again is not told as stopped: {:?} {:?}",
            now.doing,
            now.stopped
        );
        if let Some(tell) = &self.tell {
            tell(paste_response::Doing {
                now: now.doing.clone(),
                stopped: now.stopped.clone(),
            });
        }
    }
}

impl Doing<'_> {
    pub fn finished(mut self) {
        self.finished = true;
    }

    pub fn ended<T, E>(self, result: Result<T, E>) -> Result<T, E> {
        if result.is_ok() {
            self.finished();
        }
        result
    }
}

impl Drop for Doing<'_> {
    fn drop(&mut self) {
        let Doing {
            doings,
            what,
            finished,
        } = self;
        let mut now = doings.now.lock().unwrap_or_else(PoisonError::into_inner);
        let at = now.doing.iter().position(|it| it == what);
        let at = at.expect("a Doing is in the list until it drops");
        let _ = now.doing.remove(at);
        if std::thread::panicking() {
            return;
        }
        let going_again = now.doing.contains(what);
        let told_stopped = now.stopped.contains(what);
        if !*finished && !going_again && !told_stopped {
            assert!(
                now.stopped.len() < DOINGS_MAX,
                "a paste stops a bounded number of things: {:?}",
                now.stopped
            );
            now.stopped.push(what.clone());
        }
        doings.tell(&now);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    type Heard = Arc<Mutex<Vec<(Vec<String>, Vec<String>)>>>;

    fn told_by() -> (Heard, Doings) {
        let told = Arc::new(Mutex::new(Vec::new()));
        let doings = {
            let told = Arc::clone(&told);
            Doings::telling(move |now| told.lock().unwrap().push((now.now, now.stopped)))
        };
        (told, doings)
    }

    fn texts(said: &[&str]) -> Vec<String> {
        said.iter().map(|it| (*it).to_owned()).collect()
    }

    #[test]
    fn each_change_tells_all_that_is_being_done_now() {
        let (told, doings) = told_by();
        let asking = doings.doing("asking GitHub what #7 is");
        let fetching = doings.doing("fetching origin");
        asking.finished();
        let again = doings.doing("fetching origin");
        fetching.finished();
        again.finished();
        let told = told.lock().unwrap().clone();
        let nothing = Vec::new;
        assert_eq!(
            told,
            [
                (texts(&["asking GitHub what #7 is"]), nothing()),
                (
                    texts(&["asking GitHub what #7 is", "fetching origin"]),
                    nothing()
                ),
                (texts(&["fetching origin"]), nothing()),
                (texts(&["fetching origin", "fetching origin"]), nothing()),
                (texts(&["fetching origin"]), nothing()),
                (nothing(), nothing()),
            ]
        );
    }

    #[test]
    fn a_step_that_ends_without_finishing_is_told_as_stopped_until_it_goes_again() {
        let (told, doings) = told_by();
        let failing: Result<(), &str> = doings.doing("fetching origin").ended(Err("no network"));
        assert!(failing.is_err());
        let again = doings.doing("fetching origin");
        let other = doings.doing("asking origin");
        drop(again);
        other.ended(Ok::<(), ()>(())).unwrap();
        let told = told.lock().unwrap().clone();
        let nothing = Vec::new;
        assert_eq!(
            told,
            [
                (texts(&["fetching origin"]), nothing()),
                (nothing(), texts(&["fetching origin"])),
                (texts(&["fetching origin"]), nothing()),
                (texts(&["fetching origin", "asking origin"]), nothing()),
                (texts(&["asking origin"]), texts(&["fetching origin"])),
                (nothing(), texts(&["fetching origin"])),
            ]
        );
    }
}
