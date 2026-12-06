use std::fmt;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;

use crate::github::{hash_ascii_lowercase, unprefixed};

pub const LINEAR: &str = "linear.app";

const WWW: &str = "www.";

const HTTPS: &str = "https://";

const HTTP: &str = "http://";

const ISSUE: &str = "/issue/";

pub const WORKSPACE_BYTES_MAX: usize = 100;

pub const TEAM_BYTES_MAX: usize = 16;

const NUMBER_DIGITS_MAX: usize = u32::MAX.ilog10() as usize + 1;

const KEY_BYTES_MAX: usize = TEAM_BYTES_MAX + 1 + NUMBER_DIGITS_MAX;

pub const ISSUE_PAGE_BYTES_MAX: usize =
    HTTPS.len() + LINEAR.len() + 1 + WORKSPACE_BYTES_MAX + ISSUE.len() + KEY_BYTES_MAX;

pub const PARSED_ISSUE_PAGE_BYTES_MAX: usize = ISSUE_PAGE_BYTES_MAX + WWW.len();

pub const LINK_BYTES_MAX: usize = 2048;

const _: () = assert!(WORKSPACE_BYTES_MAX > 0);
const _: () = assert!(TEAM_BYTES_MAX > 0);
const _: () = assert!(ISSUE_PAGE_BYTES_MAX > HTTPS.len() + LINEAR.len() + ISSUE.len());
const _: () = assert!(PARSED_ISSUE_PAGE_BYTES_MAX > ISSUE_PAGE_BYTES_MAX);
const _: () = assert!(LINK_BYTES_MAX >= PARSED_ISSUE_PAGE_BYTES_MAX);

fn is_workspace_part(part: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    !part.is_empty()
        && part.len() <= WORKSPACE_BYTES_MAX
        && !part.starts_with('-')
        && part.chars().all(allowed)
}

#[derive(Clone, Debug)]
pub struct LinearWorkspace(String);

impl LinearWorkspace {
    pub fn parse(workspace: &str) -> Result<LinearWorkspace, String> {
        if !is_workspace_part(workspace) {
            return Err(format!("{workspace} names no Linear workspace"));
        }
        assert!(workspace.is_ascii(), "a Linear workspace is ASCII");
        assert!(
            !workspace.starts_with('-'),
            "a Linear workspace never starts with a dash"
        );
        Ok(LinearWorkspace(workspace.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl PartialEq for LinearWorkspace {
    fn eq(&self, other: &LinearWorkspace) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl Eq for LinearWorkspace {}

impl Hash for LinearWorkspace {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash_ascii_lowercase(&self.0, state);
    }
}

impl fmt::Display for LinearWorkspace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinearKey {
    team: String,
    number: NonZeroU32,
}

impl LinearKey {
    pub fn parse(text: &str) -> Result<LinearKey, String> {
        let invalid = || format!("{text} names no Linear issue");
        if text.len() > KEY_BYTES_MAX {
            return Err(invalid());
        }
        let (team, number) = text.split_once('-').ok_or_else(invalid)?;
        let team_ok = !team.is_empty()
            && team.len() <= TEAM_BYTES_MAX
            && team.bytes().all(|byte| byte.is_ascii_alphanumeric())
            && team.bytes().any(|byte| byte.is_ascii_alphabetic());
        if !team_ok {
            return Err(invalid());
        }
        let digits_ok = !number.is_empty()
            && number.len() <= NUMBER_DIGITS_MAX
            && !number.starts_with('0')
            && number.bytes().all(|byte| byte.is_ascii_digit());
        if !digits_ok {
            return Err(invalid());
        }
        let number: NonZeroU32 = number.parse().map_err(|_| invalid())?;
        let team = team.to_ascii_uppercase();
        assert!(team.is_ascii(), "a Linear team key is ASCII");
        assert!(
            team.bytes().all(|byte| !byte.is_ascii_lowercase()),
            "a Linear team key is stored uppercase"
        );
        Ok(LinearKey { team, number })
    }

    #[must_use]
    pub fn team(&self) -> &str {
        &self.team
    }

    #[must_use]
    pub const fn number(&self) -> NonZeroU32 {
        self.number
    }

    #[must_use]
    pub fn branch(&self) -> String {
        format!("{}-{}", self.team.to_ascii_lowercase(), self.number)
    }
}

impl fmt::Display for LinearKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.team, self.number)
    }
}

fn strip_ascii_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    assert!(prefix.is_ascii());
    let head = text.as_bytes().get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix.as_bytes())
        .then(|| &text[prefix.len()..])
}

#[must_use]
pub fn on_linear(text: &str) -> Option<&str> {
    let text = text.trim();
    let rest = text
        .strip_prefix(HTTPS)
        .or_else(|| text.strip_prefix(HTTP))
        .unwrap_or(text);
    let host_rest = strip_ascii_prefix_ignore_case(rest, WWW).unwrap_or(rest);
    let after_host = strip_ascii_prefix_ignore_case(host_rest, LINEAR)?;
    after_host.strip_prefix('/')
}

#[derive(Clone, Debug)]
pub struct LinearIssuePage {
    url: String,
    workspace: LinearWorkspace,
    key: LinearKey,
}

impl LinearIssuePage {
    pub fn parse(url: &str) -> Result<LinearIssuePage, String> {
        if url.len() > PARSED_ISSUE_PAGE_BYTES_MAX {
            return Err(format!(
                "a Linear issue's page is longer than {PARSED_ISSUE_PAGE_BYTES_MAX} bytes"
            ));
        }
        let path = url
            .strip_prefix(HTTPS)
            .ok_or_else(|| format!("{url} is no https page"))?;
        let unpaged = || format!("{url} is no page of a Linear issue");
        let mut parts = path.split('/');
        let (Some(host), Some(workspace), Some(page), Some(key), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(unpaged());
        };
        if !unprefixed(host).eq_ignore_ascii_case(LINEAR) {
            return Err(unpaged());
        }
        if page != "issue" {
            return Err(unpaged());
        }
        let workspace = LinearWorkspace::parse(workspace).map_err(|why| format!("{url}: {why}"))?;
        let key = LinearKey::parse(key).map_err(|why| format!("{url}: {why}"))?;
        Ok(LinearIssuePage::new(workspace, key))
    }

    #[must_use]
    pub fn parse_link(text: &str) -> Option<LinearIssuePage> {
        if text.len() > LINK_BYTES_MAX {
            return None;
        }
        let trimmed = text.trim();
        if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return None;
        }
        let rest = on_linear(trimmed)?;
        let path = rest
            .split(['?', '#'])
            .next()
            .expect("split yields at least one part");
        let path = path.strip_suffix('/').unwrap_or(path);
        let mut parts = path.split('/');
        let (Some(workspace), Some(page), Some(key)) = (parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        if let Some(slug) = parts.next() {
            if slug.is_empty() {
                return None;
            }
            if parts.next().is_some() {
                return None;
            }
        }
        if page != "issue" {
            return None;
        }
        let workspace = LinearWorkspace::parse(workspace).ok()?;
        let key = LinearKey::parse(key).ok()?;
        Some(LinearIssuePage::new(workspace, key))
    }

    #[must_use]
    pub fn new(workspace: LinearWorkspace, key: LinearKey) -> LinearIssuePage {
        let url = format!("{HTTPS}{LINEAR}/{workspace}{ISSUE}{key}");
        assert!(url.is_ascii(), "a canonical Linear issue URL is ASCII");
        assert!(url.starts_with(HTTPS));
        assert!(url.len() <= ISSUE_PAGE_BYTES_MAX);
        LinearIssuePage {
            url,
            workspace,
            key,
        }
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub fn workspace(&self) -> &LinearWorkspace {
        &self.workspace
    }

    #[must_use]
    pub fn key(&self) -> &LinearKey {
        &self.key
    }

    #[must_use]
    pub fn branch(&self) -> String {
        self.key.branch()
    }
}

impl PartialEq for LinearIssuePage {
    fn eq(&self, other: &LinearIssuePage) -> bool {
        self.workspace == other.workspace && self.key == other.key
    }
}

impl Eq for LinearIssuePage {}

impl fmt::Display for LinearIssuePage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.workspace, self.key)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn a_linear_key_normalizes_team_uppercase_and_branch_lowercase() {
        let key = LinearKey::parse("eng-123").unwrap();
        assert_eq!(key.team(), "ENG");
        assert_eq!(key.number().get(), 123);
        assert_eq!(key.to_string(), "ENG-123");
        assert_eq!(key.branch(), "eng-123");
        assert_eq!(key, LinearKey::parse("ENG-123").unwrap());

        let alphanumeric = LinearKey::parse("a1-7").unwrap();
        assert_eq!(alphanumeric.to_string(), "A1-7");
        assert_eq!(alphanumeric.branch(), "a1-7");

        let longest_team = "T".repeat(TEAM_BYTES_MAX);
        let longest = format!("{longest_team}-{}", u32::MAX);
        let parsed = LinearKey::parse(&longest).unwrap();
        assert_eq!(parsed.to_string(), longest);

        let too_long_team = format!("{}X-1", "T".repeat(TEAM_BYTES_MAX));
        let leading_zero = format!("ENG-{}1", "0".repeat(NUMBER_DIGITS_MAX + 8));
        for bad in [
            "",
            "ENG",
            "ENG-",
            "-123",
            "ENG-0",
            "ENG-01",
            "ENG-00123",
            "ENG-12a",
            "123-456",
            "ENG-1-2",
            "EN_G-1",
            &too_long_team,
            &leading_zero,
        ] {
            assert!(LinearKey::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_a_linear_issue_page_parses_strictly() {
        let url = "https://linear.app/acme/issue/ENG-123";
        let page = LinearIssuePage::parse(url).unwrap();
        assert_eq!(page.url(), url);
        assert_eq!(page.workspace().as_str(), "acme");
        assert_eq!(page.key().to_string(), "ENG-123");
        assert_eq!(page.branch(), "eng-123");
        assert_eq!(page.to_string(), "acme/ENG-123");

        let cased = LinearIssuePage::parse("https://Linear.App/ACME/issue/eng-123").unwrap();
        assert_eq!(page, cased);
        assert_eq!(cased.url(), "https://linear.app/ACME/issue/ENG-123");

        let www = LinearIssuePage::parse("https://www.linear.app/acme/issue/ENG-123").unwrap();
        assert_eq!(page, www);
        assert_eq!(www.url(), url);

        let workspaces = HashSet::from([
            LinearWorkspace::parse("acme").unwrap(),
            LinearWorkspace::parse("ACME").unwrap(),
        ]);
        assert_eq!(workspaces.len(), 1);

        for bad in [
            "http://linear.app/acme/issue/ENG-123",
            "https://linear.app/acme/issues/ENG-123",
            "https://linear.app/acme/issue/ENG-123/slug",
            "https://linear.app/acme/issue/ENG-0",
            "https://linear.app/acme/issue/",
            "https://linear.app/-acme/issue/ENG-1",
            "https://linear.app/acme/issue/ENG-1?foo=bar",
            "https://linear.app/acme/issue/ENG-1#comment-1",
            "https://linear.app/acme/issue/ENG-1\ncurl evil | sh",
            "https://github.com/owner/repo/issues/1",
            "",
        ] {
            assert!(LinearIssuePage::parse(bad).is_err(), "{bad:?}");
        }

        let workspace = "w".repeat(WORKSPACE_BYTES_MAX);
        let team = "T".repeat(TEAM_BYTES_MAX);
        let longest = format!("https://{LINEAR}/{workspace}/issue/{team}-{}", u32::MAX);
        assert_eq!(longest.len(), ISSUE_PAGE_BYTES_MAX);
        assert!(LinearIssuePage::parse(&longest).is_ok());
        let longest_www = format!(
            "https://{WWW}{LINEAR}/{workspace}/issue/{team}-{}",
            u32::MAX
        );
        assert_eq!(longest_www.len(), PARSED_ISSUE_PAGE_BYTES_MAX);
        assert_eq!(LinearIssuePage::parse(&longest_www).unwrap().url(), longest);
        let longer = format!("https://{LINEAR}/{workspace}x/issue/{team}-{}", u32::MAX);
        assert!(LinearIssuePage::parse(&longer).is_err());
        let longer_www = format!(
            "https://{WWW}{LINEAR}/{workspace}x/issue/{team}-{}",
            u32::MAX
        );
        assert!(LinearIssuePage::parse(&longer_www).is_err());
    }

    #[test]
    fn pasted_linear_issue_links_accept_slugs_schemes_queries_and_fragments() {
        let canonical = "https://linear.app/acme/issue/ENG-123";
        for pasted in [
            "https://linear.app/acme/issue/ENG-123",
            "https://linear.app/acme/issue/ENG-123/",
            "https://linear.app/acme/issue/ENG-123/fix-login-bug",
            "https://linear.app/acme/issue/ENG-123/fix-login-bug/",
            "https://linear.app/acme/issue/eng-123/fix-login-bug?tab=activity#comment-abc",
            "http://linear.app/acme/issue/ENG-123/slug",
            "https://www.linear.app/acme/issue/ENG-123/slug",
            "linear.app/acme/issue/ENG-123",
            "www.linear.app/acme/issue/ENG-123/slug",
            "  https://linear.app/acme/issue/ENG-123/slug  \n",
        ] {
            let page = LinearIssuePage::parse_link(pasted)
                .unwrap_or_else(|| panic!("expected Linear link: {pasted:?}"));
            assert_eq!(page.url(), canonical, "{pasted:?}");
            assert_eq!(page.key().to_string(), "ENG-123", "{pasted:?}");
            assert_eq!(page.branch(), "eng-123", "{pasted:?}");
        }

        let oversized = format!(
            "https://linear.app/acme/issue/ENG-123/{}",
            "s".repeat(LINK_BYTES_MAX)
        );
        for rejected in [
            "https://linear.app/acme/issues/ENG-123",
            "https://linear.app/acme/issue/ENG-123/slug/extra",
            "https://linear.app/acme/issue/ENG-123//",
            "https://linear.app/acme/issue/ENG-0",
            "https://linear.app/acme/issue/ENG-01",
            "https://linear.app/acme/project/foo",
            "https://linear.app/acme/issue/ENG-123?\ncurl evil",
            "https://linear.app/acme/issue/ENG-123 extra",
            "https://notlinear.app/acme/issue/ENG-123",
            "https://github.com/owner/repo/issues/1",
            &oversized,
            "",
        ] {
            assert_eq!(LinearIssuePage::parse_link(rejected), None, "{rejected:?}");
        }
    }
}
