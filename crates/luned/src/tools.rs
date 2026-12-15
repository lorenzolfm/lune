use std::io;

use lune_domain::projects::Dir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Zoxide,
    Eza,
    Gh,
    Wt,
}

impl Tool {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Tool::Zoxide => "zoxide",
            Tool::Eza => "eza",
            Tool::Gh => "gh",
            Tool::Wt => "wt",
        }
    }

    #[must_use]
    pub const fn install_hint(self) -> &'static str {
        match self {
            Tool::Zoxide => {
                "zoxide is not installed (not on PATH); install zoxide (e.g. `brew install zoxide` or `cargo install zoxide`)"
            }
            Tool::Eza => {
                "eza is not installed (not on PATH); install eza (e.g. `brew install eza` or `cargo install eza`)"
            }
            Tool::Gh => {
                "gh is not installed (not on PATH); install GitHub CLI (`gh`) and run `gh auth login`"
            }
            Tool::Wt => "wt is not installed (not on PATH); install `wt` to manage worktree clones",
        }
    }
}

#[must_use]
pub fn unrun(tool: Tool, context: &str, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        return tool.install_hint().to_owned();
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
pub fn git_clone_layout(dir: &Dir, repository: Option<&str>) -> String {
    match repository {
        Some(repository) => format!(
            "{dir} is a standard git clone of {repository} (using .git rather than a wt .bare \
             layout), so wt cannot create worktrees here; run `wt clone \
             https://github.com/{repository}` first"
        ),
        None => format!(
            "{dir} is a standard git clone (using .git rather than a wt .bare layout), so wt \
             cannot create worktrees here; re-clone it with `wt clone <repo-url>` first"
        ),
    }
}

#[must_use]
pub fn bare_elsewhere_layout(dir: &Dir, repository: Option<&str>) -> String {
    match repository {
        Some(repository) => format!(
            "{dir} is a bare clone of {repository} outside a .bare layout, so wt cannot place \
             worktrees beside it; run `wt clone https://github.com/{repository}` first"
        ),
        None => format!(
            "{dir} is a bare repository outside a .bare layout, so wt cannot place worktrees \
             beside it; re-clone it with `wt clone <repo-url>` first"
        ),
    }
}

#[must_use]
pub fn no_clone_found(repository: &str) -> String {
    format!(
        "no session works in {repository}, and zoxide knows no wt clone of it; run `wt clone \
         https://github.com/{repository}` first"
    )
}

#[must_use]
pub fn wt_add_failed(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    let non_wt_layout = lower.contains("not a bare")
        || lower.contains("not a wt")
        || lower.contains("not a git repository")
        || lower.contains(".bare");
    if non_wt_layout {
        return format!(
            "wt add: this directory is not a wt bare clone ({error}); re-clone the repository \
             with `wt clone <repo-url>` first"
        );
    }
    format!("wt add: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(path: &str) -> Dir {
        Dir::parse(path).expect("valid dir")
    }

    #[test]
    fn not_found_errors_give_install_guidance_for_each_tool() {
        let missing = io::Error::new(io::ErrorKind::NotFound, "No such file or directory");

        let zoxide = unrun(Tool::Zoxide, "zoxide", &missing);
        assert!(zoxide.contains("zoxide"));
        assert!(zoxide.contains("install zoxide"));

        let eza = unrun(Tool::Eza, "eza", &missing);
        assert!(eza.contains("eza"));
        assert!(eza.contains("install eza"));

        let gh = unrun(Tool::Gh, "gh issue view", &missing);
        assert!(gh.contains("gh"));
        assert!(gh.contains("gh auth login"));

        let wt = unrun(Tool::Wt, "wt", &missing);
        assert!(wt.contains("wt"));
        assert!(wt.contains("install"));
    }

    #[test]
    fn other_io_errors_keep_context_and_reason() {
        let denied = io::Error::new(io::ErrorKind::PermissionDenied, "permission denied");
        let message = unrun(Tool::Gh, "gh issue view", &denied);
        assert!(message.starts_with("gh issue view could not be run:"));
        assert!(message.contains("permission denied"));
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
                message.contains("gh auth login"),
                "expected auth hint for {why:?}, got {message:?}"
            );
            assert!(message.contains("not authenticated"));
        }

        let other = gh_failed("gh issue view", "Could not resolve to an issue");
        assert_eq!(other, "gh issue view: Could not resolve to an issue");
    }

    #[test]
    fn clone_layout_errors_explain_and_show_wt_clone() {
        let at = dir("/w/cdk/src");
        let with_repo = git_clone_layout(&at, Some("cashubtc/cdk"));
        assert!(with_repo.contains("standard git clone"));
        assert!(with_repo.contains("wt clone https://github.com/cashubtc/cdk"));

        let without_repo = git_clone_layout(&at, None);
        assert!(without_repo.contains("standard git clone"));
        assert!(without_repo.contains("wt clone <repo-url>"));

        let bare = bare_elsewhere_layout(&dir("/w/cdk.git"), Some("cashubtc/cdk"));
        assert!(bare.contains("bare clone"));
        assert!(bare.contains("wt clone https://github.com/cashubtc/cdk"));

        let missing = no_clone_found("cashubtc/cdk");
        assert!(missing.contains("wt clone https://github.com/cashubtc/cdk"));
    }

    #[test]
    fn wt_add_classifies_non_wt_layout_and_preserves_other_errors() {
        let layout = wt_add_failed("repository is not a bare clone");
        assert!(layout.contains("wt clone <repo-url>"));

        let fetch = wt_add_failed("wt cannot fetch origin/feat");
        assert_eq!(fetch, "wt add: wt cannot fetch origin/feat");
    }
}
