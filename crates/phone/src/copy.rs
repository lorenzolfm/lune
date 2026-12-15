use lune_protocol::copy::{CatalogEntry, CopyMessage, PaneState, ServiceState, WorktreeOp, format};

use crate::unanswered::Unanswered;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CopyKey {
    TerminalEnded,
    TerminalReconnecting,
    ProjectUnavailable,
    AgentUnavailable,
    WorktreesUnavailable,
    ActionFailedTitle,
    WorktreeShellOpened,
    ServiceUnavailable,
}

impl CopyKey {
    #[must_use]
    pub const fn entry(self) -> CatalogEntry {
        match self {
            CopyKey::TerminalEnded => CatalogEntry::Pane(PaneState::SessionEnded),
            CopyKey::TerminalReconnecting => CatalogEntry::Pane(PaneState::Reconnecting),
            CopyKey::ProjectUnavailable => CatalogEntry::Service(ServiceState::ProjectUnavailable),
            CopyKey::AgentUnavailable => CatalogEntry::Service(ServiceState::AgentUnavailable),
            CopyKey::WorktreesUnavailable => {
                CatalogEntry::Service(ServiceState::WorktreesUnavailable)
            }
            CopyKey::ActionFailedTitle => CatalogEntry::Service(ServiceState::ActionFailedTitle),
            CopyKey::WorktreeShellOpened => CatalogEntry::Worktree(WorktreeOp::ShellOpened),
            CopyKey::ServiceUnavailable => CatalogEntry::Service(ServiceState::Unreachable),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FormattedCopy {
    pub summary: String,
    pub hint: String,
    pub message: String,
}

impl From<CopyMessage> for FormattedCopy {
    fn from(copy: CopyMessage) -> Self {
        let message = copy.render();
        Self {
            summary: copy.summary().to_owned(),
            hint: copy.hint().to_owned(),
            message,
        }
    }
}

#[uniffi::export]
#[must_use]
pub fn copy_text(key: CopyKey) -> FormattedCopy {
    FormattedCopy::from(format(key.entry()))
}

#[uniffi::export]
#[must_use]
pub fn unanswered_message(error: Unanswered) -> String {
    match error {
        Unanswered::Refused { why } | Unanswered::InDoubt { why } => why.summary,
    }
}

#[cfg(test)]
mod tests {
    use lune_protocol::copy::{has_banned_term, has_debug_braces};

    use super::*;

    #[test]
    fn every_phone_copy_key_is_plain_and_jargon_free() {
        let keys = [
            CopyKey::TerminalEnded,
            CopyKey::TerminalReconnecting,
            CopyKey::ProjectUnavailable,
            CopyKey::AgentUnavailable,
            CopyKey::WorktreesUnavailable,
            CopyKey::ActionFailedTitle,
            CopyKey::WorktreeShellOpened,
            CopyKey::ServiceUnavailable,
        ];
        for key in keys {
            let formatted = copy_text(key);
            assert!(!formatted.summary.trim().is_empty(), "{key:?}");
            assert!(!formatted.hint.trim().is_empty(), "{key:?}");
            assert!(!formatted.message.trim().is_empty(), "{key:?}");
            assert_eq!(has_banned_term(&formatted.message), None, "{key:?}");
            assert!(!has_debug_braces(&formatted.message), "{key:?}");
        }
    }
}
