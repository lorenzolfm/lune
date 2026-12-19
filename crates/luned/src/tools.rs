use std::io;

use lune_domain::projects::Dir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Zoxide,
    Gh,
}

impl Tool {
    const fn missing(self) -> &'static str {
        match self {
            Tool::Zoxide => {
                "zoxide is not on the PATH (install zoxide, e.g. with `brew install zoxide`)"
            }
            Tool::Gh => "gh is not on the PATH (install GitHub CLI, then run `gh auth login`)",
        }
    }
}

#[must_use]
pub fn unrun(tool: Tool, context: &str, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        return tool.missing().to_owned();
    }
    format!("{context} could not be run: {error}")
}

#[must_use]
pub fn gh_failed(context: &str, why: &str) -> String {
    if is_gh_auth_error(why) {
        return format!("{context}: GitHub CLI is not authenticated; run `gh auth login` ({why})");
    }
    format!("{context}: {why}")
}

fn is_gh_auth_error(why: &str) -> bool {
    const MARKERS: [&str; 7] = [
        "not logged into",
        "gh auth login",
        "authentication failed",
        "no oauth token",
        "bad credentials",
        "http 401",
        "token is invalid",
    ];
    let lower = why.to_ascii_lowercase();
    MARKERS.iter().any(|marker| lower.contains(marker))
}

#[must_use]
pub(crate) fn git_folder_apart(dir: &Dir, repository: Option<&str>) -> String {
    format!(
        "{dir} is in a clone{} whose git folder lies outside it, like a submodule's, so lune \
         makes no worktree of it; {}",
        of(repository),
        clone_first(repository)
    )
}

#[must_use]
pub(crate) fn bare_elsewhere(dir: &Dir, repository: Option<&str>) -> String {
    format!(
        "{dir} is in a bare clone{} that is not a .bare, and wt would make the worktree inside \
         it; {}",
        of(repository),
        clone_first(repository)
    )
}

#[must_use]
pub(crate) fn no_clone_found(repository: &str) -> String {
    format!(
        "no session works in {repository}, nor does zoxide know a clone of it; {}",
        clone_first(Some(repository))
    )
}

fn of(repository: Option<&str>) -> String {
    repository.map_or_default(|repository| format!(" of {repository}"))
}

fn clone_first(repository: Option<&str>) -> String {
    let url = repository.map_or_else(
        || "<url>".to_owned(),
        |repository| format!("https://github.com/{repository}"),
    );
    format!("clone it first with `wt clone {url}`")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(path: &str) -> Dir {
        Dir::parse(path).expect("valid dir")
    }

    #[test]
    fn a_missing_tool_is_told_from_one_that_did_not_run() {
        let missing = io::Error::from(io::ErrorKind::NotFound);
        assert_eq!(
            unrun(Tool::Zoxide, "zoxide", &missing),
            "zoxide is not on the PATH (install zoxide, e.g. with `brew install zoxide`)"
        );
        assert_eq!(
            unrun(Tool::Gh, "gh issue view", &missing),
            "gh is not on the PATH (install GitHub CLI, then run `gh auth login`)"
        );
        let denied = io::Error::new(io::ErrorKind::PermissionDenied, "permission denied");
        assert_eq!(
            unrun(Tool::Gh, "gh issue view", &denied),
            "gh issue view could not be run: permission denied"
        );
    }

    #[test]
    fn gh_auth_errors_suggest_gh_auth_login() {
        let cases = [
            "To get started with GitHub CLI, please run:  gh auth login",
            "not logged into any GitHub hosts",
            "HTTP 401: Bad credentials",
            "authentication failed",
        ];
        for why in cases {
            let message = gh_failed("gh issue view", why);
            assert!(
                message.contains("not authenticated; run `gh auth login`"),
                "expected auth hint for {why:?}, got {message:?}"
            );
        }

        let other = gh_failed("gh issue view", "Could not resolve to an issue");
        assert_eq!(other, "gh issue view: Could not resolve to an issue");
    }

    #[test]
    fn a_clone_lune_makes_no_worktree_of_says_why_and_how_to_clone_it() {
        assert_eq!(
            git_folder_apart(&dir("/w/cdk/src"), Some("cashubtc/cdk")),
            "/w/cdk/src is in a clone of cashubtc/cdk whose git folder lies outside it, \
             like a submodule's, so lune makes no worktree of it; clone it first with \
             `wt clone https://github.com/cashubtc/cdk`"
        );
        assert_eq!(
            bare_elsewhere(&dir("/w/infra"), None),
            "/w/infra is in a bare clone that is not a .bare, and wt would make the worktree \
             inside it; clone it first with `wt clone <url>`"
        );
        assert_eq!(
            no_clone_found("cashubtc/cdk"),
            "no session works in cashubtc/cdk, nor does zoxide know a clone of it; clone it \
             first with `wt clone https://github.com/cashubtc/cdk`"
        );
    }
}
