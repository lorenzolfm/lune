use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use crate::program;

use super::LIMIT;

pub const RESET_SPARE_SECS: u64 = 5;

pub const SECONDARY_WAIT_SECS: u64 = 60;

pub const UNREAD_WAIT_SECS: u64 = 5 * 60;

pub const WAIT_SECS_MAX: u64 = 60 * 60 + SECONDARY_WAIT_SECS;

pub const LOW_PERCENT: u64 = 10;

pub const READ_SOON: Duration = Duration::from_secs(5);

const _: () = assert!(SECONDARY_WAIT_SECS > RESET_SPARE_SECS);
const _: () = assert!(UNREAD_WAIT_SECS <= WAIT_SECS_MAX);
const _: () = assert!(LOW_PERCENT > 0 && LOW_PERCENT < 100);
const _: () = assert!(READ_SOON.as_secs() < LIMIT.as_secs());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct Quota {
    pub limit: u64,
    pub remaining: u64,
    pub reset: u64,
}

impl Quota {
    #[must_use]
    pub fn is_low(&self) -> bool {
        self.remaining.saturating_mul(100) < self.limit.saturating_mul(LOW_PERCENT)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct Quotas {
    pub core: Quota,
    pub graphql: Quota,
}

#[derive(Deserialize)]
struct Said {
    resources: Quotas,
}

pub fn read() -> Result<Quotas, String> {
    read_within(LIMIT)
}

pub fn read_within(limit: Duration) -> Result<Quotas, String> {
    assert!(!limit.is_zero(), "gh is given time to answer");
    let mut gh = Command::new("gh");
    gh.args(["api", "rate_limit"]);
    let ran = program::run(&mut gh, limit)
        .map_err(|error| format!("gh api rate_limit could not be run: {error}"))?;
    let said = ran
        .answer()
        .map_err(|why| format!("gh api rate_limit: {why}"))?;
    parse(&said)
}

pub fn parse(said: &[u8]) -> Result<Quotas, String> {
    let said: Said = serde_json::from_slice(said)
        .map_err(|error| format!("gh api rate_limit said what does not read: {error}"))?;
    Ok(said.resources)
}

#[must_use]
pub fn resets_at(refused: &str, quotas: Result<Quotas, String>, now_secs: u64) -> u64 {
    let lower = refused.to_ascii_lowercase();
    let secondary = lower.contains("secondary rate limit") || lower.contains("abuse detection");
    let at = match quotas {
        Err(_) => now_secs + UNREAD_WAIT_SECS,
        Ok(_) if secondary => now_secs + SECONDARY_WAIT_SECS,
        Ok(quotas) => {
            let quota = if lower.contains("graphql") {
                quotas.graphql
            } else {
                quotas.core
            };
            if quota.is_low() && quota.reset > now_secs {
                quota.reset.saturating_add(RESET_SPARE_SECS)
            } else {
                now_secs + SECONDARY_WAIT_SECS
            }
        }
    };
    let at = at.min(now_secs + WAIT_SECS_MAX);
    assert!(at > now_secs, "a rate limit wait ends after it starts");
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAID: &[u8] = br#"{"resources":{
        "core":{"limit":5000,"used":10,"remaining":4990,"reset":1000},
        "graphql":{"limit":5000,"used":5000,"remaining":0,"reset":2000},
        "search":{"limit":30,"used":0,"remaining":30,"reset":900}
    },"rate":{"limit":5000,"used":10,"remaining":4990,"reset":1000}}"#;

    #[test]
    fn a_graphql_refusal_waits_for_the_graphql_reset_and_a_rest_one_for_core() {
        let quotas = parse(SAID).unwrap();
        assert_eq!(quotas.graphql.remaining, 0);
        let graphql = "gh pr view: GraphQL: API rate limit already exceeded for user ID 1.";
        assert_eq!(
            resets_at(graphql, Ok(quotas), 1500),
            2000 + RESET_SPARE_SECS
        );
        let rest = "gh api: API rate limit exceeded for user ID 1. (HTTP 403)";
        let spent = Quotas {
            core: Quota {
                remaining: 0,
                ..quotas.core
            },
            ..quotas
        };
        assert_eq!(resets_at(rest, Ok(spent), 900), 1000 + RESET_SPARE_SECS);
    }

    #[test]
    fn a_quota_read_with_plenty_left_has_reset_since_the_refusal_so_waits_a_while() {
        let quotas = parse(SAID).unwrap();
        let rest = "gh api: API rate limit exceeded for user ID 1. (HTTP 403)";
        assert!(!quotas.core.is_low());
        assert_eq!(resets_at(rest, Ok(quotas), 900), 900 + SECONDARY_WAIT_SECS);
        let reset_since = Quotas {
            graphql: Quota {
                remaining: 4999,
                reset: 1500 + 3600,
                ..quotas.graphql
            },
            ..quotas
        };
        let graphql = "GraphQL: API rate limit already exceeded for user ID 1.";
        assert_eq!(
            resets_at(graphql, Ok(reset_since), 1500),
            1500 + SECONDARY_WAIT_SECS
        );
    }

    #[test]
    fn a_secondary_limit_a_past_reset_or_an_unread_quota_waits_a_while() {
        let quotas = parse(SAID).unwrap();
        let secondary = "You have exceeded a secondary rate limit. Please wait a few minutes.";
        assert_eq!(
            resets_at(secondary, Ok(quotas), 1500),
            1500 + SECONDARY_WAIT_SECS
        );
        let graphql = "GraphQL: API rate limit exceeded";
        assert_eq!(
            resets_at(graphql, Ok(quotas), 2500),
            2500 + SECONDARY_WAIT_SECS
        );
        assert_eq!(
            resets_at(graphql, Err("gh is gone".to_owned()), 2500),
            2500 + UNREAD_WAIT_SECS
        );
        let far = Quotas {
            graphql: Quota {
                reset: 1_000_000,
                ..quotas.graphql
            },
            ..quotas
        };
        assert_eq!(resets_at(graphql, Ok(far), 2500), 2500 + WAIT_SECS_MAX);
        let unbounded = Quotas {
            graphql: Quota {
                reset: u64::MAX,
                ..quotas.graphql
            },
            ..quotas
        };
        assert_eq!(
            resets_at(graphql, Ok(unbounded), 2500),
            2500 + WAIT_SECS_MAX
        );
    }

    #[test]
    fn a_quota_is_low_under_a_tenth_of_its_limit() {
        let quota = |remaining| Quota {
            limit: 5000,
            remaining,
            reset: 0,
        };
        assert!(quota(0).is_low());
        assert!(quota(499).is_low());
        assert!(!quota(500).is_low());
        assert!(!quota(5000).is_low());
    }

    #[test]
    fn what_does_not_read_says_so() {
        let why = parse(b"{}").unwrap_err();
        assert!(
            why.starts_with("gh api rate_limit said what does not read"),
            "{why}"
        );
    }
}
