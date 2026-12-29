use std::path::Path;

use lune_domain::agent::Harness;
use lune_domain::projects::{Dir, LINE_BYTES_MAX, PATH_BYTES_MAX};
use luned::api::KeepHandoffResponse;
use luned::checks::PullPage;
use luned::transcripts::{SessionId, one_line};

use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::menu::MenuId;
use crate::reach::{self, Luned};

const NOTICE_CHARS_MAX: usize = 240;

const _: () = assert!(NOTICE_CHARS_MAX > 0);
const _: () = assert!(NOTICE_CHARS_MAX < LINE_BYTES_MAX);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffOutcome {
    Transcript {
        turns_included: u32,
        turns_omitted: u32,
    },
    Fallback {
        notice: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptHandoff {
    path: String,
    pub estimated_tokens: u32,
    pub findings_included: u32,
    pub outcome: HandoffOutcome,
}

impl KeptHandoff {
    pub fn of_api(response: KeepHandoffResponse) -> Result<Self, String> {
        let path = parse_kept_path(response.path)?;
        let outcome = if response.has_transcript {
            HandoffOutcome::Transcript {
                turns_included: response.turns_included,
                turns_omitted: response.turns_omitted,
            }
        } else {
            let notice = response.notice.and_then(|raw| sanitize_notice(&raw));
            HandoffOutcome::Fallback { notice }
        };
        Ok(Self {
            path,
            estimated_tokens: response.estimated_tokens,
            findings_included: response.findings_included,
            outcome,
        })
    }

    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }
}

fn parse_kept_path(path: String) -> Result<String, String> {
    if !path.starts_with('/') {
        return Err(format!("luned kept the handoff at \"{path}\""));
    }
    if path.len() > PATH_BYTES_MAX {
        return Err(format!(
            "luned kept a handoff path longer than {PATH_BYTES_MAX} bytes"
        ));
    }
    if path.chars().any(char::is_control) {
        return Err("luned kept a handoff path with control characters".to_owned());
    }
    Ok(path)
}

fn sanitize_notice(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = one_line(&cleaned, NOTICE_CHARS_MAX);
    (!trimmed.is_empty()).then_some(trimmed)
}

#[must_use]
pub fn compact_prompt(kept: &KeptHandoff) -> String {
    format!(
        "Continue this coding task from the handoff bundle at {}.",
        kept.path()
    )
}

#[must_use]
pub fn prompt(kept: &KeptHandoff) -> String {
    let base = match &kept.outcome {
        HandoffOutcome::Transcript { .. } => format!(
            "Continue this coding task from the handoff bundle at {}. Read that file first for \
             the original request, recent turns, and any open review findings.",
            kept.path()
        ),
        HandoffOutcome::Fallback {
            notice: Some(notice),
        } => format!(
            "Continue this coding task in this worktree. Handoff metadata is at {}. \
             Note: {notice}",
            kept.path()
        ),
        HandoffOutcome::Fallback { notice: None } => format!(
            "Continue this coding task in this worktree. Handoff metadata is at {}.",
            kept.path()
        ),
    };
    if base.len() <= LINE_BYTES_MAX.saturating_sub(256) {
        return base;
    }
    compact_prompt(kept)
}

pub struct HandoffRequest {
    pub menu: MenuId,
    pub on: Machine,
    pub source_harness: Option<Harness>,
    pub session_id: Option<SessionId>,
    pub cwd: Dir,
    pub pr_page: Option<PullPage>,
}

pub fn keep(request: HandoffRequest, luned: &Path, events: &Events) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let luned = luned.to_owned();
    let HandoffRequest {
        menu,
        on,
        source_harness,
        session_id,
        cwd,
        pr_page,
    } = request;
    slot.run_due(
        events,
        move |handoff| Event::Handoff { menu, handoff },
        move |due| {
            let result = Luned::at(&luned, &on, reach::ANSWER).and_then(|mut client| {
                client.keep_handoff(source_harness, session_id.as_ref(), &cwd, pr_page.as_ref())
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
        let kept = KeptHandoff::of_api(KeepHandoffResponse {
            path: "/tmp/lune/handoffs/123-1-0.md".to_owned(),
            estimated_tokens: 420,
            turns_included: 6,
            turns_omitted: 0,
            findings_included: 1,
            has_transcript: true,
            notice: None,
        })
        .unwrap();
        let text = prompt(&kept);
        assert!(text.contains("/tmp/lune/handoffs/123-1-0.md"));
        assert!(text.len() < LINE_BYTES_MAX);
    }

    #[test]
    fn prompt_without_transcript_includes_fallback_notice() {
        let kept = KeptHandoff::of_api(KeepHandoffResponse {
            path: "/tmp/lune/handoffs/123-1-1.md".to_owned(),
            estimated_tokens: 40,
            turns_included: 0,
            turns_omitted: 0,
            findings_included: 0,
            has_transcript: false,
            notice: Some("No transcript file found yet.\nCheck logs.".to_owned()),
        })
        .unwrap();
        let text = prompt(&kept);
        assert!(text.contains("/tmp/lune/handoffs/123-1-1.md"));
        assert!(text.contains("No transcript file found yet. Check logs."));
        assert!(!text.contains('\n'));
        assert!(text.len() < LINE_BYTES_MAX);
    }

    #[test]
    fn of_api_rejects_relative_and_control_character_paths() {
        let relative = KeptHandoff::of_api(KeepHandoffResponse {
            path: "relative/handoff.md".to_owned(),
            ..KeepHandoffResponse::default()
        });
        assert!(relative.is_err());

        let with_nul = KeptHandoff::of_api(KeepHandoffResponse {
            path: "/tmp/lune/handoffs/bad\0.md".to_owned(),
            ..KeepHandoffResponse::default()
        });
        assert!(with_nul.is_err());
    }
}
