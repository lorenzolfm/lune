use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::SystemTime;

use crate::api::{
    self, ask_response, list_work_response, make_worktree_response, waiting_response,
};
use lune_protocol::github::{
    GitHubIssuePage, IssueNumber as WireIssueNumber, Mergeability as WireMergeability,
    PullNumber as WirePullNumber,
};
use lune_protocol::talk::BriefError;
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

#[uniffi::export]
#[must_use]
pub fn issue_number_from_raw(raw: u32) -> Option<Arc<IssueNumber>> {
    WireIssueNumber::of(raw).map(|number| Arc::new(IssueNumber(number)))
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

#[uniffi::export]
#[must_use]
pub fn pull_number_from_raw(raw: u32) -> Option<Arc<PullNumber>> {
    WirePullNumber::of(raw).map(|number| Arc::new(PullNumber(number)))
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

#[derive(Clone, Debug, Default, PartialEq, Eq, uniffi::Record)]
pub struct TalkBrief {
    pub session: Option<String>,
    pub briefed_at: Option<SystemTime>,
    pub brief: Option<String>,
    pub preparing: bool,
    pub error: Option<String>,
}

impl TalkBrief {
    pub(crate) fn of(said: api::TalkBriefResponse) -> TalkBrief {
        TalkBrief {
            session: said.session,
            briefed_at: said.briefed_at.and_then(|ts| SystemTime::try_from(ts).ok()),
            brief: said.brief,
            preparing: said.preparing,
            error: said
                .error
                .as_deref()
                .and_then(BriefError::from_message)
                .map(String::from),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum OvernightOrderState {
    Queued,
    Held { why: String },
    Starting,
    Left { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct OvernightOrder {
    pub issue_url: String,
    pub repository: String,
    pub issue_number: u32,
    pub night: String,
    pub state: OvernightOrderState,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct OvernightQueueLimits {
    pub from: String,
    pub until: String,
    pub free_gib: u32,
    pub per_build_gib: u32,
    pub min_percent: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum OvernightAdmission {
    Open { limits: OvernightQueueLimits },
    Stopped { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct OvernightQueue {
    pub orders: Vec<OvernightOrder>,
    pub admission: OvernightAdmission,
    pub notices: Vec<String>,
}

impl OvernightOrder {
    fn of(said: api::OvernightOrder) -> Result<OvernightOrder, Unanswered> {
        use api::overnight_order::State;
        let issue = GitHubIssuePage::parse(&said.issue_url)
            .map_err(|why| Unanswered::unread(format!("an overnight order's issue: {why}")))?;
        let state = said
            .state
            .ok_or_else(|| Unanswered::unread("an overnight order with no known state"))?;
        Ok(OvernightOrder {
            issue_url: issue.url().to_owned(),
            repository: issue.repository().to_string(),
            issue_number: issue.number().get().get(),
            night: said.night,
            state: match state {
                State::Queued(()) => OvernightOrderState::Queued,
                State::Held(why) => OvernightOrderState::Held { why },
                State::Starting(()) => OvernightOrderState::Starting,
                State::Left(why) => OvernightOrderState::Left { why },
            },
        })
    }
}

impl OvernightQueue {
    pub(crate) fn of(
        said: Option<api::ListOvernightQueueResponse>,
    ) -> Result<OvernightQueue, Unanswered> {
        use api::list_overnight_queue_response::Admission;
        let said = said.ok_or_else(|| Unanswered::unread("no overnight queue"))?;
        let admission = said
            .admission
            .ok_or_else(|| Unanswered::unread("an overnight queue with no limits"))?;
        Ok(OvernightQueue {
            orders: said
                .orders
                .into_iter()
                .map(OvernightOrder::of)
                .collect::<Result<_, _>>()?,
            admission: match admission {
                Admission::Limits(limits) => OvernightAdmission::Open {
                    limits: OvernightQueueLimits {
                        from: limits.from,
                        until: limits.until,
                        free_gib: limits.free_gib,
                        per_build_gib: limits.per_build_gib,
                        min_percent: limits.min_percent,
                    },
                },
                Admission::Stopped(why) => OvernightAdmission::Stopped { why },
            },
            notices: said.notices,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn an_answer_that_says_nothing_is_in_doubt() {
        assert!(matches!(Landed::of(None), Err(Unanswered::InDoubt { .. })));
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
                        number: pull_number_from_raw(12).unwrap(),
                        title: "Fix".to_owned(),
                        draft: false,
                        branch: "a".to_owned(),
                        author: None,
                        mergeability: Mergeability::Conflicting,
                    },
                    Pull {
                        number: pull_number_from_raw(13).unwrap(),
                        title: "Fix".to_owned(),
                        draft: false,
                        branch: "b".to_owned(),
                        author: Some("me".to_owned()),
                        mergeability: Mergeability::Mergeable,
                    },
                    Pull {
                        number: pull_number_from_raw(14).unwrap(),
                        title: "Fix".to_owned(),
                        draft: false,
                        branch: "c".to_owned(),
                        author: None,
                        mergeability: Mergeability::Unknown,
                    },
                    Pull {
                        number: pull_number_from_raw(15).unwrap(),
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
        assert_eq!(pull_number_from_raw(42).unwrap().label(), "!42");
        assert_eq!(issue_number_from_raw(42).unwrap().label(), "#42");
        assert_eq!(pull_number_from_raw(0), None);
        assert_eq!(issue_number_from_raw(0), None);
        let dup = Marked {
            issues: vec![
                issue_number_from_raw(5).unwrap(),
                issue_number_from_raw(5).unwrap(),
            ],
            pulls: Vec::new(),
        };
        assert!(matches!(dup.validate(), Err(Unanswered::Refused { .. })));
    }

    #[test]
    fn talk_brief_preserves_text_and_forwards_only_the_error_summary() {
        let ok = TalkBrief::of(api::TalkBriefResponse {
            session: Some("s1".to_owned()),
            briefed_at: None,
            brief: Some("All clear".to_owned()),
            preparing: false,
            error: None,
        });
        assert_eq!(ok.error, None);
        assert_eq!(ok.brief.as_deref(), Some("All clear"));

        let blank = TalkBrief::of(api::TalkBriefResponse {
            error: Some("   \n\t ".to_owned()),
            ..Default::default()
        });
        assert_eq!(blank.error, None);

        let failed = TalkBrief::of(api::TalkBriefResponse {
            error: Some("failure\rdetails".to_owned()),
            brief: Some("previous brief".to_owned()),
            ..Default::default()
        });
        assert_eq!(failed.error.as_deref(), Some("failure"));
        assert_eq!(failed.brief.as_deref(), Some("previous brief"));
    }

    fn overnight_order(state: Option<api::overnight_order::State>) -> api::OvernightOrder {
        api::OvernightOrder {
            repo: "/tmp/repo".to_owned(),
            issue_url: "https://github.com/o/r/issues/7".to_owned(),
            night: "2026-06-01".to_owned(),
            state,
        }
    }

    #[test]
    fn overnight_queue_maps_states_limits_and_notices() {
        use api::list_overnight_queue_response::Admission;
        use api::overnight_order::State;
        let said = api::ListOvernightQueueResponse {
            orders: vec![
                overnight_order(Some(State::Held("waiting for quota".to_owned()))),
                overnight_order(Some(State::Starting(()))),
            ],
            admission: Some(Admission::Limits(api::OvernightQueueLimits {
                from: "22:00".to_owned(),
                until: "07:00".to_owned(),
                free_gib: 10,
                per_build_gib: 20,
                min_percent: 25,
            })),
            notices: vec!["brief_at ignored".to_owned()],
        };
        let mapped = OvernightQueue::of(Some(said.clone())).unwrap();
        assert_eq!(mapped.orders.len(), 2);
        assert_eq!(
            mapped.orders[0].state,
            OvernightOrderState::Held {
                why: "waiting for quota".to_owned()
            }
        );
        assert_eq!(mapped.orders[0].repository, "o/r");
        assert_eq!(mapped.orders[0].issue_number, 7);
        assert_eq!(mapped.orders[1].state, OvernightOrderState::Starting);
        let OvernightAdmission::Open { limits } = &mapped.admission else {
            panic!("the queue is open");
        };
        assert_eq!(limits.per_build_gib, 20);
        assert_eq!(mapped.notices, ["brief_at ignored"]);

        let stopped = OvernightQueue::of(Some(api::ListOvernightQueueResponse {
            admission: Some(Admission::Stopped("bad settings".to_owned())),
            ..said.clone()
        }));
        assert_eq!(
            stopped.unwrap().admission,
            OvernightAdmission::Stopped {
                why: "bad settings".to_owned()
            }
        );

        assert!(OvernightQueue::of(None).is_err());
        assert!(
            OvernightQueue::of(Some(api::ListOvernightQueueResponse {
                admission: None,
                ..said.clone()
            }))
            .is_err()
        );
        assert!(
            OvernightQueue::of(Some(api::ListOvernightQueueResponse {
                orders: vec![overnight_order(None)],
                ..said
            }))
            .is_err()
        );
    }
}
