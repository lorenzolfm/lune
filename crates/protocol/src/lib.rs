use std::fmt;
use std::num::NonZeroU16;
use std::time::Duration;

pub mod agent_status;
pub mod clipboard;
pub mod clock;
pub mod copy;
pub mod diff;
pub mod env;
pub mod folder;
pub mod forwards;
pub mod git;
pub mod github;
pub mod grapheme;
pub mod launch_warnings;
pub mod level;
pub mod linear;
pub mod machine;
pub mod made;
pub mod moonlight;
pub mod needs;
pub mod packed_frame;
pub mod process;
pub mod program_resume;
pub mod program_status;
pub mod project_colour;
pub mod release;
pub mod row_shift;
pub mod said;
pub mod sha256;
pub mod shell;
pub mod socket;
pub mod status;
pub mod tag;
pub mod talk;
pub mod telemetry;
pub mod terminal;
pub mod turn;
pub mod unread;
pub mod watch;
#[cfg(any(test, feature = "wire-fuzz"))]
pub mod wire_fuzz;
pub mod work;

pub use level::{PROTOCOL, PROTOCOL_MIN};

pub const TAILNET_PORT: u16 = 7473;

pub const TERMINAL_END_GRACE: Duration = Duration::from_secs(2);

pub const CONFLICTED_NAMED_MAX: usize = 20;

pub const MUX_STREAMS_MAX: u32 = 256;

pub const CLIENT_SESSION_ID_BYTES_MAX: usize = 128;

const _: () = assert!(CLIENT_SESSION_ID_BYTES_MAX > 0);

pub const READY_BYTES_MAX: usize = 4096;

const _: () = assert!(READY_BYTES_MAX >= 64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadyPrefix(&'static str);

impl ReadyPrefix {
    #[must_use]
    pub const fn try_new(prefix: &'static str) -> Option<Self> {
        let bytes = prefix.as_bytes();
        if bytes.len() < 2 || bytes.len() >= READY_BYTES_MAX {
            return None;
        }
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at] == b'\n' || bytes[at] == b'\r' {
                return None;
            }
            at += 1;
        }
        Some(Self(prefix))
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }

    #[must_use]
    pub const fn as_bytes(self) -> &'static [u8] {
        self.0.as_bytes()
    }

    #[must_use]
    pub const fn len(self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Display for ReadyPrefix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

pub const MUX_LISTENING: ReadyPrefix =
    ReadyPrefix::try_new("lune-mux: listening on ").expect("mux readiness prefix is valid");

pub const MUX_PRESSED_MAX: usize = 64;

pub const MUX_TERMINALS_MAX: usize = 1024;

pub const MUX_ENV_VARS_MAX: usize = 32;

pub const MUX_ENV_NAME_BYTES_MAX: usize = 128;

pub const MUX_ENV_VALUE_BYTES_MAX: usize = 16 * 1024;

pub const MUX_READ_ROWS_MAX: u32 = 512;

pub const MUX_READ_ROWS_BYTES_MAX: usize = 8 * 1024 * 1024;

pub const MUX_SCROLLBACK_ROWS_MAX: u32 = i32::MAX as u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReadRowsCount(NonZeroU16);

impl ReadRowsCount {
    pub const ONE: Self = Self(NonZeroU16::MIN);

    pub const MAX: Self = Self(
        NonZeroU16::new(MUX_READ_ROWS_MAX as u16)
            .expect("MUX_READ_ROWS_MAX is positive and fits in u16"),
    );

    #[must_use]
    pub const fn new(count: u32) -> Option<Self> {
        if count == 0 || count > MUX_READ_ROWS_MAX {
            return None;
        }
        match NonZeroU16::new(count as u16) {
            Some(count) => Some(Self(count)),
            None => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get() as u32
    }

    #[must_use]
    pub const fn as_usize(self) -> usize {
        self.0.get() as usize
    }
}

impl fmt::Display for ReadRowsCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

pub const RPC_MESSAGE_BYTES_MAX: usize = 16 * 1024 * 1024;

pub const LISTING_CHILDREN_BYTES_MAX: usize = 8 * 1024 * 1024;

pub const LISTING_RESUMES_BYTES_MAX: usize = 4 * 1024 * 1024;

pub const LIST_RESUME_RECORDS_BYTES_MAX: usize = 8 * 1024 * 1024;

pub const HOST_SUBAGENTS_BYTES_MAX: usize = 512 * 1024;

pub const PATCH_BYTES_MAX: usize = 8 * 1024 * 1024;

pub const UNTRACKED_FILES_MAX: usize = 64;

pub const UNTRACKED_BYTES_MAX: usize = 128 * 1024;

pub const UNTRACKED_TOTAL_BYTES_MAX: usize = 1024 * 1024;

pub const CLIPBOARD_BYTES_MAX: usize = 1024 * 1024;

pub const PROGRAM_STATUS_RECORDS_MAX: usize = program_status::RECORDS_MAX;

const _: () = assert!(MUX_TERMINALS_MAX >= 64);
const _: () =
    assert!(LISTING_CHILDREN_BYTES_MAX + LISTING_RESUMES_BYTES_MAX < RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(LIST_RESUME_RECORDS_BYTES_MAX < RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(HOST_SUBAGENTS_BYTES_MAX * 17 < RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(UNTRACKED_BYTES_MAX <= UNTRACKED_TOTAL_BYTES_MAX);
const _: () = assert!(PATCH_BYTES_MAX + UNTRACKED_TOTAL_BYTES_MAX < RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(CLIPBOARD_BYTES_MAX > 0);
const _: () = assert!(CLIPBOARD_BYTES_MAX < RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(MUX_ENV_VARS_MAX > 0);
const _: () = assert!(MUX_ENV_NAME_BYTES_MAX > 0);
const _: () = assert!(MUX_ENV_VALUE_BYTES_MAX > 0);
const _: () = assert!(
    MUX_ENV_VARS_MAX * (MUX_ENV_NAME_BYTES_MAX + MUX_ENV_VALUE_BYTES_MAX) < RPC_MESSAGE_BYTES_MAX
);
const _: () = assert!(MUX_READ_ROWS_MAX > 0);
const _: () = assert!(MUX_READ_ROWS_MAX <= u16::MAX as u32);
const _: () = assert!(MUX_READ_ROWS_BYTES_MAX > 0);
const _: () = assert!(MUX_READ_ROWS_BYTES_MAX < RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(MUX_SCROLLBACK_ROWS_MAX <= i32::MAX as u32);

#[allow(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::large_enum_variant,
    clippy::pedantic,
    reason = "the code is generated by prost-build"
)]
pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/lune.v1.rs"));
}

#[allow(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::large_enum_variant,
    clippy::pedantic,
    reason = "the code is generated by prost-build"
)]
pub mod mux {
    pub mod v1 {
        include!(concat!(env!("OUT_DIR"), "/lune.mux.v1.rs"));
    }
}

impl v1::Agent {
    #[must_use]
    pub fn runs_in(&self) -> v1::Harness {
        v1::Harness::said(self.harness)
    }

    #[must_use]
    pub fn at_a_prompt(&self) -> bool {
        let word = self.runs_in().prompt_word();
        word.is_some_and(|word| self.entrypoint.as_deref() == Some(word))
    }

    #[must_use]
    pub fn is_finished_turn(&self) -> bool {
        agent_status::AgentStatus::of_api(self).is_finished_turn()
    }

    #[must_use]
    pub fn seat_rank(&self) -> (bool, Option<(i64, i32)>) {
        let started = self.started_at.as_ref().map(|at| (at.seconds, at.nanos));
        (!self.at_a_prompt(), started)
    }

    #[must_use]
    pub fn live_topic(&self) -> Option<&str> {
        let topic = self.topic.as_deref()?.trim();
        (!topic.is_empty()).then_some(topic)
    }

    #[must_use]
    pub fn parsed_telemetry(&self) -> Option<telemetry::AgentTelemetry> {
        self.telemetry
            .as_ref()
            .and_then(telemetry::AgentTelemetry::of_api)
    }

    #[must_use]
    pub fn custom_harness_name(&self) -> Option<&str> {
        if self.runs_in() != v1::Harness::Custom {
            return None;
        }
        self.custom_harness
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }
}

impl v1::Project {
    #[must_use]
    pub fn worktrees(&self) -> Option<&[v1::Worktree]> {
        Some(self.holds.as_ref()?.worktrees())
    }
}

impl v1::project::Holds {
    #[must_use]
    pub fn worktrees(&self) -> &[v1::Worktree] {
        match self {
            v1::project::Holds::Folder(own)
            | v1::project::Holds::Scratch(own)
            | v1::project::Holds::Visit(own) => std::slice::from_ref(own),
            v1::project::Holds::Clone(clone) => &clone.worktrees,
        }
    }
}

impl v1::Harness {
    #[must_use]
    pub fn said(said: Option<i32>) -> v1::Harness {
        match said {
            None => v1::Harness::ClaudeCode,
            Some(said) => v1::Harness::try_from(said).unwrap_or(v1::Harness::Unspecified),
        }
    }

    #[must_use]
    pub fn prompt_word(self) -> Option<&'static str> {
        match self {
            v1::Harness::ClaudeCode => Some("cli"),
            v1::Harness::Pi
            | v1::Harness::Antigravity
            | v1::Harness::Codex
            | v1::Harness::Custom => Some("tui"),
            v1::Harness::Unspecified => None,
        }
    }
}

impl v1::Name {
    #[must_use]
    pub fn given(&self) -> Option<&str> {
        let source = self.source.map(v1::NameSource::try_from);
        let given = matches!(
            source,
            None | Some(Ok(v1::NameSource::User | v1::NameSource::Peer))
        );
        Some(self.text.trim()).filter(|text| given && !text.is_empty())
    }

    #[must_use]
    pub fn auto(&self) -> Option<&str> {
        let source = self.source.map(v1::NameSource::try_from);
        let auto = matches!(source, Some(Ok(v1::NameSource::Auto)));
        let result = Some(self.text.trim()).filter(|text| auto && !text.is_empty());
        if result.is_some() {
            assert!(self.given().is_none(), "an auto name is not user-given");
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::v1::{Agent, Status, StatusRung, agent::Status as Reported};

    #[expect(
        deprecated,
        reason = "tests legacy status fallback for older PROTOCOL = 1 daemons"
    )]
    fn with_status(status: Status, rung: Option<StatusRung>) -> Agent {
        Agent {
            status: Some(Reported::KnownStatus(status.into())),
            status_rung: rung.map(Into::into),
            ..Agent::default()
        }
    }

    #[test]
    fn finished_turn_distinguishes_stopped_from_done_and_legacy_idle() {
        assert!(with_status(Status::Done, Some(StatusRung::Osc7501)).is_finished_turn());
        assert!(!with_status(Status::Stopped, Some(StatusRung::Osc7501)).is_finished_turn());
        assert!(!with_status(Status::Idle, Some(StatusRung::Osc7501)).is_finished_turn());
        assert!(with_status(Status::Idle, Some(StatusRung::Feed)).is_finished_turn());
        assert!(with_status(Status::Idle, None).is_finished_turn());
        assert!(!with_status(Status::Busy, Some(StatusRung::Osc7501)).is_finished_turn());
        assert!(!with_status(Status::Error, Some(StatusRung::Osc7501)).is_finished_turn());
    }

    #[test]
    fn ready_prefix_rejects_empty_single_byte_multiline_and_oversize_values() {
        use super::{READY_BYTES_MAX, ReadyPrefix};

        const TOO_LONG_BYTES: [u8; READY_BYTES_MAX] = [b'x'; READY_BYTES_MAX];

        assert_eq!(ReadyPrefix::try_new(""), None);
        assert_eq!(ReadyPrefix::try_new("x"), None);
        assert_eq!(ReadyPrefix::try_new("ok\n"), None);
        assert_eq!(ReadyPrefix::try_new("ok\r"), None);
        let too_long = std::str::from_utf8(&TOO_LONG_BYTES).expect("ascii bytes are utf-8");
        assert_eq!(ReadyPrefix::try_new(too_long), None);
        let valid = ReadyPrefix::try_new("luned: listening on ").expect("valid prefix");
        assert_eq!(valid.as_str(), "luned: listening on ");
    }

    #[test]
    fn name_distinguishes_given_from_auto_and_other_sources() {
        use super::v1::{Name, NameSource};

        let named = |text: &str, source: Option<NameSource>| Name {
            text: text.to_owned(),
            source: source.map(Into::into),
        };
        assert_eq!(named("  fold  ", None).given(), Some("fold"));
        assert_eq!(named("fold", Some(NameSource::User)).given(), Some("fold"));
        assert_eq!(named("fold", Some(NameSource::Peer)).given(), Some("fold"));
        assert_eq!(named("   ", Some(NameSource::User)).given(), None);
        assert_eq!(named("fold", Some(NameSource::Auto)).given(), None);
        assert_eq!(named("fold", Some(NameSource::Derived)).given(), None);

        assert_eq!(
            named("  Feature parity  ", Some(NameSource::Auto)).auto(),
            Some("Feature parity")
        );
        assert_eq!(named("   ", Some(NameSource::Auto)).auto(), None);
        assert_eq!(named("fold", None).auto(), None);
        assert_eq!(named("fold", Some(NameSource::User)).auto(), None);
        assert_eq!(named("fold", Some(NameSource::Derived)).auto(), None);
        let unknown = Name {
            text: "fold".to_owned(),
            source: Some(99),
        };
        assert_eq!(unknown.given(), None);
        assert_eq!(unknown.auto(), None);
    }

    #[test]
    fn agent_live_topic_trims_and_ignores_blank_wire_values() {
        let with_topic = |topic: Option<&str>| Agent {
            topic: topic.map(str::to_owned),
            ..Agent::default()
        };
        assert_eq!(with_topic(None).live_topic(), None);
        assert_eq!(with_topic(Some("")).live_topic(), None);
        assert_eq!(with_topic(Some("   \n\t  ")).live_topic(), None);
        assert_eq!(
            with_topic(Some("  View tabs  ")).live_topic(),
            Some("View tabs")
        );
    }
}
