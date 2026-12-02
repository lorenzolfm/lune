use crate::host::{Event, Events, ToLoop};

pub const UNANSWERED: &str = "it ended with no answer";

pub struct Due<T> {
    events: ToLoop,
    event: Option<Box<Answers<T>>>,
}

type Answers<T> = dyn FnOnce(Result<T, String>) -> Event + Send;

impl<T> Due<T> {
    pub fn new(
        events: &Events,
        event: impl FnOnce(Result<T, String>) -> Event + Send + 'static,
    ) -> Self {
        Due {
            events: events.to_loop(),
            event: Some(Box::new(event)),
        }
    }

    pub fn on_worker(
        events: ToLoop,
        event: impl FnOnce(Result<T, String>) -> Event + Send + 'static,
    ) -> Self {
        ToLoop::assert_off_loop();
        Due {
            events,
            event: Some(Box::new(event)),
        }
    }

    pub fn pay(mut self, answer: Result<T, String>) {
        self.send(answer);
    }

    pub fn forgone(mut self) {
        self.event = None;
    }

    fn send(&mut self, answer: Result<T, String>) {
        if let Some(event) = self.event.take() {
            let _ = self.events.send(event(answer));
        }
    }
}

impl<T> Drop for Due<T> {
    fn drop(&mut self) {
        self.send(Err(UNANSWERED.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn a_box_hears_its_answer_once_or_that_there_was_none_unless_it_was_forgone() {
        let (events, heard) = crate::host::events();
        let voiced = |number| move |ended| Event::Voiced { number, ended };
        Due::new(&events, voiced(7)).pay(Ok(()));
        Due::<()>::new(&events, voiced(9)).forgone();
        let due = Due::<()>::new(&events, voiced(8));
        let panicked = thread::spawn(move || {
            let _due = due;
            panic!("a thread that panics");
        });
        assert!(panicked.join().is_err());
        let heard: Vec<Event> = heard.try_iter().collect();
        assert_eq!(heard.len(), 2);
        assert!(matches!(
            heard[0],
            Event::Voiced {
                number: 7,
                ended: Ok(())
            }
        ));
        let Event::Voiced {
            number: 8,
            ended: Err(why),
        } = &heard[1]
        else {
            panic!("the box waiting on the thread that panicked hears");
        };
        assert_eq!(why, UNANSWERED);
    }
}
