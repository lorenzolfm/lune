use std::borrow::Cow;

use crate::v1::Terminal;
use crate::v1::terminal::{Ended, Found, Running, State};

impl Terminal {
    pub fn said_state(&self) -> Result<Option<Cow<'_, State>>, &'static str> {
        match &self.state {
            Some(state) => Ok(Some(Cow::Borrowed(state))),
            None => Ok(self.legacy_state()?.map(Cow::Owned)),
        }
    }

    #[expect(
        deprecated,
        reason = "only state leaves here, whatever fields a peer said it in"
    )]
    pub fn canonicalize(&mut self) -> Result<(), &'static str> {
        let state = match self.state.take() {
            Some(state) => Ok(Some(state)),
            None => self.legacy_state(),
        };
        self.found = None;
        self.command = None;
        self.titled = None;
        self.shell = None;
        self.held = false;
        self.state = state?;
        Ok(())
    }

    #[expect(
        deprecated,
        reason = "a luned from before Terminal.state says a terminal in these fields alone"
    )]
    fn legacy_state(&self) -> Result<Option<State>, &'static str> {
        let runs = self.command.is_some() || self.shell.is_some();
        let live = runs || self.held || self.titled.is_some();
        match self.found {
            Some(Found::Key(_)) if self.held && runs => {
                Err("an ended terminal carries a command or shell")
            }
            Some(Found::Key(key)) if self.held => Ok(Some(State::Ended(Ended {
                key: Some(key),
                titled: self.titled.clone(),
            }))),
            Some(Found::Key(key)) => Ok(Some(State::Running(Running {
                key: Some(key),
                command: self.command.clone(),
                titled: self.titled.clone(),
                shell: self.shell.clone(),
            }))),
            Some(Found::Lost(())) if live => Err("a lost terminal carries live fields"),
            Some(Found::Lost(())) => Ok(Some(State::StateLost(()))),
            Some(Found::Looking(())) if live => Err("a looking terminal carries live fields"),
            Some(Found::Looking(())) => Ok(Some(State::StateLooking(()))),
            None => Ok(None),
        }
    }
}
