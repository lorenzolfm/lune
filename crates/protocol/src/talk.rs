const ERROR_SCAN_BYTES_MAX: usize = 4096;
const ERROR_PREFIX_CHARS_MAX: usize = 240;

const _: () = assert!(ERROR_PREFIX_CHARS_MAX > 0);
const _: () = assert!(ERROR_SCAN_BYTES_MAX >= (ERROR_PREFIX_CHARS_MAX + 1) * 4);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BriefError(String);

impl BriefError {
    #[must_use]
    pub fn from_message(raw: &str) -> Option<Self> {
        let prefix = &raw[..raw.floor_char_boundary(ERROR_SCAN_BYTES_MAX)];
        let line = prefix
            .split([
                '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
            ])
            .map(|line| line.trim_matches(|ch: char| ch.is_whitespace() || ch.is_control()))
            .find(|line| !line.is_empty())?;
        let mut chars = line
            .chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch });
        let mut message: String = chars.by_ref().take(ERROR_PREFIX_CHARS_MAX).collect();
        if chars.next().is_some() {
            message.push('…');
        }
        assert_ne!(message, "");
        assert!(message.len() <= (ERROR_PREFIX_CHARS_MAX + 1) * 4);
        Some(Self(message))
    }

    #[must_use]
    pub fn for_failure(raw: &str) -> Self {
        Self::from_message(raw).unwrap_or_else(|| Self("Talk brief failed".to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<BriefError> for String {
    fn from(error: BriefError) -> Self {
        error.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_error_stops_at_the_first_line_break_and_limits_the_scan() {
        for separator in [
            "\n", "\r\n", "\r", "\u{b}", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}",
        ] {
            let raw = format!(" \t{separator} \0one\ttwo {separator}details");
            let error = BriefError::from_message(&raw).unwrap();
            assert_eq!(error.as_str(), "one two");
            assert!(!error.as_str().chars().any(char::is_control));
        }
        assert_eq!(
            BriefError::for_failure(" \t\n").as_str(),
            "Talk brief failed"
        );
        let blank = " ".repeat(ERROR_SCAN_BYTES_MAX - 1);
        assert_eq!(BriefError::from_message(&format!("{blank}🌓")), None);
    }

    #[test]
    fn brief_error_keeps_a_full_prefix_and_truncates_only_once() {
        let prefix = "🌓".repeat(ERROR_PREFIX_CHARS_MAX);
        assert_eq!(BriefError::from_message(&prefix).unwrap().as_str(), prefix);
        let error = BriefError::from_message(&format!("{prefix}x")).unwrap();
        assert_eq!(error.as_str(), format!("{prefix}…"));
        assert_eq!(BriefError::from_message(error.as_str()).unwrap(), error);
    }
}
