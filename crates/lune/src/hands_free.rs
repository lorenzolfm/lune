use std::time::{Duration, Instant};

use lune_protocol::agent_status::AgentStatus;

pub const SETTLE: Duration = Duration::from_secs(2);

pub const UNSTARTED: Duration = Duration::from_secs(30);

pub const LISTENING: &str = "\u{f130}";

pub const THINKING: &str = "\u{f252}";

pub const SPEAKING: &str = crate::aloud::MARK;

const _: () = assert!(SETTLE.as_secs() < UNSTARTED.as_secs());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mic {
    Closed,
    Turn,
    Controls,
    Over,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Listening,
    Thinking,
    Speaking,
}

impl Mark {
    pub fn icon(self) -> &'static str {
        match self {
            Mark::Listening => LISTENING,
            Mark::Thinking => THINKING,
            Mark::Speaking => SPEAKING,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Mark::Listening => "listening",
            Mark::Thinking => "thinking",
            Mark::Speaking => "speaking",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Talking {
    Working,
    Ended,
    Unsure,
    Gone,
}

impl Talking {
    pub fn of(status: Option<&AgentStatus>) -> Talking {
        match status {
            None | Some(AgentStatus::Shell) => Talking::Gone,
            Some(AgentStatus::Working) => Talking::Working,
            Some(
                AgentStatus::Idle
                | AgentStatus::Stopped
                | AgentStatus::Done { .. }
                | AgentStatus::Blocked { .. }
                | AgentStatus::Error { .. },
            ) => Talking::Ended,
            Some(AgentStatus::Other(_) | AgentStatus::Unreported) => Talking::Unsure,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Hush,
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    Nothing,
    Send(String),
    Hush,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlMatch {
    Exact,
    Suffix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Listening,
    Sending,
    Asked { since: Instant },
    Working,
    Settling { until: Instant },
    Speaking,
}

#[derive(Debug, Default)]
pub struct Loop {
    stage: Option<Stage>,
}

impl Loop {
    pub fn on(&self) -> bool {
        self.stage.is_some()
    }

    #[must_use]
    pub fn turn(&mut self, on: bool) -> bool {
        if on == self.on() {
            return false;
        }
        self.stage = on.then_some(Stage::Listening);
        assert_eq!(self.on(), on);
        true
    }

    pub fn mic(&self, interrupts: bool) -> Mic {
        match self.stage {
            Some(Stage::Listening) => Mic::Turn,
            Some(Stage::Speaking) if interrupts => Mic::Over,
            Some(Stage::Speaking) => Mic::Controls,
            Some(
                Stage::Sending | Stage::Asked { .. } | Stage::Working | Stage::Settling { .. },
            )
            | None => Mic::Closed,
        }
    }

    #[must_use]
    pub fn cut_in(&mut self) -> bool {
        if self.stage != Some(Stage::Speaking) {
            return false;
        }
        self.stage = Some(Stage::Listening);
        assert_eq!(self.stage, Some(Stage::Listening));
        true
    }

    pub fn mark(&self) -> Option<Mark> {
        Some(match self.stage? {
            Stage::Listening => Mark::Listening,
            Stage::Sending | Stage::Asked { .. } | Stage::Working | Stage::Settling { .. } => {
                Mark::Thinking
            }
            Stage::Speaking => Mark::Speaking,
        })
    }

    pub fn due(&self) -> Option<Instant> {
        match self.stage? {
            Stage::Asked { since } => Some(since + UNSTARTED),
            Stage::Settling { until } => Some(until),
            Stage::Listening | Stage::Sending | Stage::Working | Stage::Speaking => None,
        }
    }

    #[must_use]
    pub fn seen(&mut self, reading: bool, talking: Talking, now: Instant) -> bool {
        let Some(stage) = self.stage else {
            return false;
        };
        let next = match stage {
            Stage::Listening | Stage::Asked { .. } | Stage::Working | Stage::Settling { .. }
                if reading =>
            {
                Stage::Speaking
            }
            Stage::Speaking if !reading => Stage::Listening,
            Stage::Asked { .. } | Stage::Working if talking == Talking::Gone => Stage::Listening,
            Stage::Asked { .. } if talking == Talking::Working => Stage::Working,
            Stage::Working if talking == Talking::Ended => Stage::Settling {
                until: now + SETTLE,
            },
            Stage::Asked { since } if now.saturating_duration_since(since) >= UNSTARTED => {
                Stage::Listening
            }
            Stage::Settling { until } if now >= until => Stage::Listening,
            Stage::Sending
            | Stage::Listening
            | Stage::Speaking
            | Stage::Asked { .. }
            | Stage::Working
            | Stage::Settling { .. } => stage,
        };
        self.stage = Some(next);
        next != stage
    }

    #[must_use]
    pub fn hearing(&mut self, said: &str, mic: Mic) -> Option<Control> {
        assert_ne!(mic, Mic::Closed, "only an open mic hears");
        if self.stage.is_none() || mic != Mic::Controls {
            return None;
        }
        let heard = control(said, ControlMatch::Suffix);
        if heard == Some(Control::Off) {
            self.stage = None;
            assert!(!self.on());
        }
        heard
    }

    #[must_use]
    pub fn heard(&mut self, said: &str, mic: Mic) -> Heard {
        assert_ne!(mic, Mic::Closed, "only an open mic hears");
        if self.stage.is_none() {
            return Heard::Nothing;
        }
        let mode = match mic {
            Mic::Turn => ControlMatch::Exact,
            Mic::Controls | Mic::Over => ControlMatch::Suffix,
            Mic::Closed => unreachable!("only an open mic hears"),
        };
        match control(said, mode) {
            Some(Control::Off) => {
                self.stage = None;
                assert!(!self.on());
                return Heard::Off;
            }
            Some(Control::Hush) => return Heard::Hush,
            None => {}
        }
        let said = said.trim();
        if matches!(mic, Mic::Controls | Mic::Over)
            || said.is_empty()
            || self.stage != Some(Stage::Listening)
        {
            return Heard::Nothing;
        }
        self.stage = Some(Stage::Sending);
        Heard::Send(said.to_owned())
    }

    pub fn sent(&mut self, sent: bool, now: Instant) {
        if self.stage != Some(Stage::Sending) {
            return;
        }
        self.stage = Some(if sent {
            Stage::Asked { since: now }
        } else {
            Stage::Listening
        });
    }
}

fn control(said: &str, mode: ControlMatch) -> Option<Control> {
    let lowered: String = said
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let words: Vec<&str> = lowered.split_whitespace().collect();
    match mode {
        ControlMatch::Exact => match words.as_slice() {
            ["stop", "listening"] | ["hands", "free", "off"] | ["handsfree", "off"] => {
                Some(Control::Off)
            }
            ["stop" | "quiet"] => Some(Control::Hush),
            _ => None,
        },
        ControlMatch::Suffix => match words.as_slice() {
            [.., "stop", "listening"] | [.., "hands", "free", "off"] | [.., "handsfree", "off"] => {
                Some(Control::Off)
            }
            [.., "stop" | "quiet"] => Some(Control::Hush),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listening() -> Loop {
        let mut talk = Loop::default();
        assert!(talk.turn(true));
        talk
    }

    #[test]
    fn a_question_goes_from_listening_to_sent_to_thinking_to_speaking_and_back() {
        let at = Instant::now();
        let mut talk = listening();
        assert_eq!(
            (talk.mic(false), talk.mark()),
            (Mic::Turn, Some(Mark::Listening))
        );

        let heard = talk.heard(" What needs me today? ", Mic::Turn);
        assert_eq!(heard, Heard::Send("What needs me today?".to_owned()));
        assert_eq!(
            (talk.mic(false), talk.mark()),
            (Mic::Closed, Some(Mark::Thinking))
        );
        assert!(
            !talk.seen(false, Talking::Ended, at),
            "sending waits on its answer"
        );

        talk.sent(true, at);
        assert_eq!(talk.due(), Some(at + UNSTARTED));
        assert!(
            !talk.seen(false, Talking::Ended, at),
            "Talk has yet to begin"
        );
        assert!(talk.seen(false, Talking::Working, at));
        assert_eq!((talk.mic(false), talk.due()), (Mic::Closed, None));
        assert!(talk.seen(false, Talking::Ended, at));
        assert_eq!(talk.mark(), Some(Mark::Thinking));
        assert_eq!(talk.due(), Some(at + SETTLE));

        assert!(talk.seen(true, Talking::Ended, at));
        assert_eq!(
            (talk.mic(false), talk.mark()),
            (Mic::Controls, Some(Mark::Speaking))
        );
        assert_eq!(
            talk.heard("Two PRs need you.", Mic::Controls),
            Heard::Nothing,
            "what lune hears while it reads is never sent"
        );
        assert!(talk.seen(false, Talking::Ended, at));
        assert_eq!(
            (talk.mic(false), talk.mark()),
            (Mic::Turn, Some(Mark::Listening))
        );
        assert_eq!(
            talk.heard("And the next one?", Mic::Turn),
            Heard::Send("And the next one?".to_owned()),
            "the next question needs no key"
        );
    }

    #[test]
    fn speaking_over_a_reading_cuts_in_and_sends_the_next_turn() {
        let at = Instant::now();
        let mut talk = listening();
        assert!(!talk.cut_in(), "cannot cut in while not speaking");
        assert!(talk.seen(true, Talking::Ended, at));
        assert_eq!(
            (talk.mic(true), talk.mic(false), talk.mark()),
            (Mic::Over, Mic::Controls, Some(Mark::Speaking))
        );
        assert_eq!(
            talk.heard("Two PRs need you.", Mic::Over),
            Heard::Nothing,
            "words heard before cut-in are not sent"
        );
        assert!(talk.cut_in());
        assert_eq!(
            (talk.mic(true), talk.mark()),
            (Mic::Turn, Some(Mark::Listening))
        );
        assert_eq!(
            talk.heard("Wait, merge 1201 first.", Mic::Turn),
            Heard::Send("Wait, merge 1201 first.".to_owned())
        );
    }

    #[test]
    fn a_turn_with_nothing_to_read_listens_again_once_it_settles() {
        let at = Instant::now();
        let mut talk = listening();
        let _ = talk.heard("Start the elo flow.", Mic::Turn);
        talk.sent(true, at);
        assert!(talk.seen(false, Talking::Working, at));
        assert!(talk.seen(false, Talking::Ended, at));
        assert!(!talk.seen(false, Talking::Ended, at + SETTLE / 2));
        assert!(talk.seen(false, Talking::Ended, at + SETTLE));
        assert_eq!(talk.mic(false), Mic::Turn);
    }

    #[test]
    fn a_turn_that_never_begins_or_loses_talk_listens_again() {
        let at = Instant::now();
        let mut unstarted = listening();
        let _ = unstarted.heard("Brief me.", Mic::Turn);
        unstarted.sent(true, at);
        assert!(!unstarted.seen(false, Talking::Unsure, at + UNSTARTED / 2));
        assert!(unstarted.seen(false, Talking::Unsure, at + UNSTARTED));
        assert_eq!(unstarted.mic(false), Mic::Turn);

        let mut gone = listening();
        let _ = gone.heard("Brief me.", Mic::Turn);
        gone.sent(true, at);
        assert!(gone.seen(false, Talking::Working, at));
        assert!(gone.seen(false, Talking::Gone, at));
        assert_eq!(gone.mic(false), Mic::Turn);

        let mut unsent = listening();
        let _ = unsent.heard("Brief me.", Mic::Turn);
        unsent.sent(false, at);
        assert_eq!(
            unsent.mic(false),
            Mic::Turn,
            "what was not sent is not waited on"
        );
    }

    #[test]
    fn silence_or_noise_sends_nothing_and_listens_on() {
        let mut talk = listening();
        for said in ["", "  ", "\n"] {
            assert_eq!(talk.heard(said, Mic::Turn), Heard::Nothing);
            assert_eq!(talk.mic(false), Mic::Turn);
        }
    }

    #[test]
    fn spoken_controls_turn_it_off_or_hush_and_send_nothing() {
        for said in [
            "Stop listening.",
            "stop listening",
            "Hands-free off!",
            "hands free off",
        ] {
            let mut talk = listening();
            assert_eq!(talk.heard(said, Mic::Turn), Heard::Off, "{said}");
            assert!(!talk.on());
            assert_eq!(talk.mic(false), Mic::Closed);
        }
        let mut talk = listening();
        assert!(talk.seen(true, Talking::Ended, Instant::now()));
        assert_eq!(talk.heard("Stop.", Mic::Controls), Heard::Hush);
        assert_eq!(talk.heard("Quiet!", Mic::Controls), Heard::Hush);
        assert_eq!(talk.heard("stop listening", Mic::Controls), Heard::Off);
        assert!(!talk.on());

        let mut talk = listening();
        assert_eq!(talk.heard("Stop", Mic::Turn), Heard::Hush);
        assert_eq!(
            talk.mic(false),
            Mic::Turn,
            "a hush with nothing read sends nothing"
        );
        for said in [
            "Stop the flow",
            "Quiet please, then brief me",
            "stop listening to them",
            "Two PRs need you. Stop",
        ] {
            let mut talk = listening();
            assert_eq!(talk.heard(said, Mic::Turn), Heard::Send(said.to_owned()));
        }
    }

    #[test]
    fn trailing_controls_interrupt_reading_without_affecting_turn_dictation() {
        let mut talk = listening();
        assert!(talk.seen(true, Talking::Ended, Instant::now()));
        for said in [
            "Two PRs need you. Stop",
            "Two PRs need you, quiet!",
            "Stop.",
            "Quiet",
        ] {
            assert_eq!(
                talk.hearing(said, Mic::Controls),
                Some(Control::Hush),
                "{said}"
            );
            assert_eq!(talk.heard(said, Mic::Controls), Heard::Hush, "{said}");
            assert!(talk.on());
        }
        assert_eq!(talk.hearing("Two PRs need you.", Mic::Controls), None);
        assert_eq!(talk.hearing("Stop the flow", Mic::Controls), None);
        for said in [
            "Two PRs need you. Stop listening.",
            "echoed answer hands-free off",
            "echoed answer handsfree off!",
        ] {
            let mut talk = listening();
            assert!(talk.seen(true, Talking::Ended, Instant::now()));
            assert_eq!(
                talk.hearing(said, Mic::Controls),
                Some(Control::Off),
                "{said}"
            );
            assert!(!talk.on());
            assert_eq!(talk.mic(false), Mic::Closed);
        }

        let mut talk = listening();
        assert_eq!(
            talk.hearing("Stop", Mic::Turn),
            None,
            "partial words during a turn never trigger controls"
        );
        assert_eq!(
            talk.hearing("Stop listening", Mic::Turn),
            None,
            "partial words during a turn never turn hands-free off"
        );
        assert_eq!(
            talk.heard("Two PRs need you. Stop", Mic::Turn),
            Heard::Send("Two PRs need you. Stop".to_owned())
        );
    }

    #[test]
    fn turning_it_off_closes_the_mic_and_drops_a_half_heard_turn() {
        let at = Instant::now();
        let mut talk = listening();
        assert!(!talk.turn(true));
        assert!(talk.turn(false));
        assert_eq!(
            (talk.mic(false), talk.mark(), talk.due()),
            (Mic::Closed, None, None)
        );
        assert_eq!(talk.heard("What is next?", Mic::Turn), Heard::Nothing);
        assert!(!talk.seen(true, Talking::Working, at));
        talk.sent(true, at);
        assert!(!talk.on());
    }

    #[test]
    fn talk_s_status_is_read_as_a_turn() {
        assert_eq!(Talking::of(None), Talking::Gone);
        assert_eq!(Talking::of(Some(&AgentStatus::Shell)), Talking::Gone);
        assert_eq!(Talking::of(Some(&AgentStatus::Working)), Talking::Working);
        assert_eq!(Talking::of(Some(&AgentStatus::Idle)), Talking::Ended);
        assert_eq!(Talking::of(Some(&AgentStatus::Unreported)), Talking::Unsure);
    }
}
