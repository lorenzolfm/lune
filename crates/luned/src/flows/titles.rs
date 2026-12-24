use std::collections::BTreeMap;
use std::env;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use lune_domain::flows::{FLOWS_MAX, FlowTitle, PullNamed};
use lune_domain::projects::{Dir, WorktreeId};
use lune_protocol::github::IssuePage;
use lune_protocol::linear::LinearIssuePage;
use serde::Deserialize;

use super::{Actor, flow_said};
use crate::github;
use crate::panics::{self, Panicked};
use crate::program;

const READS_AT_ONCE: usize = 4;

const LINEAR_API: &str = "https://api.linear.app/graphql";

const LINEAR_KEY: &str = "LINEAR_API_KEY";

const LINEAR_TITLE: &str = "query($id: String!) { issue(id: $id) { title url } }";

pub(super) type PullsNamed = BTreeMap<Dir, PullNamed>;

#[derive(Clone, Default)]
pub(super) struct PullsHeard(Arc<Mutex<Option<PullsNamed>>>);

impl PullsHeard {
    pub(super) fn tell(&self, pulls: PullsNamed) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(pulls);
    }

    fn take(&self) -> Option<PullsNamed> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

struct IssueTitled {
    worktree: WorktreeId,
    issue: IssuePage,
    said: Result<FlowTitle, String>,
}

enum IssueRead {
    Asking(IssuePage),
    Answered(IssuePage),
}

impl IssueRead {
    fn issue(&self) -> &IssuePage {
        match self {
            IssueRead::Asking(issue) | IssueRead::Answered(issue) => issue,
        }
    }
}

type ReadTitle = Arc<dyn Fn(&Dir, &IssuePage) -> Result<FlowTitle, String> + Send + Sync>;

pub(super) struct Titles {
    heard: PullsHeard,
    pulls: PullsNamed,
    read: ReadTitle,
    reads: BTreeMap<WorktreeId, IssueRead>,
    answer: SyncSender<IssueTitled>,
    answers: Receiver<IssueTitled>,
}

impl Titles {
    pub(super) fn hearing(heard: PullsHeard) -> Titles {
        Titles::reading(heard, read_title)
    }

    pub(super) fn reading(
        heard: PullsHeard,
        read: impl Fn(&Dir, &IssuePage) -> Result<FlowTitle, String> + Send + Sync + 'static,
    ) -> Titles {
        let (answer, answers) = mpsc::sync_channel(READS_AT_ONCE);
        Titles {
            heard,
            pulls: PullsNamed::new(),
            read: Arc::new(read),
            reads: BTreeMap::new(),
            answer,
            answers,
        }
    }

    pub(super) fn forget(&mut self, worktree: WorktreeId) {
        if let Some(IssueRead::Answered(_)) = self.reads.get(&worktree) {
            self.reads.remove(&worktree);
        }
    }

    pub(super) fn reads_active(&self) -> usize {
        self.reads
            .values()
            .filter(|read| matches!(read, IssueRead::Asking(_)))
            .count()
    }

    fn ask(&mut self, worktree: WorktreeId, dir: Dir, issue: &IssuePage) -> Result<(), String> {
        assert!(self.reads_active() < READS_AT_ONCE);
        let (read, answer) = (Arc::clone(&self.read), self.answer.clone());
        let asked = issue.clone();
        thread::Builder::new()
            .name("flow-title".to_owned())
            .spawn(move || {
                let said = panics::contained(|| read(&dir, &asked))
                    .unwrap_or_else(|Panicked| Err("the read panicked".to_owned()));
                let _ = answer.send(IssueTitled {
                    worktree,
                    issue: asked,
                    said,
                });
            })
            .map_err(|error| format!("no thread reads it: {error}"))?;
        self.reads
            .insert(worktree, IssueRead::Asking(issue.clone()));
        Ok(())
    }
}

impl Actor {
    pub(super) fn name_flows(&mut self) {
        let from_issues = self.name_from_issues();
        let from_pulls = self.name_from_pulls();
        self.dirty |= from_issues || from_pulls;
        self.read_issue_titles();
    }

    fn name_from_issues(&mut self) -> bool {
        let mut changed = false;
        for _ in 0..READS_AT_ONCE {
            let Ok(IssueTitled {
                worktree,
                issue,
                said,
            }) = self.titles.answers.try_recv()
            else {
                break;
            };
            if let Some(read) = self.titles.reads.get_mut(&worktree) {
                *read = IssueRead::Answered(read.issue().clone());
            }
            match said {
                Ok(title) => {
                    changed |= self.registry.change_if(|registry| {
                        let named = registry.name_issue(worktree, &issue, title);
                        (named, named)
                    });
                }
                Err(why) => flow_said(
                    &self.named(worktree),
                    &format!("has no title from {}: {why}", issue.url()),
                ),
            }
        }
        changed
    }

    fn name_from_pulls(&mut self) -> bool {
        if let Some(pulls) = self.titles.heard.take() {
            self.titles.pulls = pulls;
        }
        let (titles, worktrees) = (&self.titles, &self.worktrees);
        let flows: Vec<WorktreeId> = self.registry.iter().map(|(worktree, _)| worktree).collect();
        assert!(flows.len() <= FLOWS_MAX);
        self.registry.change_if(|registry| {
            let mut changed = false;
            for worktree in flows {
                let folder = worktrees.folder(worktree);
                if let Some(pull) = folder.and_then(|dir| titles.pulls.get(dir)) {
                    changed |= registry.name_pull(worktree, pull);
                }
            }
            (changed, changed)
        })
    }

    fn read_issue_titles(&mut self) {
        let registry = &self.registry;
        self.titles.reads.retain(|worktree, read| {
            matches!(read, IssueRead::Asking(_)) || registry.get(*worktree).is_some()
        });
        assert!(self.titles.reads.len() <= FLOWS_MAX + READS_AT_ONCE);
        let free = READS_AT_ONCE.saturating_sub(self.titles.reads_active());
        if free == 0 {
            return;
        }
        let due: Vec<(WorktreeId, Dir, IssuePage)> = self
            .registry
            .iter()
            .filter_map(|(worktree, run)| {
                let issue = run.untitled_issue()?;
                let asked = self.titles.reads.get(&worktree);
                if asked.is_some_and(|read| {
                    matches!(read, IssueRead::Asking(_)) || *read.issue() == issue
                }) {
                    return None;
                }
                Some((worktree, self.worktrees.folder(worktree)?.clone(), issue))
            })
            .take(free)
            .collect();
        for (worktree, dir, issue) in due {
            if let Err(why) = self.titles.ask(worktree, dir, &issue) {
                self.titles
                    .reads
                    .insert(worktree, IssueRead::Answered(issue.clone()));
                flow_said(
                    &self.named(worktree),
                    &format!("has no title from {}: {why}", issue.url()),
                );
            }
        }
    }
}

fn read_title(dir: &Dir, issue: &IssuePage) -> Result<FlowTitle, String> {
    match issue {
        IssuePage::GitHub(issue) => github::issue_title(dir, issue),
        IssuePage::Linear(issue) => {
            let key = env::var(LINEAR_KEY).unwrap_or_default();
            linear_title(Command::new("curl"), key.trim(), issue)
        }
    }
}

fn linear_title(
    mut curl: Command,
    key: &str,
    issue: &LinearIssuePage,
) -> Result<FlowTitle, String> {
    if key.is_empty() {
        return Err(format!("{LINEAR_KEY} is not set"));
    }
    if !key
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
    {
        return Err(format!("{LINEAR_KEY} is no key"));
    }
    let limit_secs = github::LIMIT.as_secs().to_string();
    let asks = serde_json::json!({
        "query": LINEAR_TITLE,
        "variables": { "id": issue.key().to_string() },
    });
    curl.args(["--silent", "--show-error", "--fail", "--proto", "=https"])
        .args(["--max-time", &limit_secs, "--config", "-"])
        .args(["--header", "Content-Type: application/json"])
        .args(["--data", &asks.to_string(), LINEAR_API]);
    let secret = program::saying(&format!("header = \"Authorization: {key}\"\n"))
        .map_err(|error| format!("curl is told no key: {error}"))?;
    let said = program::run_reading(&mut curl, github::LIMIT, secret)
        .map_err(|error| format!("curl does not run: {error}"))?
        .answer()?;
    linear_titled(&said, issue)
}

#[derive(Deserialize)]
struct LinearSaid {
    data: Option<LinearData>,
}

#[derive(Deserialize)]
struct LinearData {
    issue: Option<LinearIssue>,
}

#[derive(Deserialize)]
struct LinearIssue {
    title: String,
    url: String,
}

fn linear_titled(said: &[u8], asked: &LinearIssuePage) -> Result<FlowTitle, String> {
    let said: LinearSaid =
        serde_json::from_slice(said).map_err(|error| format!("Linear's answer: {error}"))?;
    let issue = said
        .data
        .and_then(|data| data.issue)
        .ok_or_else(|| "Linear knows no such issue".to_owned())?;
    if LinearIssuePage::parse_link(&issue.url).as_ref() != Some(asked) {
        return Err("Linear answered about another issue".to_owned());
    }
    FlowTitle::folded(&issue.title).ok_or_else(|| "its title shows nothing".to_owned())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    const KEY: &str = "lin_api_0123";

    fn issue() -> LinearIssuePage {
        LinearIssuePage::parse_link("https://linear.app/acme/issue/ENG-123").unwrap()
    }

    fn curl_saying(scratch: &Path, script: &str) -> Command {
        let mut curl = Command::new("sh");
        curl.args(["-c", script, "curl"]).current_dir(scratch);
        curl
    }

    #[test]
    fn a_linear_issue_s_title_is_read_with_the_key_kept_off_the_command_line() {
        let scratch = tempfile::tempdir().unwrap();
        let answer = r#"{"data":{"issue":{"title":" Cache proofs\nbetween runs","url":"https://linear.app/acme/issue/ENG-123/cache-proofs"}}}"#;
        fs::write(scratch.path().join("answer"), answer).unwrap();
        let script = r#"cat > stdin; printf '%s\n' "$@" > args; cat answer"#;

        let title = linear_title(curl_saying(scratch.path(), script), KEY, &issue()).unwrap();
        assert_eq!(title.as_str(), "Cache proofs between runs");

        let args = fs::read_to_string(scratch.path().join("args")).unwrap();
        assert!(!args.contains(KEY), "{args}");
        assert!(args.lines().any(|arg| arg == LINEAR_API), "{args}");
        assert!(args.contains(r#""id":"ENG-123""#), "{args}");
        let config = fs::read_to_string(scratch.path().join("stdin")).unwrap();
        assert_eq!(config, format!("header = \"Authorization: {KEY}\"\n"));
    }

    #[test]
    fn a_linear_issue_goes_untitled_without_a_key_or_where_curl_fails() {
        let scratch = tempfile::tempdir().unwrap();
        for (key, why) in [
            ("", "LINEAR_API_KEY is not set"),
            ("a\"\nurl = \"x", "LINEAR_API_KEY is no key"),
        ] {
            let curl = curl_saying(scratch.path(), "touch ran");
            assert_eq!(linear_title(curl, key, &issue()), Err(why.to_owned()));
        }
        assert!(!scratch.path().join("ran").exists());

        let refused = curl_saying(
            scratch.path(),
            "cat > /dev/null; echo 'curl: (22) 401' >&2; exit 22",
        );
        assert_eq!(
            linear_title(refused, KEY, &issue()),
            Err("curl: (22) 401".to_owned())
        );
    }

    #[test]
    fn only_linear_s_answer_about_the_issue_asked_for_titles_it() {
        let answers = [
            ("", "Linear's answer: "),
            (r#"{"data":null}"#, "Linear knows no such issue"),
            (r#"{"data":{"issue":null}}"#, "Linear knows no such issue"),
            (
                r#"{"data":{"issue":{"title":"Theirs","url":"https://linear.app/other/issue/ENG-123"}}}"#,
                "Linear answered about another issue",
            ),
            (
                r#"{"data":{"issue":{"title":" ","url":"https://linear.app/acme/issue/ENG-123"}}}"#,
                "its title shows nothing",
            ),
        ];
        for (answer, why) in answers {
            let refused = linear_titled(answer.as_bytes(), &issue()).unwrap_err();
            assert!(refused.starts_with(why), "{answer}: {refused}");
        }
    }
}
