use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::SystemTime;

use crate::api::{
    self, ask_response, list_work_response, make_worktree_response, prune_request, prune_response,
    prunes_response, rebase_response, waiting_response,
};
use lune_protocol::CONFLICTED_NAMED_MAX;
use lune_protocol::github::{
    IssueNumber as WireIssueNumber, Mergeability as WireMergeability, PullNumber as WirePullNumber,
};
use lune_protocol::work::{LABELS_MAX, LISTED_MAX, WorkField, check_full, check_name, check_title};

use crate::model::TerminalKey;
use crate::unanswered::Unanswered;

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Screen {
    pub terminal: Arc<TerminalKey>,
    pub shown: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Waiting {
    pub at: Screen,
    pub screen: String,
    pub asks: Asks,
    pub said: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Asks {
    Words,
    Menu { choices: Vec<String>, chosen: u32 },
    Unread { why: String },
}

impl Waiting {
    pub(crate) fn of(
        terminal: Arc<TerminalKey>,
        said: api::WaitingResponse,
    ) -> Result<Waiting, Unanswered> {
        let asks = match said.asks {
            Some(waiting_response::Asks::Words(())) => Asks::Words,
            Some(waiting_response::Asks::Menu(menu)) => Asks::Menu {
                choices: menu.choices,
                chosen: menu.chosen,
            },
            Some(waiting_response::Asks::Unread(why)) => Asks::Unread { why },
            None => return Err(Unanswered::unread("it says nothing of what the agent asks")),
        };
        let at = Screen {
            terminal,
            shown: said.shown,
        };
        Ok(Waiting {
            at,
            screen: said.screen,
            asks,
            said: said.said,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Answer {
    Text { text: String },
    Choice { index: u32, label: String },
    Escape,
}

impl Answer {
    pub(crate) fn into_api(self) -> api::answer_request::Answer {
        use api::answer_request::{self, Choice};
        match self {
            Answer::Text { text } => answer_request::Answer::Text(text),
            Answer::Choice { index, label } => {
                answer_request::Answer::Choice(Choice { index, label })
            }
            Answer::Escape => answer_request::Answer::Escape(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Landed {
    Started { worktree: u64 },
    Found { worktree: u64 },
    Shell { worktree: u64 },
}

impl Landed {
    pub(crate) fn of(said: Option<api::MakeWorktreeResponse>) -> Result<Landed, Unanswered> {
        let landed = said.and_then(|said| said.landed);
        match landed.ok_or_else(|| Unanswered::unread("it ended with no worktree"))? {
            make_worktree_response::Landed::Started(worktree) => Ok(Landed::Started { worktree }),
            make_worktree_response::Landed::Found(worktree) => Ok(Landed::Found { worktree }),
            make_worktree_response::Landed::Made(worktree) => Ok(Landed::Shell { worktree }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
#[uniffi::export(Eq, Hash)]
pub enum Listed {
    Work {
        issues: Issues,
        pulls: Vec<Pull>,
        more_pulls: bool,
    },
    Unhosted,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
#[uniffi::export(Eq, Hash)]
pub enum Issues {
    Open { issues: Vec<Issue>, more: bool },
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, uniffi::Object)]
#[uniffi::export(Eq, Hash)]
pub struct IssueNumber(WireIssueNumber);

#[uniffi::export]
impl IssueNumber {
    #[must_use]
    pub fn raw(&self) -> u32 {
        self.0.get().get()
    }

    #[must_use]
    pub fn label(&self) -> String {
        self.0.to_string()
    }
}

impl IssueNumber {
    #[must_use]
    pub fn of(number: u32) -> Option<Arc<IssueNumber>> {
        WireIssueNumber::of(number).map(|number| Arc::new(IssueNumber(number)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, uniffi::Object)]
#[uniffi::export(Eq, Hash)]
pub struct PullNumber(WirePullNumber);

#[uniffi::export]
impl PullNumber {
    #[must_use]
    pub fn raw(&self) -> u32 {
        self.0.get().get()
    }

    #[must_use]
    pub fn label(&self) -> String {
        self.0.to_string()
    }
}

impl PullNumber {
    #[must_use]
    pub fn of(number: u32) -> Option<Arc<PullNumber>> {
        WirePullNumber::of(number).map(|number| Arc::new(PullNumber(number)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
#[uniffi::export(Eq, Hash)]
pub struct Issue {
    pub number: Arc<IssueNumber>,
    pub title: String,
    pub labels: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum Mergeability {
    Mergeable,
    Conflicting,
    Unknown,
    Untold,
}

impl Mergeability {
    fn of(said: i32) -> Result<Mergeability, Unanswered> {
        match WireMergeability::of_api(said) {
            Ok(Some(WireMergeability::Mergeable)) => Ok(Mergeability::Mergeable),
            Ok(Some(WireMergeability::Conflicting)) => Ok(Mergeability::Conflicting),
            Ok(Some(WireMergeability::Unknown)) => Ok(Mergeability::Unknown),
            Ok(None) => Ok(Mergeability::Untold),
            Err(why) => Err(Unanswered::unread(why)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
#[uniffi::export(Eq, Hash)]
pub struct Pull {
    pub number: Arc<PullNumber>,
    pub title: String,
    pub draft: bool,
    pub branch: String,
    pub author: Option<String>,
    pub mergeability: Mergeability,
}

impl Listed {
    pub(crate) fn of(said: Option<api::ListWorkResponse>) -> Result<Listed, Unanswered> {
        let listed = said.and_then(|said| said.listed);
        let work = match listed.ok_or_else(|| Unanswered::unread("it ended with no list"))? {
            list_work_response::Listed::Unhosted(()) => return Ok(Listed::Unhosted),
            list_work_response::Listed::Work(work) => work,
        };
        let issues = match work.issues {
            Some(list_work_response::work::Issues::Open(open)) => {
                check_full("issues", open.issues.len(), open.more).map_err(Unanswered::unread)?;
                let issues = open
                    .issues
                    .into_iter()
                    .map(Issue::of)
                    .collect::<Result<Vec<_>, _>>()?;
                Issues::Open {
                    issues,
                    more: open.more,
                }
            }
            Some(list_work_response::work::Issues::Off(())) => Issues::Off,
            None => return Err(Unanswered::unread("it says nothing of the issues")),
        };
        check_full("pull requests", work.pulls.len(), work.more_pulls)
            .map_err(Unanswered::unread)?;
        let pulls = work
            .pulls
            .into_iter()
            .map(Pull::of)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Listed::Work {
            issues,
            pulls,
            more_pulls: work.more_pulls,
        })
    }
}

impl Issue {
    fn of(said: list_work_response::Issue) -> Result<Issue, Unanswered> {
        let number = WireIssueNumber::of(said.number)
            .ok_or_else(|| Unanswered::unread("an issue or pull request of number 0"))?;
        check_title(number, &said.title).map_err(Unanswered::unread)?;
        if said.labels.len() > LABELS_MAX {
            return Err(Unanswered::unread(format!(
                "{number} has more than {LABELS_MAX} labels"
            )));
        }
        for label in &said.labels {
            check_name(WorkField::Label(number), label).map_err(Unanswered::unread)?;
        }
        Ok(Issue {
            number: Arc::new(IssueNumber(number)),
            title: said.title,
            labels: said.labels,
        })
    }
}

impl Pull {
    fn of(said: list_work_response::Pull) -> Result<Pull, Unanswered> {
        let list_work_response::Pull {
            number,
            title,
            draft,
            branch,
            author,
            mergeability,
        } = said;
        let number = WirePullNumber::of(number)
            .ok_or_else(|| Unanswered::unread("an issue or pull request of number 0"))?;
        check_title(number, &title).map_err(Unanswered::unread)?;
        check_name(WorkField::Branch(number), &branch).map_err(Unanswered::unread)?;
        if let Some(author) = &author {
            check_name(WorkField::Author(number), author).map_err(Unanswered::unread)?;
        }
        let mergeability = Mergeability::of(mergeability)?;
        Ok(Pull {
            number: Arc::new(PullNumber(number)),
            title,
            draft,
            branch,
            author,
            mergeability,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
#[uniffi::export(Eq, Hash)]
pub struct Marked {
    pub issues: Vec<Arc<IssueNumber>>,
    pub pulls: Vec<Arc<PullNumber>>,
}

impl Marked {
    pub(crate) fn none() -> Marked {
        Marked {
            issues: Vec::new(),
            pulls: Vec::new(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.issues.is_empty() && self.pulls.is_empty()
    }

    pub(crate) fn validate(&self) -> Result<(), Unanswered> {
        if self.issues.len() > LISTED_MAX {
            return Err(Unanswered::refused(format!(
                "marked: at most {LISTED_MAX} issues"
            )));
        }
        if self.pulls.len() > LISTED_MAX {
            return Err(Unanswered::refused(format!(
                "marked: at most {LISTED_MAX} pull requests"
            )));
        }
        let mut seen_issues = BTreeSet::new();
        for issue in &self.issues {
            if !seen_issues.insert(issue.0) {
                return Err(Unanswered::refused(format!(
                    "marked: {} is among the issues twice",
                    issue.0
                )));
            }
        }
        let mut seen_pulls = BTreeSet::new();
        for pull in &self.pulls {
            if !seen_pulls.insert(pull.0) {
                return Err(Unanswered::refused(format!(
                    "marked: {} is among the pull requests twice",
                    pull.0
                )));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Order {
    pub seen: Vec<u64>,
    pub wanted: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Step {
    Ran { id: String, command: String },
    Denied { id: String },
    Said { text: String },
}

pub(crate) enum Heard {
    Session(String),
    Step(Step),
}

impl Heard {
    pub(crate) fn of(said: api::AskResponse) -> Result<Heard, Unanswered> {
        match said
            .step
            .ok_or_else(|| Unanswered::unread("a step says nothing"))?
        {
            ask_response::Step::Session(id) => Ok(Heard::Session(id)),
            ask_response::Step::Ran(ask_response::Ran { id, command }) => {
                Ok(Heard::Step(Step::Ran { id, command }))
            }
            ask_response::Step::Denied(id) => Ok(Heard::Step(Step::Denied { id })),
            ask_response::Step::Said(text) => Ok(Heard::Step(Step::Said { text })),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
#[uniffi::export(Eq, Hash)]
pub struct Plan {
    pub repository: String,
    pub goes: Vec<Goes>,
    pub kept: Vec<Kept>,
    pub unasked: Vec<Unasked>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
#[uniffi::export(Eq, Hash)]
pub struct Goes {
    pub folder: String,
    pub branch: String,
    pub head: String,
    pub number: Arc<PullNumber>,
    pub pushed: Pushed,
    pub bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum Pushed {
    Nowhere,
    Goes { remote: String, branch: String },
    Stays { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
#[uniffi::export(Eq, Hash)]
pub struct Kept {
    pub folder: String,
    pub number: Arc<PullNumber>,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct Unasked {
    pub folder: String,
    pub why: String,
}

fn pruned_number(number: u32) -> Result<Arc<PullNumber>, Unanswered> {
    PullNumber::of(number).ok_or_else(|| Unanswered::unread("a pruned pull request of number 0"))
}

impl Plan {
    pub(crate) fn of(said: api::PrunesResponse) -> Result<Plan, Unanswered> {
        let api::PrunesResponse {
            repository,
            goes,
            kept,
            unasked,
        } = said;
        let goes = goes
            .into_iter()
            .map(Goes::of)
            .collect::<Result<Vec<_>, _>>()?;
        let kept = kept
            .into_iter()
            .map(|it| {
                Ok(Kept {
                    folder: it.folder,
                    number: pruned_number(it.number)?,
                    why: it.why,
                })
            })
            .collect::<Result<Vec<_>, Unanswered>>()?;
        let unasked = unasked
            .into_iter()
            .map(|it| Unasked {
                folder: it.folder,
                why: it.why,
            })
            .collect();
        Ok(Plan {
            repository,
            goes,
            kept,
            unasked,
        })
    }
}

impl Goes {
    fn of(said: prunes_response::Goes) -> Result<Goes, Unanswered> {
        let pushed = match said.pushed {
            Some(prunes_response::goes::Pushed::Remote(far)) => Pushed::Goes {
                remote: far.remote,
                branch: far.branch,
            },
            Some(prunes_response::goes::Pushed::Stays(why)) => Pushed::Stays { why },
            None => Pushed::Nowhere,
        };
        let prunes_response::Goes {
            folder,
            branch,
            head,
            number,
            bytes,
            ..
        } = said;
        Ok(Goes {
            folder,
            branch,
            head,
            number: pruned_number(number)?,
            pushed,
            bytes,
        })
    }

    pub(crate) fn deleting(self) -> prune_request::Deleting {
        let remote = match self.pushed {
            Pushed::Goes { remote, branch } => {
                Some(prunes_response::RemoteBranch { remote, branch })
            }
            Pushed::Nowhere | Pushed::Stays { .. } => None,
        };
        let Goes {
            folder,
            branch,
            head,
            number,
            ..
        } = self;
        prune_request::Deleting {
            folder,
            branch,
            head,
            number: number.raw(),
            remote,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
#[uniffi::export(Eq, Hash)]
pub enum Pruned {
    Changed { plan: Plan },
    Went { outcomes: Vec<Outcome> },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct Outcome {
    pub folder: String,
    pub came: Came,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum Came {
    Gone,
    WentBut { why: String },
    Stays { why: String },
}

impl Pruned {
    pub(crate) fn of(said: Option<api::PruneResponse>) -> Result<Pruned, Unanswered> {
        let answer = said.and_then(|said| said.answer);
        match answer.ok_or_else(|| Unanswered::unread("it says nothing of how it went"))? {
            prune_response::Answer::Changed(plan) => Ok(Pruned::Changed {
                plan: Plan::of(plan)?,
            }),
            prune_response::Answer::Deleted(deleted) => {
                let outcomes = deleted.outcomes.into_iter().map(Outcome::of);
                Ok(Pruned::Went {
                    outcomes: outcomes.collect::<Result<_, _>>()?,
                })
            }
        }
    }
}

impl Outcome {
    fn of(said: prune_response::Outcome) -> Result<Outcome, Unanswered> {
        use prune_response::outcome::Came as Said;
        let folder = said.folder;
        let came = match said.came {
            Some(Said::Gone(())) => Came::Gone,
            Some(Said::WentBut(why)) => Came::WentBut { why },
            Some(Said::Stays(why)) => Came::Stays { why },
            None => {
                return Err(Unanswered::unread(format!(
                    "it says nothing of how {folder} went"
                )));
            }
        };
        Ok(Outcome { folder, came })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Rebased {
    pub branch: String,
    pub onto: String,
    pub came: Rebase,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Rebase {
    Already,
    Clean {
        ahead: u32,
    },
    Stopped {
        at: Option<String>,
        named: Vec<String>,
        unnamed: u32,
    },
}

impl Rebased {
    pub(crate) fn of(said: Option<api::RebaseResponse>) -> Result<Rebased, Unanswered> {
        let said = said.ok_or_else(|| Unanswered::unread("it ended with no rebase"))?;
        let came = match said
            .came
            .ok_or_else(|| Unanswered::unread("it says nothing of how it came out"))?
        {
            rebase_response::Came::Already(()) => Rebase::Already,
            rebase_response::Came::Clean(rebase_response::Clean { ahead }) => {
                Rebase::Clean { ahead }
            }
            rebase_response::Came::Stopped(stopped) => {
                let rebase_response::Stopped {
                    at,
                    conflicted,
                    conflicted_count,
                } = stopped;
                let wanted = usize::try_from(conflicted_count).unwrap_or(usize::MAX);
                let wanted = wanted.min(CONFLICTED_NAMED_MAX);
                if conflicted.len() != wanted {
                    let (named, count) = (conflicted.len(), conflicted_count);
                    let why =
                        format!("it names {named} files of the {count} in conflict, not {wanted}");
                    return Err(Unanswered::unread(why));
                }
                let named = u32::try_from(conflicted.len());
                let named = named.expect("at most CONFLICTED_NAMED_MAX files are named");
                assert!(named <= conflicted_count);
                Rebase::Stopped {
                    at,
                    named: conflicted,
                    unnamed: conflicted_count - named,
                }
            }
        };
        if let Some(rebase_response::StatusRefresh::RefreshedAt(version)) = said.status_refresh
            && let Err(why) = lune_protocol::watch::LocalVersion::of_api(version)
        {
            return Err(Unanswered::unread(format!(
                "it sent an invalid refresh version: {why}"
            )));
        }
        Ok(Rebased {
            branch: said.branch,
            onto: said.onto,
            came,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct IssueRepository {
    pub remote: String,
    pub repository: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Filed {
    pub url: String,
    pub title: String,
}

impl Filed {
    pub(crate) fn of(said: Option<api::FileIssueResponse>) -> Result<Filed, Unanswered> {
        let said = said.ok_or_else(|| Unanswered::unread("it ended with no issue"))?;
        Ok(Filed {
            url: said.url,
            title: said.title,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, uniffi::Record)]
pub struct TalkBrief {
    pub session: Option<String>,
    pub briefed_at: Option<SystemTime>,
    pub brief: Option<String>,
    pub preparing: bool,
}

impl TalkBrief {
    pub(crate) fn of(said: api::TalkBriefResponse) -> TalkBrief {
        TalkBrief {
            session: said.session,
            briefed_at: said.briefed_at.and_then(|ts| SystemTime::try_from(ts).ok()),
            brief: said.brief,
            preparing: said.preparing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_that_goes_is_deleted_with_what_was_pushed_of_it_and_nothing_else() {
        let far = prunes_response::RemoteBranch {
            remote: "origin".to_owned(),
            branch: "fix".to_owned(),
        };
        let said = |pushed| prunes_response::Goes {
            folder: "/w/lune/fix".to_owned(),
            branch: "fix".to_owned(),
            head: "abc".to_owned(),
            number: 7,
            pushed,
            bytes: Some(4096),
        };
        let pushed = Goes::of(said(Some(prunes_response::goes::Pushed::Remote(
            far.clone(),
        ))))
        .unwrap();
        assert_eq!(
            pushed.pushed,
            Pushed::Goes {
                remote: "origin".to_owned(),
                branch: "fix".to_owned()
            }
        );
        assert_eq!(pushed.deleting().remote, Some(far));
        let stays = Goes::of(said(Some(prunes_response::goes::Pushed::Stays(
            "forked".to_owned(),
        ))))
        .unwrap();
        assert_eq!(stays.deleting().remote, None);
        let local = Goes::of(said(None)).unwrap().deleting();
        assert_eq!(
            (local.folder.as_str(), local.number, local.remote),
            ("/w/lune/fix", 7, None)
        );
        let zero = prunes_response::Goes {
            number: 0,
            ..said(None)
        };
        assert!(matches!(Goes::of(zero), Err(Unanswered::InDoubt { .. })));
        let zero_kept = api::PrunesResponse {
            repository: "/w".to_owned(),
            goes: Vec::new(),
            kept: vec![prunes_response::Kept {
                folder: "/w/lune/fix".to_owned(),
                number: 0,
                why: "view".to_owned(),
            }],
            unasked: Vec::new(),
        };
        assert!(matches!(
            Plan::of(zero_kept),
            Err(Unanswered::InDoubt { .. })
        ));
    }

    #[test]
    fn a_worktree_made_by_a_luned_too_old_to_read_what_it_opens_runs_a_shell() {
        use make_worktree_response::Landed as Said;
        let said = |landed| {
            Some(api::MakeWorktreeResponse {
                landed: Some(landed),
            })
        };
        assert_eq!(
            Landed::of(said(Said::Made(4))),
            Ok(Landed::Shell { worktree: 4 })
        );
        assert_eq!(
            Landed::of(said(Said::Started(4))),
            Ok(Landed::Started { worktree: 4 })
        );
        assert_eq!(
            Landed::of(said(Said::Found(4))),
            Ok(Landed::Found { worktree: 4 })
        );
    }

    #[test]
    fn a_rebase_stopped_names_its_conflicts_up_to_the_most_and_counts_the_rest() {
        let stopped = |named: usize, count| {
            let conflicted = (0..named).map(|file| format!("f{file}")).collect();
            let stopped = rebase_response::Stopped {
                at: None,
                conflicted,
                conflicted_count: count,
            };
            let came = Some(rebase_response::Came::Stopped(stopped));
            Rebased::of(Some(api::RebaseResponse {
                came,
                ..api::RebaseResponse::default()
            }))
        };
        let unnamed = |rebased: Result<Rebased, Unanswered>| match rebased.unwrap().came {
            Rebase::Stopped { named, unnamed, .. } => (named.len(), unnamed),
            came => panic!("the rebase stopped: {came:?}"),
        };
        assert_eq!(unnamed(stopped(3, 3)), (3, 0));
        assert_eq!(
            unnamed(stopped(CONFLICTED_NAMED_MAX, 30)),
            (CONFLICTED_NAMED_MAX, 10)
        );
        for (named, count) in [(3, 2), (2, 3), (CONFLICTED_NAMED_MAX + 1, 30)] {
            let unread = matches!(stopped(named, count), Err(Unanswered::InDoubt { .. }));
            assert!(unread, "{named} of {count}");
        }
    }

    #[test]
    fn an_answer_that_says_nothing_is_in_doubt() {
        assert!(matches!(Landed::of(None), Err(Unanswered::InDoubt { .. })));
        assert!(matches!(
            Pruned::of(Some(api::PruneResponse::default())),
            Err(Unanswered::InDoubt { .. })
        ));
        let unsaid = api::RebaseResponse {
            branch: "fix".to_owned(),
            ..api::RebaseResponse::default()
        };
        assert!(matches!(
            Rebased::of(Some(unsaid)),
            Err(Unanswered::InDoubt { .. })
        ));
    }

    #[test]
    fn listed_pulls_carry_mergeability_and_validate_bounds() {
        let pull = |number, branch: &str, author: Option<&str>, mergeability: i32| {
            list_work_response::Pull {
                number,
                title: "Fix".to_owned(),
                draft: false,
                branch: branch.to_owned(),
                author: author.map(str::to_owned),
                mergeability,
            }
        };
        let of = |pulls, more_pulls| {
            let work = list_work_response::Work {
                issues: Some(list_work_response::work::Issues::Off(())),
                pulls,
                more_pulls,
            };
            Listed::of(Some(api::ListWorkResponse {
                listed: Some(list_work_response::Listed::Work(work)),
            }))
        };
        let ok = of(
            vec![
                pull(12, "a", None, api::Mergeability::Conflicting.into()),
                pull(13, "b", Some("me"), api::Mergeability::Mergeable.into()),
                pull(14, "c", None, api::Mergeability::Unknown.into()),
                pull(15, "d", None, api::Mergeability::Unspecified.into()),
            ],
            false,
        );
        assert_eq!(
            ok,
            Ok(Listed::Work {
                issues: Issues::Off,
                pulls: vec![
                    Pull {
                        number: PullNumber::of(12).unwrap(),
                        title: "Fix".to_owned(),
                        draft: false,
                        branch: "a".to_owned(),
                        author: None,
                        mergeability: Mergeability::Conflicting,
                    },
                    Pull {
                        number: PullNumber::of(13).unwrap(),
                        title: "Fix".to_owned(),
                        draft: false,
                        branch: "b".to_owned(),
                        author: Some("me".to_owned()),
                        mergeability: Mergeability::Mergeable,
                    },
                    Pull {
                        number: PullNumber::of(14).unwrap(),
                        title: "Fix".to_owned(),
                        draft: false,
                        branch: "c".to_owned(),
                        author: None,
                        mergeability: Mergeability::Unknown,
                    },
                    Pull {
                        number: PullNumber::of(15).unwrap(),
                        title: "Fix".to_owned(),
                        draft: false,
                        branch: "d".to_owned(),
                        author: None,
                        mergeability: Mergeability::Untold,
                    },
                ],
                more_pulls: false,
            })
        );
        let invalid = [
            of(vec![pull(0, "a", None, 0)], false),
            of(vec![pull(1, "", None, 0)], false),
            of(vec![pull(1, "a", Some(""), 0)], false),
            of(vec![pull(1, "a", None, 99)], false),
            of(vec![pull(1, "a", None, 0)], true),
        ];
        for bad in invalid {
            assert!(
                matches!(bad, Err(Unanswered::InDoubt { .. })),
                "expected unread error, got {bad:?}"
            );
        }
    }

    #[test]
    fn phone_formats_typed_pull_and_issue_numbers_and_rejects_zero() {
        assert_eq!(PullNumber::of(42).unwrap().label(), "!42");
        assert_eq!(IssueNumber::of(42).unwrap().label(), "#42");
        assert_eq!(PullNumber::of(0), None);
        assert_eq!(IssueNumber::of(0), None);
        let dup = Marked {
            issues: vec![IssueNumber::of(5).unwrap(), IssueNumber::of(5).unwrap()],
            pulls: Vec::new(),
        };
        assert!(matches!(dup.validate(), Err(Unanswered::Refused { .. })));
    }
}
