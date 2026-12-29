#[cfg(test)]
use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs::{self, File, Metadata, TryLockError};
use std::io::ErrorKind;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use lune_domain::flows::GitOid;
use lune_domain::reviews::{
    FINDINGS_FILE, FINDINGS_INCOMING_FILE, FIX_OUTCOMES_INCOMING_FILE, FindingId, FixOutcome,
    FixOutcomesReport, IssueLink, MARKDOWN_BYTES_MAX, REVIEW_INCOMING_JSON_FILE,
    REVIEW_JSON_BYTES_MAX, REVIEW_JSON_FILE, REVIEW_LOCK_FILE, REVIEWS_DIR, ReviewFinding,
    ReviewMode, ReviewReport, ReviewStage, extract_findings_summary, pr_reviews_dir,
    preserve_edited_findings, render_findings_markdown,
};
use lune_protocol::github::GitHubPullPage;

use super::store;
use crate::stamp::FileStamp;

const LOCK_RETRIES_MAX: usize = 200;
const LOCK_RETRY_WAIT: Duration = Duration::from_millis(10);
pub const SAVED_REVIEWS_MAX: usize = 512;
const DIR_ENTRIES_SCAN_MAX: usize = 1024;
const DIRS_SCANNED_MAX: usize = 2048;
const STATE_DIRS_CACHED_MAX: usize = 64;

const _: () = assert!(LOCK_RETRIES_MAX > 0);
const _: () = assert!(SAVED_REVIEWS_MAX > 0);
const _: () = assert!(DIR_ENTRIES_SCAN_MAX > 0);
const _: () = assert!(DIRS_SCANNED_MAX > 0);
const _: () = assert!(STATE_DIRS_CACHED_MAX > 0);

#[cfg(test)]
thread_local! {
    static TEST_LOCK_OPENS: Cell<usize> = const { Cell::new(0) };
    static TEST_REPORT_PARSES: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReviewDirStamp {
    json: FileStamp,
    findings: Option<FileStamp>,
}

struct ReviewDirStat {
    modified: SystemTime,
    stamp: ReviewDirStamp,
}

#[derive(Clone, Debug)]
struct CachedReview {
    stamp: ReviewDirStamp,
    saved: Arc<SavedReview>,
}

#[derive(Default)]
struct StateDirCache {
    entries: HashMap<PathBuf, CachedReview>,
    last_used: u64,
}

#[derive(Default)]
struct ReviewMetadataCache {
    by_state_dir: HashMap<PathBuf, StateDirCache>,
    clock: u64,
}

impl ReviewMetadataCache {
    fn snapshot(&mut self, state_dir: &Path) -> HashMap<PathBuf, CachedReview> {
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;
        match self.by_state_dir.get_mut(state_dir) {
            Some(bucket) => {
                bucket.last_used = tick;
                bucket.entries.clone()
            }
            None => HashMap::new(),
        }
    }

    fn replace(&mut self, state_dir: &Path, entries: HashMap<PathBuf, CachedReview>) {
        assert!(entries.len() <= SAVED_REVIEWS_MAX);
        if entries.is_empty() {
            let _ = self.by_state_dir.remove(state_dir);
            return;
        }
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;
        if !self.by_state_dir.contains_key(state_dir)
            && self.by_state_dir.len() >= STATE_DIRS_CACHED_MAX
            && let Some(oldest) = self
                .by_state_dir
                .iter()
                .min_by_key(|(_, bucket)| bucket.last_used)
                .map(|(key, _)| key.clone())
        {
            let _ = self.by_state_dir.remove(&oldest);
        }
        let _ = self.by_state_dir.insert(
            state_dir.to_path_buf(),
            StateDirCache {
                entries,
                last_used: tick,
            },
        );
        assert!(self.by_state_dir.len() <= STATE_DIRS_CACHED_MAX);
    }
}

fn review_cache() -> &'static Mutex<ReviewMetadataCache> {
    static CACHE: LazyLock<Mutex<ReviewMetadataCache>> =
        LazyLock::new(|| Mutex::new(ReviewMetadataCache::default()));
    &CACHE
}

fn stat_regular_file(path: &Path) -> Result<Option<Metadata>, ()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(Some(meta)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Ok(_) | Err(_) => Err(()),
    }
}

fn modified_of(meta: &Metadata) -> SystemTime {
    meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)
}

fn stat_review_dir(sha_dir: &Path) -> Option<ReviewDirStat> {
    let json = stat_regular_file(&sha_dir.join(REVIEW_JSON_FILE)).ok()??;
    let findings = stat_regular_file(&sha_dir.join(FINDINGS_FILE)).ok()?;
    Some(ReviewDirStat {
        modified: modified_of(&json),
        stamp: ReviewDirStamp {
            json: FileStamp::of(&json),
            findings: findings.as_ref().map(FileStamp::of),
        },
    })
}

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
        #[cfg(test)]
        TEST_LOCK_OPENS.with(|count| count.set(count.get() + 1));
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
        report: Box<ReviewReport>,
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
    #[cfg(test)]
    TEST_REPORT_PARSES.with(|count| count.set(count.get() + 1));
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
    LoadReviewOutcome::Loaded {
        report: Box::new(report),
        pr_summary,
    }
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
        LoadReviewOutcome::Loaded { report, pr_summary } => (*report, pr_summary),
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SavedReviewCounts {
    pub total: usize,
    pub picked: usize,
    pub fixed: usize,
    pub posted: usize,
    pub filed: usize,
}

impl SavedReviewCounts {
    #[must_use]
    pub fn of(report: &ReviewReport) -> SavedReviewCounts {
        let mut counts = SavedReviewCounts {
            total: report.findings().len(),
            ..SavedReviewCounts::default()
        };
        for finding in report.findings() {
            if finding.is_picked() {
                counts.picked += 1;
            }
            if finding.is_fixed() {
                counts.fixed += 1;
            }
            if finding.is_posted() {
                counts.posted += 1;
            }
            if finding.is_filed() {
                counts.filed += 1;
            }
        }
        counts
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedReview {
    pub pr: GitHubPullPage,
    pub head_sha: GitOid,
    pub dir: PathBuf,
    pub mode: ReviewMode,
    pub summary: Option<String>,
    pub modified: SystemTime,
    pub counts: SavedReviewCounts,
    pub stage: ReviewStage,
}

pub fn list_reviews(state_dir: &Path) -> Result<Vec<SavedReview>, String> {
    let prev_cache = review_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .snapshot(state_dir);
    let mut next_cache = HashMap::with_capacity(prev_cache.len().min(SAVED_REVIEWS_MAX));
    let root = state_dir.join(REVIEWS_DIR);
    let mut found = Vec::new();
    let mut dirs_scanned = 0usize;
    'walk: for (owner_name, owner_dir) in read_real_subdirs(&root, &mut dirs_scanned)? {
        for (repo_name, repo_dir) in read_real_subdirs(&owner_dir, &mut dirs_scanned)? {
            for (pr_name, pr_dir) in read_real_subdirs(&repo_dir, &mut dirs_scanned)? {
                let Ok(number) = pr_name.parse::<NonZeroU64>() else {
                    continue;
                };
                let pr_url = format!("https://github.com/{owner_name}/{repo_name}/pull/{number}");
                let Ok(pr) = GitHubPullPage::parse(&pr_url) else {
                    continue;
                };
                collect_pull_reviews(
                    &pr_dir,
                    &pr,
                    &prev_cache,
                    &mut next_cache,
                    &mut found,
                    &mut dirs_scanned,
                )?;
                if found.len() >= SAVED_REVIEWS_MAX || dirs_scanned >= DIRS_SCANNED_MAX {
                    break 'walk;
                }
            }
            if dirs_scanned >= DIRS_SCANNED_MAX {
                break 'walk;
            }
        }
        if dirs_scanned >= DIRS_SCANNED_MAX {
            break 'walk;
        }
    }
    assert!(found.len() <= SAVED_REVIEWS_MAX);
    assert!(next_cache.len() <= SAVED_REVIEWS_MAX);
    assert!(dirs_scanned <= DIRS_SCANNED_MAX);
    review_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .replace(state_dir, next_cache);
    sort_saved_reviews(&mut found);
    Ok(found)
}

#[cfg(test)]
fn latest_review_for_pull(
    state_dir: &Path,
    pr: &GitHubPullPage,
) -> Result<Option<SavedReview>, String> {
    Ok(latest_loaded_review_for_pull(state_dir, pr)?.map(|(saved, _, _)| saved))
}

pub type LoadedSavedReview = (SavedReview, Box<ReviewReport>, Option<String>);

struct PullReviewCandidate {
    head_sha: GitOid,
    sha_dir: PathBuf,
    modified: SystemTime,
}

pub fn latest_loaded_review_for_pull(
    state_dir: &Path,
    pr: &GitHubPullPage,
) -> Result<Option<LoadedSavedReview>, String> {
    let pr_dir = pr_reviews_dir(state_dir, pr)?;
    let mut dirs_scanned = 0usize;
    let mut candidates = Vec::new();
    for (sha_name, sha_dir) in read_real_subdirs(&pr_dir, &mut dirs_scanned)? {
        let Ok(head_sha) = GitOid::parse(&sha_name) else {
            continue;
        };
        let Ok(Some(json)) = stat_regular_file(&sha_dir.join(REVIEW_JSON_FILE)) else {
            continue;
        };
        candidates.push(PullReviewCandidate {
            head_sha,
            sha_dir,
            modified: modified_of(&json),
        });
    }
    candidates.sort_by(|left, right| {
        Reverse(left.modified)
            .cmp(&Reverse(right.modified))
            .then_with(|| left.head_sha.as_str().cmp(right.head_sha.as_str()))
    });
    assert!(dirs_scanned <= DIRS_SCANNED_MAX);
    for candidate in candidates.into_iter().take(SAVED_REVIEWS_MAX) {
        if let Some((loaded, _)) =
            load_stamped_pull_review(pr, candidate.head_sha, candidate.sha_dir)
        {
            return Ok(Some(loaded));
        }
    }
    Ok(None)
}

fn compare_saved_reviews(left: &SavedReview, right: &SavedReview) -> std::cmp::Ordering {
    Reverse(left.modified)
        .cmp(&Reverse(right.modified))
        .then_with(|| left.pr.url().cmp(right.pr.url()))
        .then_with(|| left.head_sha.as_str().cmp(right.head_sha.as_str()))
}

fn sort_saved_reviews(reviews: &mut [SavedReview]) {
    reviews.sort_by(compare_saved_reviews);
}

fn load_stamped_pull_review(
    pr: &GitHubPullPage,
    head_sha: GitOid,
    sha_dir: PathBuf,
) -> Option<(LoadedSavedReview, ReviewDirStamp)> {
    let _lock = ReviewLock::acquire_shared_if_exists(&sha_dir).ok()??;
    let ReviewDirStat { modified, stamp } = stat_review_dir(&sha_dir)?;
    let LoadReviewOutcome::Loaded { report, pr_summary } =
        load_review_dir_locked(&sha_dir, &head_sha)
    else {
        return None;
    };
    let saved = SavedReview {
        pr: pr.clone(),
        head_sha,
        dir: sha_dir,
        mode: report.mode(),
        summary: pr_summary
            .clone()
            .or_else(|| report.summary_str().map(str::to_owned)),
        modified,
        counts: SavedReviewCounts::of(&report),
        stage: report.stage(),
    };
    Some(((saved, report, pr_summary), stamp))
}

fn collect_pull_reviews(
    pr_dir: &Path,
    pr: &GitHubPullPage,
    prev_cache: &HashMap<PathBuf, CachedReview>,
    next_cache: &mut HashMap<PathBuf, CachedReview>,
    out: &mut Vec<SavedReview>,
    dirs_scanned: &mut usize,
) -> Result<(), String> {
    for (sha_name, sha_dir) in read_real_subdirs(pr_dir, dirs_scanned)? {
        if out.len() >= SAVED_REVIEWS_MAX {
            break;
        }
        let Ok(head_sha) = GitOid::parse(&sha_name) else {
            continue;
        };
        let Some(ReviewDirStat { stamp, .. }) = stat_review_dir(&sha_dir) else {
            continue;
        };
        if let Some(cached) = prev_cache.get(&sha_dir)
            && cached.stamp == stamp
        {
            out.push((*cached.saved).clone());
            let _ = next_cache.insert(sha_dir, cached.clone());
            continue;
        }
        if let Some(((saved, _, _), stamp)) =
            load_stamped_pull_review(pr, head_sha, sha_dir.clone())
        {
            let cached = CachedReview {
                stamp,
                saved: Arc::new(saved.clone()),
            };
            let _ = next_cache.insert(sha_dir, cached);
            out.push(saved);
        }
    }
    Ok(())
}

fn read_real_subdirs(
    dir: &Path,
    dirs_scanned: &mut usize,
) -> Result<Vec<(String, PathBuf)>, String> {
    if *dirs_scanned >= DIRS_SCANNED_MAX {
        return Ok(Vec::new());
    }
    *dirs_scanned += 1;
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => return Ok(Vec::new()),
        Ok(meta) if !meta.file_type().is_dir() => return Ok(Vec::new()),
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", dir.display())),
    }
    let entries = fs::read_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let mut subdirs = Vec::new();
    for entry in entries.take(DIR_ENTRIES_SCAN_MAX) {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() || file_type.is_symlink() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        subdirs.push((name, entry.path()));
    }
    Ok(subdirs)
}

#[cfg(test)]
fn commit_triage_staging(dir: &Path, expected_head: &GitOid) -> Result<(), String> {
    commit_triage_staging_for_pull(dir, None, expected_head, ReviewMode::OthersPr)
}

pub fn commit_triage_staging_for_pull(
    dir: &Path,
    page: Option<&GitHubPullPage>,
    expected_head: &GitOid,
    mode: ReviewMode,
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
    let mut incoming = ReviewReport::parse_with_mode(&staged_raw, mode)?;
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
    incoming.validate_incoming_fix_outcomes(previous.as_ref())?;
    incoming.validate_incoming_issue_urls(previous.as_ref())?;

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

pub fn commit_fix_outcomes(
    dir: &Path,
    expected_head: &GitOid,
    expected_ids: &[FindingId],
    verify_sha: impl Fn(&GitOid) -> Result<(), String>,
) -> Result<ReviewReport, String> {
    let _lock = ReviewLock::acquire_exclusive(dir)?;
    let staged_path = dir.join(FIX_OUTCOMES_INCOMING_FILE);
    let staged_raw = store::read_bounded(&staged_path, REVIEW_JSON_BYTES_MAX)?
        .ok_or_else(|| format!("{FIX_OUTCOMES_INCOMING_FILE} was not written"))?;
    let outcomes = FixOutcomesReport::parse(&staged_raw)?;
    for entry in outcomes.outcomes() {
        if let FixOutcome::Fixed { sha } = &entry.outcome {
            verify_sha(sha)?;
        }
    }
    let (mut report, pr_summary) = match load_review_dir_locked(dir, expected_head) {
        LoadReviewOutcome::Loaded { report, pr_summary } => (*report, pr_summary),
        LoadReviewOutcome::Absent => {
            return Err(format!("{REVIEW_JSON_FILE} no longer exists"));
        }
        LoadReviewOutcome::Failed(why) => return Err(why),
    };
    report.apply_fix_outcomes(&outcomes, expected_ids)?;
    report.bump_revision()?;
    write_review_pair_locked(dir, &report, pr_summary.as_deref(), None)?;
    remove_if_present(&staged_path)?;
    Ok(report)
}

pub fn record_finding_issue(
    dir: &Path,
    expected_head: &GitOid,
    finding_id: &FindingId,
    issue_url: IssueLink,
) -> Result<ReviewReport, String> {
    record_finding_issue_loaded(dir, expected_head, finding_id, issue_url).map(|(report, _)| report)
}

pub fn record_finding_issue_loaded(
    dir: &Path,
    expected_head: &GitOid,
    finding_id: &FindingId,
    issue_url: IssueLink,
) -> Result<(ReviewReport, Option<String>), String> {
    let _lock = ReviewLock::acquire_exclusive(dir)?;
    let (mut report, pr_summary) = match load_review_dir_locked(dir, expected_head) {
        LoadReviewOutcome::Loaded { report, pr_summary } => (*report, pr_summary),
        LoadReviewOutcome::Absent => {
            return Err(format!("{REVIEW_JSON_FILE} no longer exists"));
        }
        LoadReviewOutcome::Failed(why) => return Err(why),
    };
    report.mark_finding_filed(finding_id, issue_url)?;
    report.bump_revision()?;
    write_review_pair_locked(dir, &report, pr_summary.as_deref(), None)?;
    assert!(report.revision() > 0);
    assert!(
        report
            .finding(finding_id)
            .is_some_and(ReviewFinding::is_filed)
    );
    Ok((report, pr_summary))
}

pub fn save_review_dir(
    dir: &Path,
    report: &ReviewReport,
    pr_summary: Option<&str>,
) -> Result<(), String> {
    let _lock = ReviewLock::acquire_exclusive(dir)?;
    write_review_pair_locked(dir, report, pr_summary, None)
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
    use lune_domain::reviews::FindingId;

    use super::*;
    use crate::stamp::rewritten_with_its_old_times;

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

        let _ = update_review_dir(dir.path(), &head, 0, |report| {
            report.edit_finding_draft(&f1, "concurrent tui edit")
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

    #[test]
    fn list_reviews_and_latest_review_for_pull_sort_newest_first_and_skip_invalid() {
        let state = tempfile::tempdir().unwrap();
        let pr_a = GitHubPullPage::parse("https://github.com/acme/widget/pull/10").unwrap();
        let pr_b = GitHubPullPage::parse("https://github.com/acme/widget/pull/20").unwrap();
        let sha_old = GitOid::parse(&"1".repeat(40)).unwrap();
        let sha_new = GitOid::parse(&"2".repeat(40)).unwrap();
        let sha_b = GitOid::parse(&"3".repeat(40)).unwrap();

        let dir_old = lune_domain::reviews::review_dir(state.path(), &pr_a, &sha_old).unwrap();
        let dir_new = lune_domain::reviews::review_dir(state.path(), &pr_a, &sha_new).unwrap();
        let dir_b = lune_domain::reviews::review_dir(state.path(), &pr_b, &sha_b).unwrap();

        let report_old = ReviewReport::parse(&sample_json(&sha_old, "old draft", false)).unwrap();
        let report_new = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{sha_new}","mode":"own-pr","summary":"Newest","findings":[{{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}}]}}"#
        ))
        .unwrap();
        let report_b = ReviewReport::parse(&sample_json(&sha_b, "other pr", false)).unwrap();

        save_review_dir(&dir_old, &report_old, Some("Old")).unwrap();
        save_review_dir(&dir_new, &report_new, Some("Newest")).unwrap();
        save_review_dir(&dir_b, &report_b, Some("Other")).unwrap();

        let broken_dir = pr_reviews_dir(state.path(), &pr_a)
            .unwrap()
            .join("not-a-sha");
        fs::create_dir_all(&broken_dir).unwrap();
        fs::write(broken_dir.join(REVIEW_JSON_FILE), "{ broken").unwrap();

        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        File::options()
            .write(true)
            .open(dir_old.join(REVIEW_JSON_FILE))
            .unwrap()
            .set_modified(base)
            .unwrap();
        File::options()
            .write(true)
            .open(dir_b.join(REVIEW_JSON_FILE))
            .unwrap()
            .set_modified(base + Duration::from_secs(60))
            .unwrap();
        File::options()
            .write(true)
            .open(dir_new.join(REVIEW_JSON_FILE))
            .unwrap()
            .set_modified(base + Duration::from_secs(120))
            .unwrap();

        let all = list_reviews(state.path()).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].pr, pr_a);
        assert_eq!(all[0].head_sha, sha_new);
        assert_eq!(all[0].mode, ReviewMode::OwnPr);
        assert_eq!(all[0].counts.picked, 1);
        assert_eq!(all[1].pr, pr_b);
        assert_eq!(all[2].pr, pr_a);
        assert_eq!(all[2].head_sha, sha_old);

        let latest = latest_review_for_pull(state.path(), &pr_a)
            .unwrap()
            .unwrap();
        assert_eq!(latest.head_sha, sha_new);
        assert_eq!(latest.dir, dir_new);
    }

    #[test]
    fn commit_fix_outcomes_applies_verified_commits_and_rejects_invalid_reports() {
        let dir = tempfile::tempdir().unwrap();
        let head = GitOid::parse(&"a".repeat(40)).unwrap();
        let fix_sha = GitOid::parse(&"f".repeat(40)).unwrap();
        let report = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Own PR","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}},
                {{"id":"f2","tag":"fix","skill":"illegal-states","path":"src/lib.rs","line":9,"side":"RIGHT","summary":"validate input","body":"reject zero"}}
            ]}}"#
        ))
        .unwrap();
        save_review_dir(dir.path(), &report, Some("Own PR")).unwrap();

        let f1 = FindingId::parse("f1").unwrap();
        let f2 = FindingId::parse("f2").unwrap();
        let requested = vec![f1.clone(), f2.clone()];

        fs::write(
            dir.path().join(FIX_OUTCOMES_INCOMING_FILE),
            format!(r#"{{"outcomes":[{{"id":"f1","status":"fixed","sha":"{fix_sha}"}}]}}"#),
        )
        .unwrap();
        assert!(commit_fix_outcomes(dir.path(), &head, &requested, |_| Ok(())).is_err());

        fs::write(
            dir.path().join(FIX_OUTCOMES_INCOMING_FILE),
            format!(
                r#"{{"outcomes":[{{"id":"f1","status":"fixed","sha":"{fix_sha}"}},{{"id":"f2","status":"not-fixed","reason":"needs API decision"}}]}}"#
            ),
        )
        .unwrap();
        assert!(
            commit_fix_outcomes(dir.path(), &head, &requested, |_| {
                Err("missing commit".to_owned())
            })
            .is_err()
        );

        let updated = commit_fix_outcomes(dir.path(), &head, &requested, |sha| {
            if sha == &fix_sha {
                Ok(())
            } else {
                Err("unknown sha".to_owned())
            }
        })
        .unwrap();
        assert_eq!(updated.revision(), 1);
        assert_eq!(updated.finding(&f1).unwrap().fixed_sha(), Some(&fix_sha));
        assert_eq!(
            updated
                .finding(&f2)
                .unwrap()
                .not_fixed_reason()
                .map(lune_domain::reviews::FindingSummary::as_str),
            Some("needs API decision")
        );
        assert!(!dir.path().join(FIX_OUTCOMES_INCOMING_FILE).exists());
        let markdown = fs::read_to_string(dir.path().join(FINDINGS_FILE)).unwrap();
        assert!(markdown.contains(&fix_sha.as_str()[..7]), "{markdown}");
        assert!(markdown.contains("needs API decision"), "{markdown}");
    }

    #[test]
    fn record_finding_issue_updates_json_and_markdown_atomically_and_blocks_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let head = GitOid::parse(&"c".repeat(40)).unwrap();
        let report = ReviewReport::parse(&format!(
            r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Adds backoff","findings":[
                {{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":4,"side":"RIGHT","summary":"cap shift","body":"use checked_shl"}},
                {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","line":14,"side":"RIGHT","summary":"add jitter","body":"use bounded jitter"}}
            ]}}"#
        ))
        .unwrap();
        save_review_dir(dir.path(), &report, Some("Adds backoff")).unwrap();

        let f1 = FindingId::parse("f1").unwrap();
        let f2 = FindingId::parse("f2").unwrap();
        let _ = update_review_dir(dir.path(), &head, 0, |rep| {
            rep.edit_finding_draft(&f1, "concurrent edit on f1")
        })
        .unwrap();

        let issue_url = IssueLink::parse("https://github.com/acme/widget/issues/360").unwrap();
        let saved = record_finding_issue(dir.path(), &head, &f2, issue_url.clone()).unwrap();
        assert_eq!(saved.revision(), 2);
        assert_eq!(saved.finding(&f2).unwrap().issue_url(), Some(&issue_url));
        assert_eq!(
            saved.finding(&f1).unwrap().body_str(),
            Some("concurrent edit on f1")
        );

        let markdown = fs::read_to_string(dir.path().join(FINDINGS_FILE)).unwrap();
        assert!(markdown.contains("[filed: #360]"), "{markdown}");
        assert!(
            markdown.contains("  - Issue: https://github.com/acme/widget/issues/360"),
            "{markdown}"
        );

        let second_url = IssueLink::parse("https://github.com/acme/widget/issues/361").unwrap();
        assert!(
            record_finding_issue(dir.path(), &head, &f2, second_url).is_err(),
            "already-filed finding must reject a second issue URL"
        );

        fs::write(
            dir.path().join(FINDINGS_INCOMING_FILE),
            "# Review Findings\n\nAdds backoff\n",
        )
        .unwrap();
        fs::write(
            dir.path().join(REVIEW_INCOMING_JSON_FILE),
            format!(
                r#"{{"head_sha":"{head}","mode":"own-pr","summary":"Adds backoff","findings":[
                    {{"id":"f2","tag":"follow-up","skill":"illegal-states","path":"src/client.rs","line":14,"side":"RIGHT","summary":"add jitter","issue_url":"https://github.com/acme/widget/issues/999"}}
                ]}}"#
            ),
        )
        .unwrap();
        assert!(
            commit_triage_staging_for_pull(dir.path(), None, &head, ReviewMode::OwnPr).is_err(),
            "triage cannot fabricate a different issue_url"
        );
    }

    fn reset_test_counters() {
        TEST_LOCK_OPENS.with(|count| count.set(0));
        TEST_REPORT_PARSES.with(|count| count.set(0));
    }

    fn test_counters() -> (usize, usize) {
        let locks = TEST_LOCK_OPENS.with(Cell::get);
        let parses = TEST_REPORT_PARSES.with(Cell::get);
        (locks, parses)
    }

    fn cached_count_for_state_dir(state_dir: &Path) -> usize {
        review_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_state_dir
            .get(state_dir)
            .map_or(0, |bucket| bucket.entries.len())
    }

    fn sha_for_index(index: usize) -> GitOid {
        GitOid::parse(&format!("{index:040x}")).unwrap()
    }

    fn set_file_mtime(path: &Path, time: SystemTime) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    fn copy_review_dir(from: &Path, to: &Path, told: impl Fn(String) -> String) {
        fs::create_dir_all(to).unwrap();
        for saved in fs::read_dir(from).unwrap() {
            let saved = saved.unwrap();
            let copied = told(fs::read_to_string(saved.path()).unwrap());
            fs::write(to.join(saved.file_name()), copied).unwrap();
        }
    }

    #[test]
    fn list_reviews_warm_cache_skips_locks_and_parses_across_512_reviews() {
        let state = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let dir_of = |sha: &GitOid| lune_domain::reviews::review_dir(state.path(), &pr, sha);
        let first_sha = sha_for_index(1);
        let first = dir_of(&first_sha).unwrap();
        let report = ReviewReport::parse(&sample_json(&first_sha, "draft body", false)).unwrap();
        save_review_dir(&first, &report, Some("Adds widget")).unwrap();
        for index in 0..SAVED_REVIEWS_MAX {
            let sha = sha_for_index(index + 1);
            let dir = dir_of(&sha).unwrap();
            if index > 0 {
                copy_review_dir(&first, &dir, |saved| {
                    saved.replace(first_sha.as_str(), sha.as_str())
                });
            }
            let mtime = base + Duration::from_secs(index as u64);
            set_file_mtime(&dir.join(REVIEW_JSON_FILE), mtime);
            set_file_mtime(&dir.join(FINDINGS_FILE), mtime);
        }

        reset_test_counters();
        let cold = list_reviews(state.path()).unwrap();
        let (cold_locks, cold_parses) = test_counters();
        assert_eq!(cold.len(), SAVED_REVIEWS_MAX);
        assert_eq!(cold_locks, SAVED_REVIEWS_MAX);
        assert_eq!(cold_parses, SAVED_REVIEWS_MAX);
        assert_eq!(cached_count_for_state_dir(state.path()), SAVED_REVIEWS_MAX);

        reset_test_counters();
        let warm = list_reviews(state.path()).unwrap();
        let (warm_locks, warm_parses) = test_counters();
        assert_eq!(warm, cold);
        assert_eq!(warm_locks, 0);
        assert_eq!(warm_parses, 0);
        assert_eq!(cached_count_for_state_dir(state.path()), SAVED_REVIEWS_MAX);
    }

    #[test]
    fn list_reviews_invalidates_on_same_second_size_change_and_evicts_deleted() {
        let state = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/77").unwrap();
        let sha_one = sha_for_index(1);
        let sha_two = sha_for_index(2);
        let dir_one = lune_domain::reviews::review_dir(state.path(), &pr, &sha_one).unwrap();
        let dir_two = lune_domain::reviews::review_dir(state.path(), &pr, &sha_two).unwrap();
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_001_001);

        let report_one = ReviewReport::parse(&sample_json(&sha_one, "v1", false)).unwrap();
        let report_two = ReviewReport::parse(&sample_json(&sha_two, "v1", false)).unwrap();
        save_review_dir(&dir_one, &report_one, Some("One initial")).unwrap();
        save_review_dir(&dir_two, &report_two, Some("Two initial")).unwrap();
        for dir in [&dir_one, &dir_two] {
            set_file_mtime(&dir.join(REVIEW_JSON_FILE), base);
            set_file_mtime(&dir.join(FINDINGS_FILE), base);
        }

        let initial = list_reviews(state.path()).unwrap();
        assert_eq!(initial.len(), 2);
        assert_eq!(cached_count_for_state_dir(state.path()), 2);

        let updated_json = format!(
            r#"{{"head_sha":"{sha_one}","mode":"own-pr","summary":"Updated in same second","findings":[{{"id":"f1","tag":"fix","skill":"thermo-nuclear","path":"src/lib.rs","line":7,"side":"RIGHT","summary":"overflow","body":"longer replacement body text"}}]}}"#
        );
        fs::write(dir_one.join(REVIEW_JSON_FILE), updated_json).unwrap();
        set_file_mtime(&dir_one.join(REVIEW_JSON_FILE), base);

        reset_test_counters();
        let after_json_edit = list_reviews(state.path()).unwrap();
        let (locks, parses) = test_counters();
        assert_eq!(locks, 1);
        assert_eq!(parses, 1);
        let one_after = after_json_edit
            .iter()
            .find(|item| item.head_sha == sha_one)
            .unwrap();
        assert_eq!(one_after.mode, ReviewMode::OwnPr);
        assert_eq!(one_after.counts.picked, 1);

        fs::write(
            dir_two.join(FINDINGS_FILE),
            "# Review Findings\n\n## PR Summary\n\nUpdated markdown summary with more bytes\n",
        )
        .unwrap();
        set_file_mtime(&dir_two.join(FINDINGS_FILE), base);

        reset_test_counters();
        let after_md_edit = list_reviews(state.path()).unwrap();
        let (locks, parses) = test_counters();
        assert_eq!(locks, 1);
        assert_eq!(parses, 1);
        let two_after = after_md_edit
            .iter()
            .find(|item| item.head_sha == sha_two)
            .unwrap();
        assert_eq!(
            two_after.summary.as_deref(),
            Some("Updated markdown summary with more bytes")
        );

        fs::remove_dir_all(&dir_one).unwrap();
        reset_test_counters();
        let after_delete = list_reviews(state.path()).unwrap();
        let (locks, parses) = test_counters();
        assert_eq!(locks, 0);
        assert_eq!(parses, 0);
        assert_eq!(after_delete.len(), 1);
        assert_eq!(after_delete[0].head_sha, sha_two);
        assert_eq!(cached_count_for_state_dir(state.path()), 1);

        let secret = state.path().join("secret.md");
        fs::write(&secret, "# Secret\n").unwrap();
        fs::remove_file(dir_two.join(FINDINGS_FILE)).unwrap();
        std::os::unix::fs::symlink(&secret, dir_two.join(FINDINGS_FILE)).unwrap();

        reset_test_counters();
        let after_symlink = list_reviews(state.path()).unwrap();
        let (locks, parses) = test_counters();
        assert_eq!(locks, 0);
        assert_eq!(parses, 0);
        assert_eq!(after_symlink, Vec::new());
        assert_eq!(cached_count_for_state_dir(state.path()), 0);
    }

    #[test]
    fn list_reviews_rereads_a_rewrite_that_keeps_size_inode_and_modified_time() {
        let state = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/78").unwrap();
        let sha = sha_for_index(1);
        let dir = lune_domain::reviews::review_dir(state.path(), &pr, &sha).unwrap();
        let report = ReviewReport::parse(&sample_json(&sha, "v1", false)).unwrap();
        save_review_dir(&dir, &report, Some("One initial")).unwrap();
        let listed_summary = || {
            let listed = list_reviews(state.path()).unwrap();
            assert_eq!(listed.len(), 1);
            listed[0].summary.clone()
        };
        assert_eq!(listed_summary().as_deref(), Some("One initial"));

        let findings = dir.join(FINDINGS_FILE);
        let revised = fs::read_to_string(&findings)
            .unwrap()
            .replace("One initial", "One revised");
        rewritten_with_its_old_times(&findings, revised.as_bytes());

        assert_eq!(listed_summary().as_deref(), Some("One revised"));
    }

    #[test]
    fn latest_loaded_review_for_pull_parses_only_newest_and_falls_back_on_corrupt() {
        let state = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/99").unwrap();
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_002_000);
        let mut shas = Vec::new();
        for index in 0..20usize {
            let sha = sha_for_index(index + 1);
            let dir = lune_domain::reviews::review_dir(state.path(), &pr, &sha).unwrap();
            let report = ReviewReport::parse(&sample_json(&sha, "draft", false)).unwrap();
            save_review_dir(&dir, &report, Some("Summary")).unwrap();
            set_file_mtime(
                &dir.join(REVIEW_JSON_FILE),
                base + Duration::from_secs(index as u64),
            );
            shas.push((sha, dir));
        }

        reset_test_counters();
        let (newest, _, _) = latest_loaded_review_for_pull(state.path(), &pr)
            .unwrap()
            .unwrap();
        let (locks, parses) = test_counters();
        assert_eq!(newest.head_sha, shas[19].0);
        assert_eq!(locks, 1);
        assert_eq!(parses, 1);

        fs::write(shas[19].1.join(REVIEW_JSON_FILE), "{ corrupt json").unwrap();
        set_file_mtime(
            &shas[19].1.join(REVIEW_JSON_FILE),
            base + Duration::from_secs(100),
        );

        reset_test_counters();
        let (fallback, _, _) = latest_loaded_review_for_pull(state.path(), &pr)
            .unwrap()
            .unwrap();
        let (locks, parses) = test_counters();
        assert_eq!(fallback.head_sha, shas[18].0);
        assert_eq!(locks, 2);
        assert_eq!(parses, 2);

        let tie_time = base + Duration::from_secs(200);
        set_file_mtime(&shas[5].1.join(REVIEW_JSON_FILE), tie_time);
        set_file_mtime(&shas[12].1.join(REVIEW_JSON_FILE), tie_time);
        reset_test_counters();
        let (tied, _, _) = latest_loaded_review_for_pull(state.path(), &pr)
            .unwrap()
            .unwrap();
        let (locks, parses) = test_counters();
        assert_eq!(tied.head_sha, shas[5].0);
        assert_eq!(locks, 1);
        assert_eq!(parses, 1);
    }

    #[test]
    #[ignore = "benchmark harness measuring cold vs warm list_reviews and latest_loaded_review_for_pull on 512 reviews"]
    fn benchmark_review_store_512_reviews() {
        let state = tempfile::tempdir().unwrap();
        let pr = GitHubPullPage::parse("https://github.com/acme/widget/pull/512").unwrap();
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_005_000);
        let body = "detailed review explanation ".repeat(40);
        let findings = (0..8usize)
            .map(|idx| {
                format!(
                    r#"{{"id":"f{idx}","tag":"comment","skill":"thermo-nuclear","path":"src/lib.rs","line":{},"side":"RIGHT","summary":"finding {idx}","body":{body:?}}}"#,
                    idx + 1
                )
            })
            .collect::<Vec<_>>()
            .join(",");

        for index in 0..SAVED_REVIEWS_MAX {
            let sha = sha_for_index(index + 1);
            let dir = lune_domain::reviews::review_dir(state.path(), &pr, &sha).unwrap();
            let raw = format!(
                r#"{{"head_sha":"{sha}","summary":"Adds widget {index}","findings":[{findings}]}}"#
            );
            let report = ReviewReport::parse(&raw).unwrap();
            save_review_dir(&dir, &report, Some("Adds widget")).unwrap();
            let mtime = base + Duration::from_secs(index as u64);
            set_file_mtime(&dir.join(REVIEW_JSON_FILE), mtime);
            set_file_mtime(&dir.join(FINDINGS_FILE), mtime);
        }

        let cold_start = lune_waits::Began::now();
        let cold = list_reviews(state.path()).unwrap();
        let cold_list_lasted = cold_start.lasted();
        assert_eq!(cold.len(), SAVED_REVIEWS_MAX);

        reset_test_counters();
        let warm_start = lune_waits::Began::now();
        let warm = list_reviews(state.path()).unwrap();
        let warm_list_lasted = warm_start.lasted();
        let (warm_locks, warm_parses) = test_counters();
        assert_eq!(warm, cold);
        assert_eq!(warm_locks, 0);
        assert_eq!(warm_parses, 0);

        let pr_dir = pr_reviews_dir(state.path(), &pr).unwrap();
        let baseline_latest_start = lune_waits::Began::now();
        let mut dirs_scanned = 0usize;
        let mut baseline_best: Option<LoadedSavedReview> = None;
        for (sha_name, sha_dir) in read_real_subdirs(&pr_dir, &mut dirs_scanned).unwrap() {
            let Ok(head_sha) = GitOid::parse(&sha_name) else {
                continue;
            };
            let Some((loaded, _)) = load_stamped_pull_review(&pr, head_sha, sha_dir) else {
                continue;
            };
            let is_newer = baseline_best
                .as_ref()
                .is_none_or(|(current, _, _)| compare_saved_reviews(&loaded.0, current).is_lt());
            if is_newer {
                baseline_best = Some(loaded);
            }
        }
        let baseline_latest_lasted = baseline_latest_start.lasted();

        reset_test_counters();
        let stat_first_latest_start = lune_waits::Began::now();
        let stat_first_best = latest_loaded_review_for_pull(state.path(), &pr).unwrap();
        let stat_first_latest_lasted = stat_first_latest_start.lasted();
        let (stat_first_locks, stat_first_parses) = test_counters();
        assert_eq!(
            stat_first_best.as_ref().map(|(saved, _, _)| saved),
            baseline_best.as_ref().map(|(saved, _, _)| saved)
        );
        assert_eq!(stat_first_locks, 1);
        assert_eq!(stat_first_parses, 1);

        eprintln!(
            "list_reviews (512): cold={cold_list_lasted:?} warm={warm_list_lasted:?} warm_locks={warm_locks} warm_parses={warm_parses}"
        );
        eprintln!(
            "latest_loaded_review_for_pull (512): baseline={baseline_latest_lasted:?} stat_first={stat_first_latest_lasted:?} stat_first_locks={stat_first_locks} stat_first_parses={stat_first_parses}"
        );
    }
}
