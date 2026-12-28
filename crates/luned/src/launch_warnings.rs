use std::collections::VecDeque;
use std::time::{Duration, SystemTime};

use crate::api;
use crate::log;
use crate::restart::{clamp_line, one_line};

pub const LAUNCH_WARNING_STALE: Duration = Duration::from_mins(5);

pub const LAUNCH_WARNINGS_MAX: usize = lune_protocol::launch_warnings::MAX;

const TEXT_BYTES_MAX: usize = log::SAID_MAX;

const _: () = assert!(LAUNCH_WARNING_STALE.as_secs() > 0);
const _: () = assert!(LAUNCH_WARNINGS_MAX > 0);
const _: () = assert!(TEXT_BYTES_MAX == lune_protocol::launch_warnings::TEXT_BYTES_MAX);

#[derive(Debug, Default)]
pub struct LaunchWarnings {
    kept: VecDeque<(SystemTime, api::LaunchWarning)>,
    numbered: u64,
}

impl LaunchWarnings {
    pub fn take(&mut self, text: &str, at: SystemTime) {
        let text = clamp_line(&one_line(text), TEXT_BYTES_MAX);
        assert_ne!(text, "");
        self.kept.retain(|(_, kept)| kept.text != text);
        if self.kept.len() == LAUNCH_WARNINGS_MAX {
            self.kept.pop_front();
        }
        self.numbered += 1;
        let warning = api::LaunchWarning {
            pid: std::process::id(),
            number: self.numbered,
            text,
        };
        self.kept.push_back((at, warning));
        assert!(self.kept.len() <= LAUNCH_WARNINGS_MAX);
    }

    #[must_use]
    pub fn matches(&self, published: &[api::LaunchWarning]) -> bool {
        self.kept
            .iter()
            .map(|(_, warning)| warning.number)
            .eq(published.iter().map(|warning| warning.number))
    }

    pub fn prune(&mut self, now: SystemTime) {
        self.kept.retain(|(at, _)| is_fresh(*at, now));
    }

    #[must_use]
    pub fn fresh(&self, now: SystemTime) -> Vec<api::LaunchWarning> {
        self.kept
            .iter()
            .filter(|(at, _)| is_fresh(*at, now))
            .map(|(_, warning)| warning.clone())
            .collect()
    }
}

fn is_fresh(at: SystemTime, now: SystemTime) -> bool {
    now.duration_since(at)
        .map_or(true, |age| age <= LAUNCH_WARNING_STALE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(warnings: &[api::LaunchWarning]) -> Vec<(u64, &str)> {
        warnings
            .iter()
            .map(|warning| (warning.number, warning.text.as_str()))
            .collect()
    }

    #[test]
    fn a_repeated_warning_is_kept_once_with_a_later_number() {
        let at = SystemTime::UNIX_EPOCH;
        let mut warnings = LaunchWarnings::default();
        for text in ["one", "two", "one"] {
            warnings.take(text, at);
        }
        assert_eq!(numbered(&warnings.fresh(at)), [(2, "two"), (3, "one")]);
    }

    #[test]
    fn the_oldest_warnings_go_when_full_or_stale() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_hours(1);
        let mut warnings = LaunchWarnings::default();
        for count in 0..=LAUNCH_WARNINGS_MAX {
            warnings.take(&count.to_string(), at);
        }
        let fresh = warnings.fresh(at);
        assert_eq!(fresh.len(), LAUNCH_WARNINGS_MAX);
        assert_eq!(fresh[0].text, "1");
        assert!(warnings.matches(&fresh));

        warnings.prune(at + LAUNCH_WARNING_STALE);
        assert!(warnings.matches(&fresh));
        warnings.prune(at + LAUNCH_WARNING_STALE + Duration::from_secs(1));
        assert!(warnings.matches(&[]));
    }
}
