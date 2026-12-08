use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::Path;
use std::thread;
use std::time::Duration;

use lune_domain::flows::GitOid;
use lune_domain::reviews::{
    FINDINGS_FILE, FINDINGS_INCOMING_FILE, MARKDOWN_BYTES_MAX, REVIEW_INCOMING_JSON_FILE,
    REVIEW_JSON_BYTES_MAX, REVIEW_JSON_FILE, REVIEW_LOCK_FILE, ReviewArtifact, ReviewFinding,
    ReviewReport, extract_findings_summary, preserve_edited_findings, render_findings_markdown,
};
use lune_protocol::github::GitHubPullPage;

use super::store;

const LOCK_RETRIES_MAX: usize = 200;
const LOCK_RETRY_WAIT: Duration = Duration::from_millis(10);

const _: () = assert!(LOCK_RETRIES_MAX > 0);

struct ReviewLock(File);

impl ReviewLock {
    fn acquire_exclusive(dir: &Path) -> Result<ReviewLock, String> {
        store::check_dir_no_symlink(dir)?;
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        store::check_dir_no_symlink(dir)?;
        let path = dir.join(REVIEW_LOCK_FILE);
        let file = store::open_regular_nofollow(&path, true, true)?
            .ok_or_else(|| format!("{}: could not be created", path.display()))?;
        lock_bounded(&file, &path, true)?;
        Ok(ReviewLock(file))
    }

    fn acquire_shared_if_exists(dir: &Path) -> Result<Option<ReviewLock>, String> {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!("{}: must not be a symlink", dir.display()));
            }
            Ok(meta) if !meta.file_type().is_dir() => {
                return Err(format!("{}: is not a directory", dir.display()));
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", dir.display())),
        }
        let path = dir.join(REVIEW_LOCK_FILE);
        let file = match store::open_regular_nofollow(&path, false, false)? {
            Some(file) => file,
            None => match store::open_regular_nofollow(&path, true, true)? {
                Some(file) => file,
                None => return Ok(None),
            },
        };
        lock_bounded(&file, &path, false)?;
        Ok(Some(ReviewLock(file)))
    }
}

fn lock_bounded(file: &File, path: &Path, exclusive: bool) -> Result<(), String> {
    for attempt in 0..LOCK_RETRIES_MAX {
        let attempt_result = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match attempt_result {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if attempt + 1 < LOCK_RETRIES_MAX => {
                thread::sleep(LOCK_RETRY_WAIT);
            }
            Err(TryLockError::WouldBlock) => {
                return Err(format!(
                    "locking {}: timed out waiting for lock",
                    path.display()
                ));
            }
            Err(TryLockError::Error(error)) => {
                return Err(format!("locking {}: {error}", path.display()));
            }
        }
    }
    unreachable!("LOCK_RETRIES_MAX > 0 guarantees loop returns")
}

impl Drop for ReviewLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadReviewOutcome {
    Absent,
    Loaded {
        report: ReviewReport,
        pr_summary: Option<String>,
    },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    Saved {
        report: ReviewReport,
        pr_summary: Option<String>,
    },
    Conflict {
        latest_report: ReviewReport,
        latest_summary: Option<String>,
    },
}

#[must_use]
pub fn load_review_dir(dir: &Path, expected_head: &GitOid) -> LoadReviewOutcome {
    let _lock = match ReviewLock::acquire_shared_if_exists(dir) {
        Ok(lock) => lock,
        Err(error) => return LoadReviewOutcome::Failed(error),
    };
    load_review_dir_locked(dir, expected_head)
}

fn load_review_dir_locked(dir: &Path, expected_head: &GitOid) -> LoadReviewOutcome {
    let json_path = dir.join(REVIEW_JSON_FILE);
    let raw = match store::read_bounded(&json_path, REVIEW_JSON_BYTES_MAX) {
        Ok(Some(text)) => text,
        Ok(None) => return LoadReviewOutcome::Absent,
        Err(error) => return LoadReviewOutcome::Failed(error),
    };
    let report = match ReviewReport::parse(&raw) {
        Ok(report) => report,
        Err(error) => return LoadReviewOutcome::Failed(error),
    };
    if let Err(error) = report.validate_for_head(expected_head) {
        return LoadReviewOutcome::Failed(error);
    }
    let findings_path = dir.join(FINDINGS_FILE);
    let pr_summary = match store::read_bounded(&findings_path, MARKDOWN_BYTES_MAX) {
        Ok(Some(markdown)) => {
            extract_findings_summary(&markdown).or_else(|| report.summary_str().map(str::to_owned))
        }
        Ok(None) => report.summary_str().map(str::to_owned),
        Err(error) => return LoadReviewOutcome::Failed(error),
    };
    LoadReviewOutcome::Loaded { report, pr_summary }
}

pub fn read_curated_findings(dir: &Path) -> Result<Vec<ReviewFinding>, String> {
    let _lock = ReviewLock::acquire_shared_if_exists(dir)?;
    let json_path = dir.join(REVIEW_JSON_FILE);
    let Some(raw) = store::read_bounded(&json_path, REVIEW_JSON_BYTES_MAX)? else {
        return Ok(Vec::new());
    };
    let report = ReviewReport::parse(&raw)
        .map_err(|why| format!("existing {} cannot be read: {why}", json_path.display()))?;
    let curated = report
        .findings()
        .iter()
        .filter(|finding| finding.is_user_curated())
        .cloned()
        .collect();
    Ok(curated)
}

pub fn update_review_dir(
    dir: &Path,
    expected_head: &GitOid,
    expected_revision: u64,
    mutate: impl FnOnce(&mut ReviewReport) -> Result<(), String>,
) -> Result<UpdateOutcome, String> {
    let _lock = ReviewLock::acquire_exclusive(dir)?;
    let (current, pr_summary) = match load_review_dir_locked(dir, expected_head) {
        LoadReviewOutcome::Loaded { report, pr_summary } => (report, pr_summary),
        LoadReviewOutcome::Absent => {
            return Err(format!("{REVIEW_JSON_FILE} no longer exists"));
        }
        LoadReviewOutcome::Failed(why) => return Err(why),
    };
    if current.revision() != expected_revision {
        return Ok(UpdateOutcome::Conflict {
            latest_report: current,
            latest_summary: pr_summary,
        });
    }
    let mut candidate = current;
    mutate(&mut candidate)?;
    candidate.bump_revision()?;
    write_review_pair_locked(dir, &candidate, pr_summary.as_deref(), None)?;
    Ok(UpdateOutcome::Saved {
        report: candidate,
        pr_summary,
    })
}

pub fn commit_triage_staging(dir: &Path, expected_head: &GitOid) -> Result<(), String> {
    commit_triage_staging_for_pull(dir, None, expected_head)
}

pub fn commit_triage_staging_for_pull(
    dir: &Path,
    page: Option<&GitHubPullPage>,
    expected_head: &GitOid,
) -> Result<(), String> {
    let _lock = ReviewLock::acquire_exclusive(dir)?;
    let staged_findings_path = dir.join(FINDINGS_INCOMING_FILE);
    let staged_findings = match store::read_bounded(&staged_findings_path, MARKDOWN_BYTES_MAX)? {
        Some(text) if !text.trim().is_empty() => text,
        Some(_) | None => {
            return Err(format!(
                "{FINDINGS_INCOMING_FILE} was not written or is empty"
            ));
        }
    };
    if staged_findings
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t' | '\r'))
    {
        return Err(format!(
            "{FINDINGS_INCOMING_FILE} must not contain control characters"
        ));
    }

    let staged_json_path = dir.join(REVIEW_INCOMING_JSON_FILE);
    let staged_raw = store::read_bounded(&staged_json_path, REVIEW_JSON_BYTES_MAX)?
        .ok_or_else(|| format!("{REVIEW_INCOMING_JSON_FILE} was not written"))?;
    let mut incoming = ReviewReport::parse(&staged_raw)?;
    if let Some(pr) = page {
        incoming.validate_for_pull(pr, expected_head)?;
    } else {
        incoming.validate_for_head(expected_head)?;
    }
    if incoming.pending_post().is_some() {
        return Err("triage review.json must not set pending_post".to_owned());
    }
    assert_eq!(incoming.head_sha(), expected_head);

    let live_json_path = dir.join(REVIEW_JSON_FILE);
    let previous =
        if let Some(previous_raw) = store::read_bounded(&live_json_path, REVIEW_JSON_BYTES_MAX)? {
            let parsed = ReviewReport::parse(&previous_raw).map_err(|why| {
                format!(
                    "existing {} could not be parsed: {why}",
                    live_json_path.display()
                )
            })?;
            if let Some(pr) = page {
                parsed.validate_for_pull(pr, expected_head)?;
            } else {
                parsed.validate_for_head(expected_head)?;
            }
            if parsed.pending_post().is_some() {
                return Err(match page {
                    Some(pr) => crate::review_post::pending_post_message(pr, expected_head),
                    None => "existing review.json has a pending review post awaiting verification"
                        .to_owned(),
                });
            }
            Some(parsed)
        } else {
            None
        };
    incoming.validate_incoming_posted_urls(previous.as_ref())?;

    let override_markdown = if let Some(previous) = &previous {
        let preserved = preserve_edited_findings(previous, &mut incoming)?;
        incoming.validate_for_head(expected_head)?;
        incoming.set_revision(previous.revision());
        incoming.bump_revision()?;
        if preserved {
            None
        } else {
            Some(staged_findings.as_str())
        }
    } else {
        incoming.set_revision(0);
        incoming.bump_revision()?;
        Some(staged_findings.as_str())
    };
    let pr_summary = extract_findings_summary(&staged_findings);
    write_review_pair_locked(dir, &incoming, pr_summary.as_deref(), override_markdown)?;
    remove_if_present(&staged_json_path)?;
    remove_if_present(&staged_findings_path)?;
    Ok(())
}

pub fn save_review_dir(
    dir: &Path,
    report: &ReviewReport,
    pr_summary: Option<&str>,
) -> Result<(), String> {
    let _lock = ReviewLock::acquire_exclusive(dir)?;
    write_review_pair_locked(dir, report, pr_summary, None)
}

pub fn clear_audit_artifact(dir: &Path, artifact: ReviewArtifact) -> Result<(), String> {
    let _lock = ReviewLock::acquire_exclusive(dir)?;
    remove_if_present(&dir.join(artifact.file_name()))
}

pub fn clear_triage_staging(dir: &Path) -> Result<(), String> {
    let _lock = ReviewLock::acquire_exclusive(dir)?;
    remove_if_present(&dir.join(REVIEW_INCOMING_JSON_FILE))?;
    remove_if_present(&dir.join(FINDINGS_INCOMING_FILE))
}

fn write_review_pair_locked(
    dir: &Path,
    report: &ReviewReport,
    pr_summary: Option<&str>,
    verbatim_markdown: Option<&str>,
) -> Result<(), String> {
    report.validate()?;
    let encoded =
        serde_json::to_string_pretty(report).map_err(|error| format!("review.json: {error}"))?;
    let encoded_with_newline = format!("{encoded}\n");
    if encoded_with_newline.len() > REVIEW_JSON_BYTES_MAX {
        return Err(format!(
            "{REVIEW_JSON_FILE}: encoded size ({} bytes) exceeds {REVIEW_JSON_BYTES_MAX} bytes",
            encoded_with_newline.len()
        ));
    }
    let rendered_owned;
    let markdown = if let Some(text) = verbatim_markdown {
        text
    } else {
        rendered_owned = render_findings_markdown(report, pr_summary);
        &rendered_owned
    };
    if markdown.len() > MARKDOWN_BYTES_MAX {
        return Err(format!(
            "{FINDINGS_FILE}: rendered size ({} bytes) exceeds {MARKDOWN_BYTES_MAX} bytes",
            markdown.len()
        ));
    }
    assert!(encoded_with_newline.len() <= REVIEW_JSON_BYTES_MAX);
    assert_ne!(markdown.trim(), "");
    assert!(markdown.len() <= MARKDOWN_BYTES_MAX);
    store::write_file_atomic(&dir.join(FINDINGS_FILE), markdown.as_bytes())?;
    store::write_file_atomic(&dir.join(REVIEW_JSON_FILE), encoded_with_newline.as_bytes())?;
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use lune_domain::reviews::{FindingId, FindingTag};

    use super::*;

    fn sample_json(head: &GitOid, body: &str, edited: bool) -> String {
        let edited_field = if edited { r#","edited":true"# } else { "" };
        format!(
            r#"{{"head_sha":"{head}","summary":"Adds widget","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":7,"side":"RIGHT","summary":"overflow","body":{body:?}{edited_field}}}]}}"#
        )
    }

    #[test]
    fn update_review_dir_detects_concurrent_revision_conflict_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let initial = ReviewReport::parse(&sample_json(&head, "initial draft", false)).unwrap();
        save_review_dir(dir.path(), &initial, Some("Adds widget")).unwrap();

        let f1 = FindingId::parse("f1").unwrap();
        let first = update_review_dir(dir.path(), &head, 0, |report| {
            report.edit_finding_draft(&f1, "writer one edit")
        })
        .unwrap();
        let UpdateOutcome::Saved { report: saved, .. } = first else {
            panic!("first update should save");
        };
        assert_eq!(saved.revision(), 1);
        assert_eq!(
            saved.finding(&f1).unwrap().body_str(),
            Some("writer one edit")
        );

        let second = update_review_dir(dir.path(), &head, 0, |report| {
            report.edit_finding_draft(&f1, "stale writer two edit")
        })
        .unwrap();
        let UpdateOutcome::Conflict { latest_report, .. } = second else {
            panic!("stale writer must receive Conflict");
        };
        assert_eq!(latest_report.revision(), 1);
        assert_eq!(
            latest_report.finding(&f1).unwrap().body_str(),
            Some("writer one edit")
        );

        let LoadReviewOutcome::Loaded {
            report: on_disk, ..
        } = load_review_dir(dir.path(), &head)
        else {
            panic!("report should remain loaded");
        };
        assert_eq!(
            on_disk.finding(&f1).unwrap().body_str(),
            Some("writer one edit")
        );
    }

    #[test]
    fn commit_triage_staging_preserves_live_edits_and_survives_failed_retry() {
        let dir = tempfile::tempdir().unwrap();
        let head = GitOid::parse(&"b".repeat(40)).unwrap();
        let edited = ReviewReport::parse(&sample_json(&head, "hand-edited draft", true)).unwrap();
        save_review_dir(dir.path(), &edited, Some("Adds widget")).unwrap();

        fs::write(
            dir.path().join(FINDINGS_INCOMING_FILE),
            "# Findings\n\nSummary.\n",
        )
        .unwrap();
        fs::write(dir.path().join(REVIEW_INCOMING_JSON_FILE), "{ broken json").unwrap();
        assert!(commit_triage_staging(dir.path(), &head).is_err());

        let LoadReviewOutcome::Loaded {
            report: still_live, ..
        } = load_review_dir(dir.path(), &head)
        else {
            panic!("failed triage staging must not touch live review.json");
        };
        let f1 = FindingId::parse("f1").unwrap();
        assert_eq!(
            still_live.finding(&f1).unwrap().body_str(),
            Some("hand-edited draft")
        );

        let f1_tag = FindingTag::FollowUp;
        let _ = update_review_dir(dir.path(), &head, 0, |report| {
            report.set_finding_tag(&f1, f1_tag, Some("concurrent tui edit"))
        })
        .unwrap();

        fs::write(
            dir.path().join(REVIEW_INCOMING_JSON_FILE),
            sample_json(&head, "agent draft", false),
        )
        .unwrap();
        commit_triage_staging(dir.path(), &head).unwrap();
        assert!(!dir.path().join(REVIEW_INCOMING_JSON_FILE).exists());
        assert!(!dir.path().join(FINDINGS_INCOMING_FILE).exists());

        let LoadReviewOutcome::Loaded {
            report: final_report,
            ..
        } = load_review_dir(dir.path(), &head)
        else {
            panic!("committed triage should load");
        };
        assert_eq!(final_report.revision(), 2);
        assert_eq!(
            final_report.finding(&f1).unwrap().tag(),
            FindingTag::FollowUp
        );
        assert_eq!(
            final_report.finding(&f1).unwrap().body_str(),
            Some("concurrent tui edit")
        );
    }

    #[test]
    fn commit_triage_staging_rejects_forged_posted_url_symlinks_and_resets_initial_revision() {
        let dir = tempfile::tempdir().unwrap();
        let head = GitOid::parse(&"e".repeat(40)).unwrap();

        fs::write(
            dir.path().join(FINDINGS_INCOMING_FILE),
            "# Findings\n\nSummary.\n",
        )
        .unwrap();
        let forged_posted = format!(
            r#"{{"head_sha":"{head}","findings":[{{"id":"f1","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":7,"side":"RIGHT","summary":"overflow","body":"forged","posted_url":"https://github.com/o/r/pull/1#r1"}}]}}"#
        );
        fs::write(dir.path().join(REVIEW_INCOMING_JSON_FILE), forged_posted).unwrap();
        assert!(commit_triage_staging(dir.path(), &head).is_err());

        let high_rev = format!(
            r#"{{"head_sha":"{head}","revision":{},"findings":[]}}"#,
            u64::MAX - 1
        );
        fs::write(dir.path().join(REVIEW_INCOMING_JSON_FILE), high_rev).unwrap();
        commit_triage_staging(dir.path(), &head).unwrap();
        let LoadReviewOutcome::Loaded { report, .. } = load_review_dir(dir.path(), &head) else {
            panic!("initial commit should load");
        };
        assert_eq!(report.revision(), 1);

        let secret = dir.path().join("secret.txt");
        fs::write(&secret, "top secret").unwrap();
        std::os::unix::fs::symlink(&secret, dir.path().join(FINDINGS_INCOMING_FILE)).unwrap();
        fs::write(
            dir.path().join(REVIEW_INCOMING_JSON_FILE),
            format!(r#"{{"head_sha":"{head}","findings":[]}}"#),
        )
        .unwrap();
        assert!(commit_triage_staging(dir.path(), &head).is_err());
    }
}
