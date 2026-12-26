use std::fmt;

use lune_protocol::github::{GitHubIssuePage, IssuePage, PullPage};
use lune_protocol::linear::LinearIssuePage;
use lune_protocol::program_status::is_invisible_formatting;
use serde::{Deserialize, Serialize};

use super::ELLIPSIS;

pub const FLOW_TITLE_CHARS_MAX: usize = 256;

const _: () = assert!(FLOW_TITLE_CHARS_MAX > 1);

pub const TACKLE: &str = "Tackle";

const LINK_ENDS: [char; 4] = ['.', ',', ';', ':'];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FlowTitle(String);

impl FlowTitle {
    #[must_use]
    pub fn folded(raw: &str) -> Option<FlowTitle> {
        let mut title = String::new();
        let mut chars_count = 0;
        for word in raw.split_whitespace() {
            let mut spaced = title.is_empty();
            for shown in word.chars().filter(|c| !is_invisible_formatting(*c)) {
                if !spaced {
                    title.push(' ');
                    chars_count += 1;
                    spaced = true;
                }
                title.push(shown);
                chars_count += 1;
                if chars_count > FLOW_TITLE_CHARS_MAX {
                    return Some(FlowTitle::cut(&title));
                }
            }
        }
        assert!(chars_count <= FLOW_TITLE_CHARS_MAX);
        (!title.is_empty()).then_some(FlowTitle(title))
    }

    fn cut(title: &str) -> FlowTitle {
        assert!(title.chars().count() > FLOW_TITLE_CHARS_MAX);
        let kept: String = title.chars().take(FLOW_TITLE_CHARS_MAX - 1).collect();
        let cut = format!("{}{ELLIPSIS}", kept.trim_end());
        assert!(cut.chars().count() <= FLOW_TITLE_CHARS_MAX);
        FlowTitle(cut)
    }

    #[must_use]
    pub fn of_prompt(prompt: &str) -> Option<FlowTitle> {
        prompt.lines().find_map(FlowTitle::folded)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for FlowTitle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for FlowTitle {
    type Error = String;

    fn try_from(raw: String) -> Result<FlowTitle, String> {
        FlowTitle::folded(&raw).ok_or_else(|| "a flow title shows nothing".to_owned())
    }
}

impl From<FlowTitle> for String {
    fn from(title: FlowTitle) -> String {
        title.0
    }
}

#[must_use]
pub fn issue_asked(prompt: &str) -> Option<IssuePage> {
    let line = prompt.lines().map(str::trim).find(|it| !it.is_empty())?;
    let mut words = line.split_whitespace();
    let first = words.next()?;
    if first.eq_ignore_ascii_case(TACKLE) {
        return issue_linked(words.next()?);
    }
    if words.next().is_some() {
        return None;
    }
    issue_linked(first)
}

fn issue_linked(link: &str) -> Option<IssuePage> {
    let link = link.trim_end_matches(LINK_ENDS);
    if let Some(page) = LinearIssuePage::parse_link(link) {
        return Some(IssuePage::Linear(page));
    }
    let page = link.split(['?', '#']).next()?.trim_end_matches('/');
    GitHubIssuePage::parse(page).ok().map(IssuePage::GitHub)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullTitle {
    #[serde(with = "super::pull_page")]
    page: PullPage,
    title: FlowTitle,
}

impl PullTitle {
    #[must_use]
    pub const fn new(page: PullPage, title: FlowTitle) -> PullTitle {
        PullTitle { page, title }
    }

    #[must_use]
    pub const fn page(&self) -> &PullPage {
        &self.page
    }

    #[must_use]
    pub const fn title(&self) -> &FlowTitle {
        &self.title
    }

    #[must_use]
    pub fn names(&self, page: &PullPage) -> bool {
        self.page.number() == page.number() && self.page.same_repository(page)
    }

    #[must_use]
    pub fn names_same_pull(&self, other: &PullTitle) -> bool {
        self.names(&other.page)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullNamed {
    pub title: PullTitle,
    pub open: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::FlowHarness;
    use crate::flows::{
        CheckoutLocation, FlowEntry, FlowEvent, FlowMode, FlowRegistry, FlowRun, FlowSpec, GitOid,
        MergeStateStatus, Mergeable, PrOpening, PrSnapshot, PrState,
    };
    use crate::git::{OsDir, ShortBranch};
    use crate::projects::{Dir, WorktreeId};

    const PULL: &str = "https://github.com/o/r/pull/42";

    fn worktree() -> WorktreeId {
        WorktreeId::of(1).unwrap()
    }

    fn started(entry: FlowEntry) -> FlowRegistry {
        let mut registry = FlowRegistry::default();
        registry
            .start(
                worktree(),
                FlowSpec::default_spec(),
                FlowMode::Unattended,
                FlowHarness::ClaudeCode,
                entry,
            )
            .unwrap();
        registry
    }

    fn prompted(prompt: &str) -> FlowRegistry {
        started(FlowEntry::Implement {
            prompt: prompt.to_owned(),
            pr: PrOpening::default(),
        })
    }

    fn title(raw: &str) -> FlowTitle {
        FlowTitle::folded(raw).unwrap()
    }

    fn pull(url: &str, raw: &str, open: bool) -> PullNamed {
        PullNamed {
            title: PullTitle::new(PullPage::parse(url).unwrap(), title(raw)),
            open,
        }
    }

    fn shown(registry: &FlowRegistry) -> Option<String> {
        let summary = registry.summary(worktree()).unwrap();
        assert_eq!(summary.title, registry.get(worktree()).unwrap().title());
        summary.title.map(String::from)
    }

    fn run(registry: &FlowRegistry) -> FlowRun {
        registry.get(worktree()).unwrap().clone()
    }

    #[test]
    fn a_flow_from_an_issue_goes_by_no_link_but_the_issue_s_title_then_its_pull_request_s() {
        let mut registry = prompted("Tackle https://github.com/o/r/issues/7\n\nKeep it small.");
        let issue = run(&registry).untitled_issue().unwrap();
        assert_eq!(issue.url(), "https://github.com/o/r/issues/7");
        assert_eq!(shown(&registry), None);

        assert!(registry.name_issue(worktree(), &issue, title("Show what each ship is doing")));
        assert!(!registry.name_issue(worktree(), &issue, title("Show what each ship is doing")));
        assert_eq!(
            shown(&registry).as_deref(),
            Some("Show what each ship is doing")
        );
        assert_eq!(run(&registry).untitled_issue(), None);

        assert!(registry.name_pull(worktree(), &pull(PULL, "Lead ship rows with a title", true)));
        assert!(!registry.name_pull(worktree(), &pull(PULL, "Lead ship rows with a title", true)));
        assert_eq!(
            shown(&registry).as_deref(),
            Some("Lead ship rows with a title")
        );

        assert!(registry.name_pull(worktree(), &pull(PULL, "Lead with the work", true)));
        assert_eq!(shown(&registry).as_deref(), Some("Lead with the work"));
        assert!(registry.name_pull(worktree(), &pull(PULL, "Lead with the title", false)));
        assert_eq!(shown(&registry).as_deref(), Some("Lead with the title"));
    }

    #[test]
    fn only_the_issue_a_flow_was_asked_for_names_it() {
        let other = issue_asked("Tackle https://github.com/o/r/issues/8").unwrap();
        for mut registry in [
            prompted("Tackle https://github.com/o/r/issues/7"),
            prompted("Cache proofs between runs"),
            started(FlowEntry::PullRequest),
        ] {
            let before = shown(&registry);
            assert!(!registry.name_issue(worktree(), &other, title("Another issue")));
            assert_eq!(shown(&registry), before);
        }
        let gone = WorktreeId::of(2).unwrap();
        assert!(!FlowRegistry::default().name_issue(gone, &other, title("Another issue")));
    }

    #[test]
    fn a_typed_flow_goes_by_its_first_line_and_a_pull_request_flow_by_none() {
        let typed = prompted("\n  Cache proofs between runs\n\nKeep it small.");
        assert_eq!(shown(&typed).as_deref(), Some("Cache proofs between runs"));
        assert_eq!(run(&typed).asked_issue(), None);
        assert_eq!(run(&typed).untitled_issue(), None);

        let mut on_pull = started(FlowEntry::PullRequest);
        assert_eq!(shown(&on_pull), None);
        assert!(on_pull.name_pull(worktree(), &pull(PULL, "Lead with the work", true)));
        assert_eq!(shown(&on_pull).as_deref(), Some("Lead with the work"));
    }

    #[test]
    fn a_pull_request_of_an_earlier_flow_names_no_later_one() {
        let mut registry = prompted("Cache proofs between runs");
        let earlier = pull("https://github.com/o/r/pull/41", "An older change", false);
        assert!(!registry.name_pull(worktree(), &earlier));
        assert_eq!(
            shown(&registry).as_deref(),
            Some("Cache proofs between runs")
        );

        let known = PullPage::parse(PULL).unwrap();
        let held = registry.flows.get_mut(&worktree()).unwrap();
        held.last_pr_url = Some(known);
        let open = pull("https://github.com/o/r/pull/41", "An older change", true);
        assert!(!registry.name_pull(worktree(), &open));
        assert!(registry.name_pull(worktree(), &pull(PULL, "Cache proofs", true)));
        assert_eq!(shown(&registry).as_deref(), Some("Cache proofs"));

        let next = PullPage::parse("https://github.com/o/r/pull/43").unwrap();
        registry.flows.get_mut(&worktree()).unwrap().last_pr_url = Some(next);
        assert_eq!(
            shown(&registry).as_deref(),
            Some("Cache proofs between runs")
        );
    }

    #[test]
    fn a_poll_names_a_flow_that_goes_by_no_pull_request_and_renames_none() {
        let mut registry = prompted("Tackle https://github.com/o/r/issues/7");
        let polled = |registry: &mut FlowRegistry, raw: &str| {
            let snapshot = PrSnapshot {
                location: CheckoutLocation {
                    folder: Dir::parse("/repo/first").unwrap(),
                    common_dir: OsDir::parse("/repo/.git").unwrap(),
                    branch: ShortBranch::parse("first").unwrap(),
                },
                url: PullPage::parse(PULL).unwrap(),
                title: Some(title(raw)),
                state: PrState::Open,
                head_oid: GitOid::parse(&"1".repeat(40)).unwrap(),
                base_name: "main".to_owned(),
                mergeable: Mergeable::Mergeable,
                merge_state: MergeStateStatus::Clean,
                checks: None,
            };
            let now_secs = 1;
            let event = FlowEvent::PrSnapshot { snapshot, now_secs };
            let _ = registry.handle(worktree(), event, now_secs);
            shown(registry)
        };
        let first = Some("Lead with the work".to_owned());
        assert_eq!(polled(&mut registry, "Lead with the work"), first);
        assert_eq!(polled(&mut registry, "An older title"), first);
        assert!(registry.name_pull(worktree(), &pull(PULL, "Lead with the title", true)));
        assert_eq!(
            polled(&mut registry, "Lead with the work").as_deref(),
            Some("Lead with the title")
        );
    }

    #[test]
    fn titles_are_kept_with_the_flow_and_one_saved_without_them_still_loads() {
        let mut registry = prompted("Tackle https://github.com/o/r/issues/7");
        let untitled = serde_json::to_value(run(&registry)).unwrap();
        for absent in ["issue_title", "pull_title"] {
            assert_eq!(untitled.get(absent), None, "{absent}");
        }
        let old: FlowRun = serde_json::from_value(untitled).unwrap();
        assert_eq!(old, run(&registry));
        assert_eq!(old.title(), None);
        assert!(old.untitled_issue().is_some());

        let issue = old.asked_issue().unwrap();
        assert!(registry.name_issue(worktree(), &issue, title("Show what each ship is doing")));
        for named in ["Show what each ship is doing", "Lead with the work"] {
            let saved = serde_json::to_value(&registry).unwrap();
            let read: FlowRegistry = serde_json::from_value(saved).unwrap();
            assert_eq!(shown(&read).as_deref(), Some(named));
            assert_eq!(run(&read), run(&registry));
            registry.name_pull(worktree(), &pull(PULL, "Lead with the work", true));
        }
    }

    fn folded(raw: &str) -> Option<String> {
        FlowTitle::folded(raw).map(String::from)
    }

    fn asked(prompt: &str) -> Option<String> {
        issue_asked(prompt).map(|page| page.url().to_owned())
    }

    #[test]
    fn a_title_is_one_line_of_shown_characters() {
        assert_eq!(
            folded("  Show  what\teach\r\nship is doing "),
            Some("Show what each ship is doing".to_owned())
        );
        assert_eq!(
            folded("a\u{1b}[31m red \u{202e}title\u{200b}\u{7}"),
            Some("a[31m red title".to_owned())
        );
        assert_eq!(folded("証明を\u{3000}保存"), Some("証明を 保存".to_owned()));
        for nothing in ["", " \n\t", "\u{200b} \u{7}", "\u{202e}"] {
            assert_eq!(folded(nothing), None, "{nothing:?}");
        }
    }

    #[test]
    fn a_title_is_cut_only_past_its_bound() {
        let whole = "é".repeat(FLOW_TITLE_CHARS_MAX);
        assert_eq!(folded(&whole), Some(whole.clone()));

        let cut = folded(&format!("{whole}é")).unwrap();
        assert_eq!(cut.chars().count(), FLOW_TITLE_CHARS_MAX);
        assert!(cut.ends_with("é…"), "{cut}");
        assert_eq!(folded(&cut), Some(cut.clone()));

        let spaced = format!("{} {}", "a".repeat(FLOW_TITLE_CHARS_MAX - 2), "b".repeat(9));
        assert_eq!(
            folded(&spaced),
            Some(format!("{}…", "a".repeat(FLOW_TITLE_CHARS_MAX - 2)))
        );
    }

    #[test]
    fn a_kept_title_is_cleaned_again_as_it_is_read() {
        let read: FlowTitle = serde_json::from_str("\" two\\nlines\\u0007 \"").unwrap();
        assert_eq!(read.as_str(), "two lines");
        assert!(serde_json::from_str::<FlowTitle>("\" \"").is_err());
    }

    #[test]
    fn a_prompt_is_titled_by_its_first_line_that_shows_anything() {
        assert_eq!(
            FlowTitle::of_prompt("\n \u{200b}\n  Cache proofs between runs \n\nKeep it small.")
                .map(String::from),
            Some("Cache proofs between runs".to_owned())
        );
        assert_eq!(FlowTitle::of_prompt("\n\n"), None);
    }

    #[test]
    fn a_prompt_that_asks_for_an_issue_names_it() {
        let github = Some("https://github.com/o/r/issues/7".to_owned());
        let linear = Some("https://linear.app/acme/issue/ENG-123".to_owned());
        for prompt in [
            "Tackle https://github.com/o/r/issues/7",
            "\n  tackle https://github.com/o/r/issues/7.\n\nKeep it small.",
            "Tackle https://github.com/o/r/issues/7 but keep it small",
            "https://github.com/o/r/issues/7",
            "https://github.com/o/r/issues/7/#issuecomment-1",
        ] {
            assert_eq!(asked(prompt), github, "{prompt}");
        }
        for prompt in [
            "Tackle https://linear.app/acme/issue/ENG-123",
            "Tackle https://linear.app/acme/issue/eng-123/cache-proofs",
            "https://linear.app/acme/issue/ENG-123/cache-proofs",
        ] {
            assert_eq!(asked(prompt), linear, "{prompt}");
        }
        for prompt in [
            "",
            "Tackle",
            "Tackle the flaky test",
            "Tackle #7",
            "Tackle https://github.com/o/r/pull/7",
            "https://github.com/o/r/issues/7 names the wrong file",
            "Read this first\nTackle https://github.com/o/r/issues/7",
        ] {
            assert_eq!(asked(prompt), None, "{prompt}");
        }
    }
}
