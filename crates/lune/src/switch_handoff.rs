use std::path::Path;

use lune_domain::agent::Harness;
use lune_domain::projects::{Dir, LINE_BYTES_MAX};
use luned::api::KeepHandoffResponse;

use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::menu::MenuId;
use crate::reach::{self, Luned};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptHandoff {
    pub path: String,
    pub estimated_tokens: u32,
    pub turns_included: u32,
    pub turns_omitted: u32,
    pub findings_included: u32,
    pub has_transcript: bool,
    pub notice: Option<String>,
}

impl KeptHandoff {
    #[must_use]
    pub fn of_api(response: KeepHandoffResponse) -> Self {
        Self {
            path: response.path,
            estimated_tokens: response.estimated_tokens,
            turns_included: response.turns_included,
            turns_omitted: response.turns_omitted,
            findings_included: response.findings_included,
            has_transcript: response.has_transcript,
            notice: response.notice,
        }
    }
}

#[must_use]
pub fn prompt(kept: &KeptHandoff) -> String {
    let base = if kept.has_transcript {
        format!(
            "Continue this coding task from the handoff bundle at {}. Read that file first for \
             the original request, recent turns, and any open review findings.",
            kept.path
        )
    } else {
        match kept.notice.as_deref() {
            Some(notice) => format!(
                "Continue this coding task in this worktree. Handoff metadata is at {}. \
                 Note: {notice}",
                kept.path
            ),
            None => format!(
                "Continue this coding task in this worktree. Handoff metadata is at {}.",
                kept.path
            ),
        }
    };
    if base.len() <= LINE_BYTES_MAX.saturating_sub(256) {
        return base;
    }
    format!(
        "Continue this coding task from the handoff bundle at {}.",
        kept.path
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "handoff RPC dispatch carries routing, source agent, and worktree context"
)]
pub fn keep(
    menu: MenuId,
    on: Machine,
    source_harness: Option<Harness>,
    session_id: Option<String>,
    cwd: Dir,
    pr_url: Option<String>,
    luned: &Path,
    events: &Events,
) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let luned = luned.to_owned();
    slot.run_due(
        events,
        move |handoff| Event::Handoff { menu, handoff },
        move |due| {
            let result = Luned::at(&luned, &on, reach::ANSWER).and_then(|mut client| {
                client.keep_handoff(source_harness, session_id, &cwd, pr_url)
            });
            due.pay(result);
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_with_transcript_points_to_kept_file_within_line_limit() {
        let kept = KeptHandoff {
            path: "/tmp/lune/handoffs/123-1-0.md".to_owned(),
            estimated_tokens: 420,
            turns_included: 6,
            turns_omitted: 0,
            findings_included: 1,
            has_transcript: true,
            notice: None,
        };
        let text = prompt(&kept);
        assert!(text.contains("/tmp/lune/handoffs/123-1-0.md"));
        assert!(text.len() < LINE_BYTES_MAX);
    }

    #[test]
    fn prompt_without_transcript_includes_fallback_notice() {
        let kept = KeptHandoff {
            path: "/tmp/lune/handoffs/123-1-1.md".to_owned(),
            estimated_tokens: 40,
            turns_included: 0,
            turns_omitted: 0,
            findings_included: 0,
            has_transcript: false,
            notice: Some("No transcript file found yet.".to_owned()),
        };
        let text = prompt(&kept);
        assert!(text.contains("/tmp/lune/handoffs/123-1-1.md"));
        assert!(text.contains("No transcript file found yet."));
        assert!(text.len() < LINE_BYTES_MAX);
    }
}
