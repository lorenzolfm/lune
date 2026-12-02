use std::fmt;
use std::ops::Deref;

use crate::CLIPBOARD_BYTES_MAX;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardText(String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardTextError {
    Empty,
    TooLarge { bytes: usize },
}

impl fmt::Display for ClipboardTextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClipboardTextError::Empty => f.write_str("a copy has no text"),
            ClipboardTextError::TooLarge { bytes } => {
                write!(f, "a copy is {bytes} bytes, over {CLIPBOARD_BYTES_MAX}")
            }
        }
    }
}

impl std::error::Error for ClipboardTextError {}

impl ClipboardText {
    pub fn new(text: String) -> Result<Self, ClipboardTextError> {
        if text.is_empty() {
            return Err(ClipboardTextError::Empty);
        }
        if text.len() > CLIPBOARD_BYTES_MAX {
            return Err(ClipboardTextError::TooLarge { bytes: text.len() });
        }
        Ok(Self(text))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl Deref for ClipboardText {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for ClipboardText {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<ClipboardText> for String {
    fn from(text: ClipboardText) -> Self {
        text.0
    }
}

#[cfg(test)]
mod tests {
    use super::{ClipboardText, ClipboardTextError};
    use crate::CLIPBOARD_BYTES_MAX;

    #[test]
    fn clipboard_text_rejects_empty_and_over_limit_and_keeps_valid_text() {
        assert_eq!(
            ClipboardText::new(String::new()),
            Err(ClipboardTextError::Empty)
        );
        assert_eq!(ClipboardTextError::Empty.to_string(), "a copy has no text");

        let exact = "a".repeat(CLIPBOARD_BYTES_MAX);
        let kept = ClipboardText::new(exact.clone()).unwrap();
        assert_eq!(kept.as_str(), exact);
        assert_eq!(kept.into_string(), exact);

        let over = "a".repeat(CLIPBOARD_BYTES_MAX + 1);
        assert_eq!(
            ClipboardText::new(over),
            Err(ClipboardTextError::TooLarge {
                bytes: CLIPBOARD_BYTES_MAX + 1,
            })
        );
    }
}
