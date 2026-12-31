#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
#[uniffi::export(Eq, Hash)]
pub enum Outgoing {
    Typing,
    Sending { words: String },
    Sent { words: String },
    Failed { words: String, why: String },
}

#[uniffi::export]
impl Outgoing {
    #[must_use]
    pub fn send(&self, typed: &str) -> Option<Outgoing> {
        if self.locked() {
            return None;
        }
        let words = typed.trim();
        if words.is_empty() {
            return None;
        }
        Some(Outgoing::Sending {
            words: words.to_owned(),
        })
    }

    #[must_use]
    pub fn arrived(&self) -> Outgoing {
        let Outgoing::Sending { words } = self else {
            unreachable!("only words that are sending arrive, not {self:?}");
        };
        Outgoing::Sent {
            words: words.clone(),
        }
    }

    #[must_use]
    pub fn unsent(&self, why: String) -> Outgoing {
        let Outgoing::Sending { words } = self else {
            unreachable!("only words that are sending go unsent, not {self:?}");
        };
        Outgoing::Failed {
            words: words.clone(),
            why,
        }
    }

    #[must_use]
    pub fn moved_on(&self) -> Outgoing {
        match self {
            Outgoing::Sent { .. } => Outgoing::Typing,
            Outgoing::Typing | Outgoing::Sending { .. } | Outgoing::Failed { .. } => self.clone(),
        }
    }

    #[must_use]
    pub fn dismiss_failure(&self) -> Outgoing {
        let next = match self {
            Outgoing::Failed { .. } => Outgoing::Typing,
            Outgoing::Typing | Outgoing::Sending { .. } | Outgoing::Sent { .. } => self.clone(),
        };
        assert!(!matches!(next, Outgoing::Failed { .. }));
        assert_eq!(self.locked(), next.locked());
        next
    }

    #[must_use]
    pub fn locked(&self) -> bool {
        matches!(self, Outgoing::Sending { .. })
    }

    #[must_use]
    pub fn clears(&self) -> bool {
        matches!(self, Outgoing::Sent { .. })
    }

    #[must_use]
    pub fn told(&self) -> Option<String> {
        match self {
            Outgoing::Typing => None,
            Outgoing::Sending { .. } => Some("Sending".to_owned()),
            Outgoing::Sent { .. } => Some("Sent".to_owned()),
            Outgoing::Failed { why, .. } => Some(format!("Not sent: {why}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sending(typed: &str) -> Outgoing {
        Outgoing::Typing.send(typed).unwrap()
    }

    #[test]
    fn words_sending_stay_in_the_box_locked_and_cannot_be_sent_twice() {
        let going = sending("  yes, go on\n");
        assert_eq!(
            going,
            Outgoing::Sending {
                words: "yes, go on".to_owned()
            }
        );
        assert!(going.locked());
        assert!(!going.clears());
        assert_eq!(going.told().as_deref(), Some("Sending"));
        assert_eq!(going.send("yes, go on"), None);
        assert_eq!(going.send("something else"), None);
        assert_eq!(going.moved_on(), going, "only what was sent moves on");
    }

    #[test]
    fn nothing_typed_is_not_sent() {
        for blank in ["", " ", "\n\t "] {
            assert_eq!(Outgoing::Typing.send(blank), None, "{blank:?}");
        }
        assert!(!Outgoing::Typing.locked());
        assert_eq!(Outgoing::Typing.told(), None);
    }

    #[test]
    fn words_that_arrive_clear_the_box_and_show_until_the_screen_moves_on() {
        let sent = sending("yes").arrived();
        assert_eq!(
            sent,
            Outgoing::Sent {
                words: "yes".to_owned()
            }
        );
        assert!(!sent.locked());
        assert!(sent.clears());
        assert_eq!(sent.told().as_deref(), Some("Sent"));
        assert_eq!(sent.moved_on(), Outgoing::Typing);
        assert_eq!(
            sent.send("and then"),
            Some(Outgoing::Sending {
                words: "and then".to_owned()
            }),
            "the next words go while the last still show"
        );
    }

    #[test]
    fn words_that_fail_stay_in_the_box_with_why_and_send_again() {
        let failed = sending("yes").unsent("luned is unreachable".to_owned());
        assert_eq!(
            failed,
            Outgoing::Failed {
                words: "yes".to_owned(),
                why: "luned is unreachable".to_owned()
            }
        );
        assert!(!failed.locked());
        assert!(!failed.clears(), "nothing typed is lost");
        assert_eq!(
            failed.told().as_deref(),
            Some("Not sent: luned is unreachable")
        );
        assert_eq!(failed.moved_on(), failed, "a failure shows until a retry");
        let again = failed.send("yes").unwrap();
        assert_eq!(
            again,
            Outgoing::Sending {
                words: "yes".to_owned()
            }
        );
        assert_eq!(again.arrived().moved_on(), Outgoing::Typing);
    }

    #[test]
    fn dismiss_failure_clears_only_failed_state() {
        let typing = Outgoing::Typing;
        let going = sending("yes");
        let sent = going.arrived();
        let failed = going.unsent("offline".to_owned());

        assert_eq!(typing.dismiss_failure(), Outgoing::Typing);
        assert_eq!(going.dismiss_failure(), going);
        assert_eq!(sent.dismiss_failure(), sent);
        assert_eq!(failed.dismiss_failure(), Outgoing::Typing);
        assert_eq!(failed.dismiss_failure().dismiss_failure(), Outgoing::Typing);
    }

    #[test]
    #[should_panic(expected = "only words that are sending arrive")]
    fn words_not_sending_cannot_arrive() {
        let _ = sending("yes").arrived().arrived();
    }

    #[test]
    #[should_panic(expected = "only words that are sending go unsent")]
    fn words_not_sending_cannot_go_unsent() {
        let _ = Outgoing::Typing.unsent("why".to_owned());
    }
}
