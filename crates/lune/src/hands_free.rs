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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    Nothing,
    Send(String),
    Hush,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Listening,
    Sending,
    Thinking { worked: bool, since: Instant },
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

    pub fn mic(&self) -> Mic {
        match self.stage {
            Some(Stage::Listening) => Mic::Turn,
            Some(Stage::Speaking) => Mic::Controls,
            Some(Stage::Sending | Stage::Thinking { .. } | Stage::Settling { .. }) | None => {
                Mic::Closed
            }
        }
    }

    pub fn mark(&self) -> Option<Mark> {
        Some(match self.stage? {
            Stage::Listening => Mark::Listening,
            Stage::Sending | Stage::Thinking { .. } | Stage::Settling { .. } => Mark::Thinking,
            Stage::Speaking => Mark::Speaking,
        })
    }

    pub fn due(&self) -> Option<Instant> {
        match self.stage? {
            Stage::Thinking {
                worked: false,
                since,
            } => Some(since + UNSTARTED),
            Stage::Settling { until } => Some(until),
            Stage::Listening
            | Stage::Sending
            | Stage::Thinking { worked: true, .. }
            | Stage::Speaking => None,
        }
    }

    #[must_use]
    pub fn seen(&mut self, reading: bool, talking: Talking, now: Instant) -> bool {
        let Some(stage) = self.stage else {
            return false;
        };
        let next = match stage {
            Stage::Sending => stage,
            Stage::Listening | Stage::Thinking { .. } | Stage::Settling { .. } if reading => {
                Stage::Speaking
            }
            Stage::Speaking if !reading => Stage::Listening,
            Stage::Listening | Stage::Speaking => stage,
            Stage::Thinking { .. } if talking == Talking::Gone => Stage::Listening,
            Stage::Thinking { since, .. } if talking == Talking::Working => Stage::Thinking {
                worked: true,
                since,
            },
            Stage::Thinking { worked: true, .. } if talking == Talking::Ended => Stage::Settling {
                until: now + SETTLE,
            },
            Stage::Thinking {
                worked: false,
                since,
            } if now.saturating_duration_since(since) >= UNSTARTED => Stage::Listening,
            Stage::Thinking { .. } => stage,
            Stage::Settling { until } if now >= until => Stage::Listening,
            Stage::Settling { .. } => stage,
        };
        self.stage = Some(next);
        next != stage
    }

    pub fn heard(&mut self, said: &str, mic: Mic) -> Heard {
        assert_ne!(mic, Mic::Closed, "only an open mic hears");
        if self.stage.is_none() {
            return Heard::Nothing;
        }
        match control(said) {
            Some(Heard::Off) => {
                self.stage = None;
                return Heard::Off;
            }
            Some(control) => return control,
            None => {}
        }
        let said = said.trim();
        if mic == Mic::Controls || said.is_empty() || self.stage != Some(Stage::Listening) {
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
            Stage::Thinking {
                worked: false,
                since: now,
            }
        } else {
            Stage::Listening
        });
    }
}

fn control(said: &str) -> Option<Heard> {
    let lowered: String = said
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let words: Vec<&str> = lowered.split_whitespace().collect();
    match words.as_slice() {
        ["stop", "listening"] | ["hands", "free", "off"] | ["handsfree", "off"] => Some(Heard::Off),
        ["stop"] | ["quiet"] => Some(Heard::Hush),
        _ => None,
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
            (talk.mic(), talk.mark()),
            (Mic::Turn, Some(Mark::Listening))
        );

        let heard = talk.heard(" What needs me today? ", Mic::Turn);
        assert_eq!(heard, Heard::Send("What needs me today?".to_owned()));
        assert_eq!(
            (talk.mic(), talk.mark()),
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
        assert_eq!((talk.mic(), talk.due()), (Mic::Closed, None));
        assert!(talk.seen(false, Talking::Ended, at));
        assert_eq!(talk.mark(), Some(Mark::Thinking));
        assert_eq!(talk.due(), Some(at + SETTLE));

        assert!(talk.seen(true, Talking::Ended, at));
        assert_eq!(
            (talk.mic(), talk.mark()),
            (Mic::Controls, Some(Mark::Speaking))
        );
        assert_eq!(
            talk.heard("Two PRs need you. Stop", Mic::Controls),
            Heard::Nothing,
            "what lune hears while it reads is never sent"
        );
        assert!(talk.seen(false, Talking::Ended, at));
        assert_eq!(
            (talk.mic(), talk.mark()),
            (Mic::Turn, Some(Mark::Listening))
        );
        assert_eq!(
            talk.heard("And the next one?", Mic::Turn),
            Heard::Send("And the next one?".to_owned()),
            "the next question needs no key"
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
        assert_eq!(talk.mic(), Mic::Turn);
    }

    #[test]
    fn a_turn_that_never_begins_or_loses_talk_listens_again() {
        let at = Instant::now();
        let mut unstarted = listening();
        let _ = unstarted.heard("Brief me.", Mic::Turn);
        unstarted.sent(true, at);
        assert!(!unstarted.seen(false, Talking::Unsure, at + UNSTARTED / 2));
        assert!(unstarted.seen(false, Talking::Unsure, at + UNSTARTED));
        assert_eq!(unstarted.mic(), Mic::Turn);

        let mut gone = listening();
        let _ = gone.heard("Brief me.", Mic::Turn);
        gone.sent(true, at);
        assert!(gone.seen(false, Talking::Working, at));
        assert!(gone.seen(false, Talking::Gone, at));
        assert_eq!(gone.mic(), Mic::Turn);

        let mut unsent = listening();
        let _ = unsent.heard("Brief me.", Mic::Turn);
        unsent.sent(false, at);
        assert_eq!(
            unsent.mic(),
            Mic::Turn,
            "what was not sent is not waited on"
        );
    }

    #[test]
    fn silence_or_noise_sends_nothing_and_listens_on() {
        let mut talk = listening();
        for said in ["", "  ", "\n"] {
            assert_eq!(talk.heard(said, Mic::Turn), Heard::Nothing);
            assert_eq!(talk.mic(), Mic::Turn);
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
            assert_eq!(talk.mic(), Mic::Closed);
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
            talk.mic(),
            Mic::Turn,
            "a hush with nothing read sends nothing"
        );
        for said in [
            "Stop the flow",
            "Quiet please, then brief me",
            "stop listening to them",
        ] {
            let mut talk = listening();
            assert_eq!(talk.heard(said, Mic::Turn), Heard::Send(said.to_owned()));
        }
    }

    #[test]
    fn turning_it_off_closes_the_mic_and_drops_a_half_heard_turn() {
        let at = Instant::now();
        let mut talk = listening();
        assert!(!talk.turn(true));
        assert!(talk.turn(false));
        assert_eq!(
            (talk.mic(), talk.mark(), talk.due()),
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
