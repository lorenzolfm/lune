use lune_protocol::said::Said;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget as _, Wrap};

use crate::cadence::Cadence;
use crate::machines::Machine;
use crate::moonlight;
use crate::sidebar::{ACCENT, ERROR, SpinnerFrame};

const DONE: &str = "✓";

const STOPPED: &str = "·";

const FAILED: &str = "✗";

const ASKING: &str = "asking luned";

const STEPS_MAX: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Now {
    Doing,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    said: String,
    now: Now,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Ending {
    Going,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Making {
    on: Machine,
    of: String,
    steps: Vec<Step>,
    ending: Ending,
}

impl Making {
    #[must_use]
    pub fn new(on: Machine, of: String) -> Making {
        assert!(!of.trim().is_empty(), "a making names what it makes");
        let asking = Step {
            said: ASKING.to_owned(),
            now: Now::Doing,
        };
        Making {
            on,
            of,
            steps: vec![asking],
            ending: Ending::Going,
        }
    }

    #[must_use]
    pub fn on(&self) -> &Machine {
        &self.on
    }

    #[must_use]
    pub fn of(&self) -> &str {
        &self.of
    }

    #[must_use]
    pub fn failed(&self) -> Option<&str> {
        match &self.ending {
            Ending::Going => None,
            Ending::Failed(why) => Some(why),
        }
    }

    pub fn told(&mut self, mut doing: Vec<Said>) -> bool {
        if self.failed().is_some() {
            return false;
        }
        let was = self.steps.clone();
        for step in &mut self.steps {
            step.now = match doing.iter().position(|said| said.as_str() == step.said) {
                Some(at) => {
                    let _ = doing.remove(at);
                    Now::Doing
                }
                None => Now::Done,
            };
        }
        let room = STEPS_MAX.saturating_sub(self.steps.len());
        let new = doing.into_iter().take(room).map(|said| Step {
            said: said.into(),
            now: Now::Doing,
        });
        self.steps.extend(new);
        assert!(
            self.steps.len() <= STEPS_MAX,
            "a making lists a bounded number of steps"
        );
        assert!(
            !self.steps.is_empty(),
            "a making keeps the step it began with"
        );
        self.steps != was
    }

    pub fn doing(&mut self, said: &str) {
        let said = Said::new(said.to_owned()).expect("what lune does is said in words");
        let _ = self.told(vec![said]);
    }

    pub fn fail(&mut self, why: String) {
        assert!(
            self.failed().is_none(),
            "a making fails once, and why it failed is not said over"
        );
        assert!(!why.trim().is_empty(), "a failed making says why");
        self.ending = Ending::Failed(why);
    }

    pub fn draw(&self, buffer: &mut Buffer, area: Rect, frame: SpinnerFrame) -> Cadence {
        let mut cadence = Cadence::default();
        if self.failed().is_none() {
            cadence.spin();
        }
        let lines = self.lines(frame);
        let inside = Rect {
            x: area.x.saturating_add(2).min(area.right()),
            y: area.y.saturating_add(1).min(area.bottom()),
            width: area.width.saturating_sub(4),
            height: area.height.saturating_sub(1),
        };
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inside, buffer);
        cadence
    }

    fn lines(&self, frame: SpinnerFrame) -> Vec<Line<'static>> {
        let dim = Style::new().add_modifier(Modifier::DIM);
        let bold = Style::new()
            .fg(moonlight::TEXT)
            .add_modifier(Modifier::BOLD);
        let at = match &self.on {
            Machine::Local => String::new(),
            Machine::Remote(destination) => format!(" on {destination}"),
        };
        let title = match self.ending {
            Ending::Going => format!("Making a worktree of {}{at}", self.of),
            Ending::Failed(_) => format!("No worktree of {}{at} was made", self.of),
        };
        let mut lines = vec![Line::from(Span::styled(title, bold)), Line::default()];
        if let Ending::Failed(why) = &self.ending {
            lines.push(Line::from(vec![
                Span::styled(FAILED, Style::new().fg(ERROR)),
                Span::raw(" "),
                Span::styled(why.clone(), Style::new().fg(ERROR)),
            ]));
            lines.push(Line::default());
        }
        let going = self.failed().is_none();
        for step in &self.steps {
            let (glyph, style, said) = match (step.now, going) {
                (Now::Doing, true) => (
                    frame.glyph(),
                    Style::new().fg(ACCENT),
                    Style::new().fg(moonlight::TEXT),
                ),
                (Now::Doing, false) => (STOPPED, dim, dim),
                (Now::Done, _) => (DONE, Style::new().fg(moonlight::GREEN), dim),
            };
            lines.push(Line::from(vec![
                Span::styled(glyph, style),
                Span::raw(" "),
                Span::styled(step.said.clone(), said),
            ]));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(making: &mut Making, now: &[&str]) -> bool {
        let now = now
            .iter()
            .map(|said| Said::new((*said).to_owned()).unwrap());
        making.told(now.collect())
    }

    fn shown(making: &Making) -> Vec<String> {
        let area = Rect::new(0, 0, 60, 12);
        let mut buffer = Buffer::empty(area);
        let _ = making.draw(&mut buffer, area, SpinnerFrame::REST);
        (0..area.height)
            .map(|y| {
                let line: String = (0..area.width).map(|x| buffer[(x, y)].symbol()).collect();
                line.trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn what_luned_did_is_ticked_and_what_it_does_spins_below_it() {
        let mut making = Making::new(Machine::Local, "#921".to_owned());
        assert!(told(
            &mut making,
            &["asking GitHub what #921 is", "fetching origin/main"]
        ));
        assert!(!told(
            &mut making,
            &["asking GitHub what #921 is", "fetching origin/main"]
        ));
        assert!(told(&mut making, &["fetching origin/main"]));
        making.doing("opening the worktree");
        assert_eq!(
            shown(&making)[..7],
            [
                "",
                "  Making a worktree of #921",
                "",
                "  ✓ asking luned",
                "  ✓ asking GitHub what #921 is",
                "  ✓ fetching origin/main",
                "  ⠋ opening the worktree",
            ]
        );
    }

    #[test]
    fn a_failure_stops_what_was_going_and_says_why() {
        let mut making = Making::new(Machine::Remote("far".parse().unwrap()), "#7".to_owned());
        assert!(told(&mut making, &["fetching origin/main"]));
        making.fail("git fetch: it failed".to_owned());
        assert!(!told(&mut making, &["making the worktree"]));
        assert_eq!(making.failed(), Some("git fetch: it failed"));
        assert_eq!(
            shown(&making)[..7],
            [
                "",
                "  No worktree of #7 on far was made",
                "",
                "  ✗ git fetch: it failed",
                "",
                "  ✓ asking luned",
                "  · fetching origin/main",
            ]
        );
    }

    #[test]
    fn a_luned_that_says_too_much_is_heard_only_up_to_a_bound() {
        let mut making = Making::new(Machine::Local, "#1".to_owned());
        let many = (0..100).map(|at| Said::new(format!("step {at}")).unwrap());
        let many: Vec<Said> = many.collect();
        assert!(making.told(many));
        assert_eq!(making.steps.len(), STEPS_MAX);
    }
}
