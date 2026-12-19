use lune_domain::projects::ProjectId;
use lune_protocol::said::Said;
use luned::links::{DOINGS_MAX, Progress};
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

const _: () = assert!(STEPS_MAX > 2 * DOINGS_MAX);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Doing,
    Done,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    said: Said,
    stage: Stage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Making {
    on: Machine,
    project: Option<ProjectId>,
    of: String,
    steps: Vec<Step>,
    opening: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unmade {
    making: Making,
    why: String,
}

#[derive(Clone, Copy, Debug)]
pub enum Shown<'a> {
    Going(&'a Making),
    Unmade(&'a Unmade),
}

impl Making {
    #[must_use]
    pub fn new(on: Machine, project: Option<ProjectId>, of: String) -> Making {
        assert!(!of.trim().is_empty(), "a making names what it makes");
        let asking = Step {
            said: Said::new(ASKING.to_owned()).expect("asking luned is said in words"),
            stage: Stage::Doing,
        };
        Making {
            on,
            project,
            of,
            steps: vec![asking],
            opening: false,
        }
    }

    #[must_use]
    pub fn on(&self) -> &Machine {
        &self.on
    }

    #[must_use]
    pub fn project(&self) -> Option<ProjectId> {
        self.project
    }

    #[must_use]
    pub fn of(&self) -> &str {
        &self.of
    }

    pub fn told(&mut self, told: Progress) -> bool {
        let (mut doing, mut stopped) = told.parts();
        assert!(
            doing.len() <= DOINGS_MAX,
            "luned does a bounded number at once"
        );
        assert!(stopped.len() <= DOINGS_MAX, "luned stops a bounded number");
        let was = self.steps.clone();
        for step in &mut self.steps {
            let told_stopped = stopped.iter().position(|it| *it == step.said);
            let told_stopped = told_stopped.map(|at| stopped.remove(at)).is_some();
            step.stage = if let Some(at) = doing.iter().position(|it| *it == step.said) {
                let _ = doing.remove(at);
                Stage::Doing
            } else if told_stopped || step.stage == Stage::Stopped {
                Stage::Stopped
            } else {
                Stage::Done
            };
        }
        let doing = doing.into_iter().map(|said| Step {
            said,
            stage: Stage::Doing,
        });
        let stopped = stopped.into_iter().map(|said| Step {
            said,
            stage: Stage::Stopped,
        });
        for step in stopped.chain(doing) {
            if self.steps.len() == STEPS_MAX {
                self.forget_oldest_ended();
            }
            self.steps.push(step);
        }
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

    fn forget_oldest_ended(&mut self) {
        let doing = self.steps.iter().filter(|it| it.stage == Stage::Doing);
        assert!(
            doing.count() <= DOINGS_MAX,
            "a making does no more at once than luned tells"
        );
        let ended = |stage: Stage| self.steps.iter().position(|it| it.stage == stage);
        let oldest = ended(Stage::Done).or_else(|| ended(Stage::Stopped));
        let oldest = oldest.expect("a full making holds a step that ended");
        let _forgotten = self.steps.remove(oldest);
    }

    pub fn opens(&mut self, said: &str) {
        assert!(!self.opening, "a making opens its worktree once");
        let said = Said::new(said.to_owned()).expect("what lune does is said in words");
        let _changed = self.told(Progress::doing(said));
        self.opening = true;
    }

    #[must_use]
    pub fn fail(self, why: String) -> Unmade {
        assert!(!why.trim().is_empty(), "a failed making says why");
        Unmade { making: self, why }
    }

    pub fn draw(&self, buffer: &mut Buffer, area: Rect, frame: SpinnerFrame) -> Cadence {
        let mut cadence = Cadence::default();
        cadence.spin();
        drawn(self.lines(frame, None), buffer, area);
        cadence
    }

    fn lines(&self, frame: SpinnerFrame, failed: Option<&str>) -> Vec<Line<'static>> {
        let dim = Style::new().add_modifier(Modifier::DIM);
        let bold = Style::new()
            .fg(moonlight::TEXT)
            .add_modifier(Modifier::BOLD);
        let at = match &self.on {
            Machine::Local => String::new(),
            Machine::Remote(destination) => format!(" on {destination}"),
        };
        let title = match (failed, self.opening) {
            (None, _) => format!("Making a worktree of {}{at}", self.of),
            (Some(_), false) => format!("No worktree of {}{at} was made", self.of),
            (Some(_), true) => format!("The worktree of {}{at} did not open", self.of),
        };
        let mut lines = vec![Line::from(Span::styled(title, bold)), Line::default()];
        if let Some(why) = failed {
            lines.push(Line::from(vec![
                Span::styled(FAILED, Style::new().fg(ERROR)),
                Span::raw(" "),
                Span::styled(why.to_owned(), Style::new().fg(ERROR)),
            ]));
            lines.push(Line::default());
        }
        let going = failed.is_none();
        for step in &self.steps {
            let (glyph, style, said) = match (step.stage, going) {
                (Stage::Doing, true) => (
                    frame.glyph(),
                    Style::new().fg(ACCENT),
                    Style::new().fg(moonlight::TEXT),
                ),
                (Stage::Doing, false) | (Stage::Stopped, _) => (STOPPED, dim, dim),
                (Stage::Done, _) => (DONE, Style::new().fg(moonlight::GREEN), dim),
            };
            lines.push(Line::from(vec![
                Span::styled(glyph, style),
                Span::raw(" "),
                Span::styled(step.said.as_str().to_owned(), said),
            ]));
        }
        lines
    }
}

impl Unmade {
    #[must_use]
    pub fn on(&self) -> &Machine {
        self.making.on()
    }

    #[must_use]
    pub fn project(&self) -> Option<ProjectId> {
        self.making.project()
    }

    #[must_use]
    pub fn of(&self) -> &str {
        self.making.of()
    }

    pub fn draw(&self, buffer: &mut Buffer, area: Rect, frame: SpinnerFrame) -> Cadence {
        drawn(self.making.lines(frame, Some(&self.why)), buffer, area);
        Cadence::default()
    }
}

impl Shown<'_> {
    #[must_use]
    pub fn on(&self) -> &Machine {
        match self {
            Shown::Going(making) => making.on(),
            Shown::Unmade(unmade) => unmade.on(),
        }
    }

    #[must_use]
    pub fn project(&self) -> Option<ProjectId> {
        match self {
            Shown::Going(making) => making.project(),
            Shown::Unmade(unmade) => unmade.project(),
        }
    }

    #[must_use]
    pub fn of(&self) -> &str {
        match self {
            Shown::Going(making) => making.of(),
            Shown::Unmade(unmade) => unmade.of(),
        }
    }

    pub fn draw(&self, buffer: &mut Buffer, area: Rect, frame: SpinnerFrame) -> Cadence {
        match self {
            Shown::Going(making) => making.draw(buffer, area, frame),
            Shown::Unmade(unmade) => unmade.draw(buffer, area, frame),
        }
    }
}

fn drawn(lines: Vec<Line<'static>>, buffer: &mut Buffer, area: Rect) {
    let inside = Rect {
        x: area.x.saturating_add(2).min(area.right()),
        y: area.y.saturating_add(1).min(area.bottom()),
        width: area.width.saturating_sub(4),
        height: area.height.saturating_sub(1),
    };
    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(inside, buffer);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(said: &[&str]) -> Vec<String> {
        said.iter().map(|it| (*it).to_owned()).collect()
    }

    fn told(making: &mut Making, now: &[&str]) -> bool {
        told_stopped(making, now, &[])
    }

    fn told_stopped(making: &mut Making, now: &[&str], stopped: &[&str]) -> bool {
        making.told(Progress::heard(texts(now), texts(stopped)).unwrap())
    }

    fn shown(making: &Making) -> Vec<String> {
        drawn_lines(Shown::Going(making))
    }

    fn drawn_lines(shown: Shown<'_>) -> Vec<String> {
        let area = Rect::new(0, 0, 60, 12);
        let mut buffer = Buffer::empty(area);
        let _ = shown.draw(&mut buffer, area, SpinnerFrame::REST);
        (0..area.height)
            .map(|y| {
                let line: String = (0..area.width).map(|x| buffer[(x, y)].symbol()).collect();
                line.trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn what_luned_did_is_ticked_and_what_it_does_spins_below_it() {
        let mut making = Making::new(Machine::Local, None, "#921".to_owned());
        assert!(told(
            &mut making,
            &["asking GitHub what #921 is", "fetching origin/main"]
        ));
        assert!(!told(
            &mut making,
            &["asking GitHub what #921 is", "fetching origin/main"]
        ));
        assert!(told(&mut making, &["fetching origin/main"]));
        making.opens("opening the worktree");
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
        let mut making = Making::new(
            Machine::Remote("far".parse().unwrap()),
            None,
            "#7".to_owned(),
        );
        assert!(told(&mut making, &["fetching origin/main"]));
        assert!(told_stopped(&mut making, &[], &["fetching origin/main"]));
        let unmade = making.fail("git fetch: it failed".to_owned());
        assert_eq!(
            drawn_lines(Shown::Unmade(&unmade))[..7],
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
    fn a_step_that_stopped_is_not_ticked_and_ticks_once_it_goes_again_and_ends() {
        let mut making = Making::new(Machine::Local, None, "#1".to_owned());
        assert!(told(&mut making, &["fetching origin/main"]));
        assert!(told_stopped(
            &mut making,
            &["asking origin"],
            &["fetching origin/main"]
        ));
        assert_eq!(
            shown(&making)[3..6],
            [
                "  ✓ asking luned",
                "  · fetching origin/main",
                "  ⠋ asking origin",
            ]
        );
        assert!(told_stopped(&mut making, &[], &["opening it"]));
        assert_eq!(shown(&making)[4], "  · fetching origin/main");
        assert_eq!(shown(&making)[6], "  · opening it");
        assert!(told(&mut making, &["fetching origin/main"]));
        assert!(told(&mut making, &[]));
        assert_eq!(shown(&making)[4], "  ✓ fetching origin/main");
    }

    #[test]
    fn a_step_that_stopped_stays_stopped_while_another_machine_and_lune_go_on() {
        let mut making = Making::new(Machine::Local, None, "#7".to_owned());
        assert!(told(&mut making, &["looking for a clone of o/n"]));
        assert!(told_stopped(
            &mut making,
            &[],
            &["looking for a clone of o/n"]
        ));
        assert!(told(&mut making, &["far: looking for a clone of o/n"]));
        assert!(told(&mut making, &[]));
        making.opens("opening the worktree");
        let unmade = making.fail("luned: the worktree did not open".to_owned());
        assert_eq!(
            drawn_lines(Shown::Unmade(&unmade))[1..9],
            [
                "  The worktree of #7 did not open",
                "",
                "  ✗ luned: the worktree did not open",
                "",
                "  ✓ asking luned",
                "  · looking for a clone of o/n",
                "  ✓ far: looking for a clone of o/n",
                "  · opening the worktree",
            ]
        );
    }

    #[test]
    fn a_luned_that_says_too_much_is_heard_only_up_to_a_bound() {
        let mut making = Making::new(Machine::Local, None, "#1".to_owned());
        for round in 0..STEPS_MAX {
            let many: Vec<String> = (0..DOINGS_MAX)
                .map(|at| format!("step {round}.{at}"))
                .collect();
            let many: Vec<&str> = many.iter().map(String::as_str).collect();
            let _ = told(&mut making, &many);
        }
        assert_eq!(making.steps.len(), STEPS_MAX);
        let last = STEPS_MAX - 1;
        let going: Vec<&str> = making.steps[STEPS_MAX - DOINGS_MAX..]
            .iter()
            .map(|step| step.said.as_str())
            .collect();
        let told_last: Vec<String> = (0..DOINGS_MAX)
            .map(|at| format!("step {last}.{at}"))
            .collect();
        assert_eq!(going, told_last, "what luned does now is listed");
        let doing = making.steps.iter().filter(|it| it.stage == Stage::Doing);
        assert_eq!(doing.count(), DOINGS_MAX);
    }
}
