use std::collections::HashSet;
use std::num::{NonZeroU32, NonZeroU64};

use crate::program_resume::escape_for_display;
use crate::v1::LaunchWarning;

pub const MAX: usize = 16;

pub const TEXT_BYTES_MAX: usize = 4096;

const _: () = assert!(MAX > 0);
const _: () = assert!(TEXT_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WarningKey {
    pid: NonZeroU32,
    number: NonZeroU64,
}

impl WarningKey {
    #[must_use]
    pub const fn new(pid: u32, number: u64) -> Option<Self> {
        let Some(pid) = NonZeroU32::new(pid) else {
            return None;
        };
        let Some(number) = NonZeroU64::new(number) else {
            return None;
        };
        Some(Self { pid, number })
    }

    #[must_use]
    pub const fn pid(self) -> NonZeroU32 {
        self.pid
    }

    #[must_use]
    pub const fn number(self) -> NonZeroU64 {
        self.number
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidLaunchWarning {
    key: WarningKey,
    text: String,
}

impl ValidLaunchWarning {
    #[must_use]
    pub const fn key(&self) -> WarningKey {
        self.key
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn into_text(self) -> String {
        self.text
    }
}

#[must_use]
pub fn parse_all(warnings: &[LaunchWarning]) -> Vec<ValidLaunchWarning> {
    let limit = warnings.len().min(MAX);
    let mut seen = HashSet::with_capacity(limit);
    let mut kept = Vec::with_capacity(limit);
    for warning in warnings {
        if kept.len() == MAX {
            break;
        }
        let Some(key) = WarningKey::new(warning.pid, warning.number) else {
            continue;
        };
        if warning.text.len() > TEXT_BYTES_MAX {
            continue;
        }
        let trimmed = warning.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !seen.insert(key) {
            continue;
        }
        let text = escape_for_display(trimmed);
        kept.push(ValidLaunchWarning { key, text });
    }
    assert!(kept.len() <= MAX);
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(pid: u32, number: u64, text: &str) -> LaunchWarning {
        LaunchWarning {
            pid,
            number,
            text: text.to_owned(),
        }
    }

    #[test]
    fn parse_all_filters_invalid_deduplicates_bounds_and_escapes() {
        let oversized = "x".repeat(TEXT_BYTES_MAX + 1);
        let input = vec![
            raw(0, 1, "zero pid"),
            raw(10, 0, "zero number"),
            raw(10, 1, "   "),
            raw(10, 2, &oversized),
            raw(10, 3, "  ok warning \x1b[31mred\u{202e}  "),
            raw(10, 3, "duplicate key"),
        ];
        let parsed = parse_all(&input);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].key().pid().get(), 10);
        assert_eq!(parsed[0].key().number().get(), 3);
        assert_eq!(parsed[0].text(), "ok warning \\x1b[31mred\\u{202e}");
    }

    #[test]
    fn parse_all_caps_at_max_warnings() {
        let input: Vec<LaunchWarning> = (1..=u64::try_from(MAX + 5).unwrap())
            .map(|n| raw(7, n, &format!("warning {n}")))
            .collect();
        let parsed = parse_all(&input);
        assert_eq!(parsed.len(), MAX);
        assert_eq!(parsed[0].key().number().get(), 1);
        assert_eq!(
            parsed[MAX - 1].key().number().get(),
            u64::try_from(MAX).unwrap()
        );
    }
}
