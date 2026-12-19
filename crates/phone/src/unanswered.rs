use std::fmt;
use std::time::Duration;

use lune_protocol::copy::{CatalogEntry, ServiceState, format as copy_format};
use lune_protocol::status::RefusalScope;
use tonic::{Code, Status};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusals {
    Changes,
    Others,
}

impl Refusals {
    #[must_use]
    pub const fn scope(self) -> RefusalScope {
        match self {
            Refusals::Changes => RefusalScope::Changes,
            Refusals::Others => RefusalScope::Others,
        }
    }

    #[must_use]
    pub fn codes(self) -> &'static [Code] {
        match self {
            Refusals::Changes => &[
                Code::InvalidArgument,
                Code::FailedPrecondition,
                Code::PermissionDenied,
                Code::Aborted,
                Code::NotFound,
                Code::AlreadyExists,
                Code::Unimplemented,
            ],
            Refusals::Others => &[
                Code::InvalidArgument,
                Code::FailedPrecondition,
                Code::PermissionDenied,
                Code::NotFound,
                Code::Unimplemented,
            ],
        }
    }
}

const CAUSES_TOLD_MAX: usize = 16;

fn says(why: &str, told: &str) -> bool {
    told.is_empty() || format!(": {why}: ").contains(&format!(": {told}: "))
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Explained {
    pub summary: String,
    pub detail: Option<String>,
}

impl Explained {
    #[must_use]
    pub fn plain(summary: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            detail: None,
        }
    }

    fn guided(summary: &str, detail: String) -> Self {
        Self {
            summary: summary.to_owned(),
            detail: Some(detail),
        }
    }

    pub(crate) fn service(state: ServiceState) -> Self {
        Self::plain(copy_format(CatalogEntry::Service(state)).summary())
    }

    pub(crate) fn unread(why: impl fmt::Display) -> Self {
        let copy = copy_format(CatalogEntry::Service(ServiceState::UnexpectedResponse));
        Self::guided(copy.summary(), format!("unreadable answer: {why}"))
    }

    pub(crate) fn of(status: &Status) -> Self {
        let said = status.message();
        let mut raw = if said.is_empty() {
            format!("no message came with {}", status.code())
        } else {
            said.to_owned()
        };
        let source = std::error::Error::source(status);
        let causes = std::iter::successors(source, |&error| error.source());
        for error in causes.take(CAUSES_TOLD_MAX) {
            let told = error.to_string();
            if !says(&raw, &told) {
                raw.push_str(": ");
                raw.push_str(&told);
            }
        }
        assert_ne!(raw, "");
        if status.code() == Code::Unauthenticated {
            return Self::guided(
                "This device is not authorized by luned. Check the machine's devices file.",
                raw,
            );
        }
        if source.is_some()
            && let Some(summary) = transport_summary(&raw)
        {
            return Self::guided(summary, raw);
        }
        if said.is_empty() {
            return Self::unread(raw);
        }
        Self::plain(raw)
    }

    pub(crate) fn watch_timeout(within: Duration) -> Self {
        Self::guided(TIMED_OUT, timeout_reason(within))
    }

    pub(crate) fn into_message(self) -> String {
        match self.detail {
            Some(detail) => format!("{}\n{detail}", self.summary),
            None => self.summary,
        }
    }

    #[must_use]
    pub fn diagnostic(&self) -> &str {
        self.detail.as_deref().unwrap_or(&self.summary)
    }
}

const TIMED_OUT: &str =
    "Connection timed out. Check that the machine is awake and both devices are on Tailscale.";

fn timeout_reason(within: Duration) -> String {
    format!("luned did not answer in {}s", within.as_secs())
}

fn transport_summary(raw: &str) -> Option<&'static str> {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("connection refused") {
        return Some(
            "Could not reach luned on this machine. Make sure luned is running and listening on Tailscale.",
        );
    }
    if lower.contains("failed to lookup address information")
        || lower.contains("nodename nor servname")
        || lower.contains("no such host")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("dns error")
    {
        return Some(
            "Machine name could not be found. Check the spelling and make sure Tailscale is connected on your iPhone.",
        );
    }
    if lower.contains("no route to host")
        || lower.contains("network is unreachable")
        || lower.contains("host is down")
        || lower.contains("network is down")
    {
        return Some(
            "Cannot reach this machine over the network. Check that Tailscale is connected on both devices.",
        );
    }
    if lower.contains("connection reset")
        || lower.contains("broken pipe")
        || lower.contains("unexpected eof")
        || lower.contains("h2 protocol error")
        || lower.contains("connection closed before message completed")
    {
        return Some(
            "Connection to luned was closed. Make sure this device is allowed in the machine's devices file and luned is running.",
        );
    }
    let is_transport = lower.contains("transport error")
        || lower.contains("tcp connect error")
        || lower.contains("error trying to connect");
    if lower.contains("deadline has elapsed")
        || lower.contains("operation timed out")
        || (lower.contains("timed out") && is_transport)
    {
        return Some(TIMED_OUT);
    }
    if is_transport {
        return Some(
            "Could not connect to luned. Check that the machine is online and Tailscale is connected.",
        );
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Error)]
pub enum Unanswered {
    Refused { why: Explained },
    InDoubt { why: Explained },
}

impl Unanswered {
    #[must_use]
    pub fn of(status: &Status, refusals: Refusals) -> Unanswered {
        let why = Explained::of(status);
        if refusals.scope().is_refusal_i32(status.code() as i32) {
            Unanswered::Refused { why }
        } else {
            Unanswered::InDoubt { why }
        }
    }

    #[must_use]
    pub fn late(within: Duration) -> Unanswered {
        Unanswered::InDoubt {
            why: Explained::service(ServiceState::TimedOut {
                secs: within.as_secs(),
            }),
        }
    }

    pub(crate) fn unread(why: impl fmt::Display) -> Unanswered {
        Unanswered::InDoubt {
            why: Explained::unread(why),
        }
    }

    pub(crate) fn refused(why: impl fmt::Display) -> Unanswered {
        Unanswered::Refused {
            why: Explained::plain(why.to_string()),
        }
    }

    #[must_use]
    pub fn why(&self) -> &str {
        self.explanation().diagnostic()
    }

    fn explanation(&self) -> &Explained {
        match self {
            Unanswered::Refused { why } | Unanswered::InDoubt { why } => why,
        }
    }
}

impl fmt::Display for Unanswered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unanswered::Refused { .. } => write!(f, "refused: {}", self.why()),
            Unanswered::InDoubt { .. } => write!(f, "{}, so it may have been done", self.why()),
        }
    }
}

impl std::error::Error for Unanswered {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_is_told_apart_from_an_answer_that_may_have_been_done() {
        let dirty = Status::failed_precondition("fix has changes");
        let refused = Unanswered::of(&dirty, Refusals::Others);
        assert_eq!(
            refused,
            Unanswered::Refused {
                why: Explained::plain("fix has changes")
            }
        );
        let in_doubt = Unanswered::of(&Status::unavailable("the bridge went"), Refusals::Changes);
        assert_eq!(
            in_doubt,
            Unanswered::InDoubt {
                why: Explained::plain("the bridge went")
            }
        );
        let unsaid = Unanswered::of(&Status::new(Code::Internal, ""), Refusals::Others);
        let unexpected = copy_format(CatalogEntry::Service(ServiceState::UnexpectedResponse));
        assert_eq!(unsaid.explanation().summary, unexpected.summary());
        assert_eq!(
            unsaid.why(),
            "unreadable answer: no message came with Internal error"
        );
    }

    #[test]
    fn phone_unanswered_errors_exclude_internal_jargon_and_debug_braces() {
        use lune_protocol::copy::{has_banned_term, has_debug_braces};

        let samples = [
            Unanswered::of(&Status::new(Code::Internal, ""), Refusals::Others),
            Unanswered::late(Duration::from_secs(6)),
            Unanswered::unread("unexpected field"),
        ];
        for sample in samples {
            let summary = &sample.explanation().summary;
            assert_eq!(has_banned_term(summary), None, "{sample:?}");
            assert!(!has_debug_braces(summary), "{sample:?}");
            assert!(!sample.to_string().contains("., "), "{sample}");
        }
        assert_eq!(
            Unanswered::unread("unexpected field").why(),
            "unreadable answer: unexpected field",
            "the phone keeps no log, so the cause stays in the detail"
        );
    }

    #[derive(Debug)]
    struct Said(&'static str, Option<Box<Said>>);

    impl fmt::Display for Said {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for Said {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1
                .as_deref()
                .map(|said| said as &(dyn std::error::Error + 'static))
        }
    }

    #[test]
    fn a_failure_to_reach_luned_maps_to_plain_guidance_and_preserves_each_cause_once() {
        let refused = Said("Connection refused (os error 61)", None);
        let connect = Said("tcp connect error", Some(Box::new(refused)));
        let transport = Said("transport error", Some(Box::new(connect)));
        let status = Status::from_error(Box::new(transport));
        assert_eq!(status.message(), "transport error");
        let unreached = Unanswered::of(&status, Refusals::Others);
        assert!(matches!(unreached, Unanswered::InDoubt { .. }));
        let explained = unreached.explanation();
        assert_eq!(
            explained.summary,
            "Could not reach luned on this machine. Make sure luned is running and listening on Tailscale."
        );
        assert_eq!(
            explained.detail.as_deref(),
            Some("transport error: tcp connect error: Connection refused (os error 61)")
        );

        let late = Said("deadline has elapsed", None);
        let connect = Said("tcp connect error", Some(Box::new(late)));
        let transport = Said("transport error", Some(Box::new(connect)));
        let mut status = Status::unavailable("tcp connect error");
        status.set_source(std::sync::Arc::new(transport));
        let late = Unanswered::of(&status, Refusals::Others);
        let explained = late.explanation();
        assert_eq!(
            explained.summary,
            "Connection timed out. Check that the machine is awake and both devices are on Tailscale."
        );
        assert_eq!(
            explained.detail.as_deref(),
            Some("tcp connect error: transport error: deadline has elapsed")
        );
    }

    #[test]
    fn a_cause_that_tells_its_own_cause_is_said_once() {
        let refused = Said("Connection refused (os error 61)", None);
        let connect = Said("tcp connect error", Some(Box::new(refused)));
        let trying = Said(
            "error trying to connect: tcp connect error",
            Some(Box::new(connect)),
        );
        let status = Status::from_error(Box::new(trying));
        let unreached = Unanswered::of(&status, Refusals::Others);
        let explained = unreached.explanation();
        assert_eq!(
            explained.summary,
            "Could not reach luned on this machine. Make sure luned is running and listening on Tailscale."
        );
        assert_eq!(
            explained.detail.as_deref(),
            Some("error trying to connect: tcp connect error: Connection refused (os error 61)")
        );
    }

    #[test]
    fn dns_network_reset_and_auth_failures_map_to_plain_guidance_with_details() {
        let dns = Said(
            "failed to lookup address information: nodename nor servname provided",
            None,
        );
        let transport = Said("transport error", Some(Box::new(dns)));
        let unreached = Unanswered::of(&Status::from_error(Box::new(transport)), Refusals::Others);
        let explained = unreached.explanation();
        assert!(
            explained
                .summary
                .contains("Machine name could not be found")
        );
        assert_eq!(
            explained.detail.as_deref(),
            Some(
                "transport error: failed to lookup address information: nodename nor servname provided"
            )
        );

        let reset = Said("Connection reset by peer (os error 54)", None);
        let transport = Said("transport error", Some(Box::new(reset)));
        let unreached = Unanswered::of(&Status::from_error(Box::new(transport)), Refusals::Others);
        let explained = unreached.explanation();
        assert!(explained.summary.contains("devices file"));
        assert_eq!(
            explained.detail.as_deref(),
            Some("transport error: Connection reset by peer (os error 54)")
        );

        let unauth = Unanswered::of(&Status::unauthenticated("not allowed"), Refusals::Others);
        let explained = unauth.explanation();
        assert!(explained.summary.contains("not authorized"));
        assert_eq!(explained.detail.as_deref(), Some("not allowed"));

        let plain = Explained::of(&Status::unavailable("the bridge went"));
        assert_eq!(
            plain,
            Explained {
                summary: "the bridge went".to_owned(),
                detail: None,
            }
        );
    }

    #[test]
    fn daemon_failures_preserve_the_whole_message_even_when_they_mention_a_connection() {
        for status in [
            Status::failed_precondition("git push failed\nremote: connection refused"),
            Status::unavailable("ssh: no route to host"),
            Status::deadline_exceeded("lune-mux did not answer in time"),
        ] {
            let failed = Unanswered::of(&status, Refusals::Changes);
            assert_eq!(failed.explanation(), &Explained::plain(status.message()));
            assert_eq!(failed.why(), status.message());
        }
    }

    #[derive(Debug)]
    struct Looped;

    impl fmt::Display for Looped {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("looped")
        }
    }

    impl std::error::Error for Looped {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(self)
        }
    }

    #[test]
    fn a_chain_of_causes_that_loops_is_read_to_an_end() {
        let mut status = Status::unavailable("the bridge went");
        status.set_source(std::sync::Arc::new(Looped));
        let looped = Unanswered::of(&status, Refusals::Others);
        assert_eq!(looped.why(), "the bridge went: looped");
    }

    #[test]
    fn an_aborted_answer_is_a_refusal_only_of_a_change() {
        let aborted = || Status::aborted("the worktree may be made");
        let stale = Unanswered::of(&aborted(), Refusals::Changes);
        assert!(
            matches!(stale, Unanswered::Refused { .. }),
            "a seen list that changed since"
        );
        let read = Unanswered::of(&aborted(), Refusals::Others);
        assert!(matches!(read, Unanswered::InDoubt { .. }));
    }

    #[test]
    fn codes_list_agrees_with_shared_refusal_scope_and_includes_permission_denied() {
        for refusals in [Refusals::Changes, Refusals::Others] {
            for raw in 0..=16 {
                let code = Code::from_i32(raw);
                assert_eq!(
                    refusals.codes().contains(&code),
                    refusals.scope().is_refusal_i32(raw),
                    "{refusals:?}: {code:?}"
                );
            }
            let unserved = Unanswered::of(
                &Status::permission_denied("Info is not served over the tailnet"),
                refusals,
            );
            assert!(
                matches!(unserved, Unanswered::Refused { .. }),
                "{refusals:?}"
            );
        }
    }
}
