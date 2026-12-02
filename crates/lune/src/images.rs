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
    pub fn send(&mut self, on: Destination, key: KeyEvent, events: &Events) {
        if self.0 || key.kind != KeyEventKind::Press {
            return;
        }
        let events = events.to_loop();
        let slot = match jobs::try_slot() {
            Ok(slot) => slot,
            Err(busy) => {
                let _ = events.send(Event::Image(Went::Failed(busy.to_string())));
                return;
            }
        };
        self.0 = true;
        slot.run(move || {
            let went = went(on, key, &events);
            let _ = events.send(Event::Image(went));
        });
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
