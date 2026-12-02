use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use luned::Destination;

use crate::clipboard;
use crate::host::{Event, Events, ToLoop};
use crate::jobs;
use crate::machines::Machine;
use crate::reach::{self, Luned};

pub const KEY: (KeyCode, KeyModifiers) = (KeyCode::Char('v'), KeyModifiers::CONTROL);

#[derive(Debug)]
pub enum Went {
    NoImage { key: KeyEvent, on: Destination },
    Kept { on: Destination, path: String },
    Failed(String),
}

#[derive(Default)]
pub struct Going(bool);

impl Going {
    pub fn send(
        &mut self,
        on: Destination,
        key: KeyEvent,
        events: &Events,
    ) -> Result<(), jobs::Busy> {
        if self.0 || key.kind != KeyEventKind::Press {
            return Ok(());
        }
        let slot = jobs::try_slot()?;
        assert!(!self.0, "only one image paste runs at a time");
        self.0 = true;
        let to_loop = events.to_loop();
        slot.run_due(
            events,
            |went: Result<Went, String>| Event::Image(went.unwrap_or_else(Went::Failed)),
            move |due| {
                let went = went(on, key, &to_loop);
                due.pay(Ok(went));
            },
        );
        Ok(())
    }

    pub fn heard(&mut self) {
        self.0 = false;
    }
}

fn went(on: Destination, key: KeyEvent, events: &ToLoop) -> Went {
    let png = match clipboard::image() {
        Ok(Some(png)) => png,
        Ok(None) => return Went::NoImage { key, on },
        Err(why) => return Went::Failed(why),
    };
    let slow = || {
        let _ = events.send(Event::ImageSlow(on.clone()));
    };
    let luned = Luned::on(&Machine::Remote(on.clone()), reach::ANSWER);
    let kept = luned.and_then(|mut luned| luned.keep_image(png, slow));
    match kept {
        Ok(path) => Went::Kept { on, path },
        Err(why) => Went::Failed(why),
    }
}
