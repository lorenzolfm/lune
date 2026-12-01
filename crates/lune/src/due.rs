use std::sync::mpsc::SyncSender;

use crate::host::{self, Event};

pub const UNANSWERED: &str = "it ended with no answer";

pub struct Due<T> {
    events: SyncSender<Event>,
    event: Option<Box<Answers<T>>>,
}

type Answers<T> = dyn FnOnce(Result<T, String>) -> Event + Send;

impl<T> Due<T> {
    pub fn new(
        events: &SyncSender<Event>,
        event: impl FnOnce(Result<T, String>) -> Event + Send + 'static,
    ) -> Self {
        Due {
            events: events.clone(),
            event: Some(Box::new(event)),
        }
    }

    pub fn pay(mut self, answer: Result<T, String>) {
        self.send(answer);
    }

    pub fn unanswered_without_waiting(mut self) {
        if let Some(event) = self.event.take() {
            host::send_or_drop(&self.events, event(Err(UNANSWERED.to_owned())));
        }
    }

    fn send(&mut self, answer: Result<T, String>) {
        if let Some(event) = self.event.take() {
            assert!(
                !host::on_the_loop(),
                "lune's loop never waits on its own events to answer what is due"
            );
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
    fn a_box_hears_its_answer_once_or_that_there_was_none() {
        let (events, heard) = crate::host::events();
        let voiced = |number| move |ended| Event::Voiced { number, ended };
        Due::new(&events, voiced(7)).pay(Ok(()));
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
