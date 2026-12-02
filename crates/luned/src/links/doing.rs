use std::sync::{Mutex, PoisonError};

use crate::api::paste_response;

pub const DOINGS_MAX: usize = 8;

pub const STEP_BYTES_MAX: usize = 1024;

const UNTOLD: &str = "doing a step whose name is too long to tell";

const _: () = assert!(UNTOLD.len() <= STEP_BYTES_MAX);

pub struct Doings {
    steps: Mutex<Steps>,
    tell: Option<Box<dyn Fn(paste_response::Doing) + Send + Sync>>,
}

#[derive(Default)]
struct Steps {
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
            steps: Mutex::new(Steps {
                doing: Vec::new(),
                stopped: Vec::new(),
            }),
            tell: None,
        }
    }

    #[must_use]
    pub fn telling(tell: impl Fn(paste_response::Doing) + Send + Sync + 'static) -> Doings {
        Doings {
            steps: Mutex::new(Steps::default()),
            tell: Some(Box::new(tell)),
        }
    }

    pub fn doing(&self, what: impl Into<String>) -> Doing<'_> {
        let what = what.into();
        assert!(!what.trim().is_empty(), "what luned does is said in words");
        let what = if what.len() <= STEP_BYTES_MAX {
            what
        } else {
            UNTOLD.to_owned()
        };
        let mut steps = self.steps.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(
            steps.doing.len() < DOINGS_MAX,
            "a paste does a bounded number of things at once: {:?}",
            steps.doing
        );
        steps.stopped.retain(|it| *it != what);
        steps.doing.push(what.clone());
        self.tell(&steps);
        Doing {
            doings: self,
            what,
            finished: false,
        }
    }

    fn tell(&self, steps: &Steps) {
        assert!(steps.doing.len() <= DOINGS_MAX);
        assert!(steps.stopped.len() <= DOINGS_MAX);
        let long = |it: &String| it.len() > STEP_BYTES_MAX;
        assert!(
            !steps.doing.iter().chain(&steps.stopped).any(long),
            "a step is told in at most {STEP_BYTES_MAX} bytes"
        );
        assert!(
            steps.stopped.iter().all(|it| !steps.doing.contains(it)),
            "a step that goes on again is not told as stopped: {:?} {:?}",
            steps.doing,
            steps.stopped
        );
        if let Some(tell) = &self.tell {
            tell(paste_response::Doing {
                now: steps.doing.clone(),
                stopped: steps.stopped.clone(),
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
        let mut steps = doings.steps.lock().unwrap_or_else(PoisonError::into_inner);
        let at = steps.doing.iter().position(|it| it == what);
        let at = at.expect("a Doing is in the list until it drops");
        let _ = steps.doing.remove(at);
        if std::thread::panicking() {
            return;
        }
        assert!(
            !steps.stopped.contains(what),
            "a step going on is not told as stopped: {what}"
        );
        let going_again = steps.doing.contains(what);
        let stopped_now = !(*finished || going_again);
        if stopped_now {
            assert!(
                steps.stopped.len() < DOINGS_MAX,
                "a paste stops a bounded number of things: {:?}",
                steps.stopped
            );
            steps.stopped.push(what.clone());
        }
        doings.tell(&steps);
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
    fn a_step_too_long_to_tell_is_told_without_its_name() {
        let (told, doings) = told_by();
        let long = "x".repeat(STEP_BYTES_MAX + 1);
        doings.doing(long.as_str()).finished();
        doings.doing("x".repeat(STEP_BYTES_MAX)).finished();
        let told = told.lock().unwrap().clone();
        assert_eq!(told[0], (texts(&[UNTOLD]), Vec::new()));
        assert_eq!(told[2].0[0].len(), STEP_BYTES_MAX);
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
