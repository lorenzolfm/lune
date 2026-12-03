use std::fmt;
use std::ops::Deref;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grapheme(String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphemeError {
    Empty,
    ControlCharacter(String),
}

impl fmt::Display for GraphemeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphemeError::Empty => f.write_str("a glyph has no grapheme"),
            GraphemeError::ControlCharacter(grapheme) => {
                write!(f, "the glyph {grapheme:?} has a control character")
            }
        }
    }
}

impl std::error::Error for GraphemeError {}

impl Grapheme {
    pub fn new(grapheme: String) -> Result<Self, GraphemeError> {
        if grapheme.is_empty() {
            return Err(GraphemeError::Empty);
        }
        if grapheme.chars().any(char::is_control) {
            return Err(GraphemeError::ControlCharacter(grapheme));
        }
        Ok(Self(grapheme))
    }

    #[must_use]
    pub fn sanitized(mut grapheme: String) -> Option<Self> {
        grapheme.retain(|character| !character.is_control());
        if grapheme.is_empty() {
            return None;
        }
        debug_assert!(!grapheme.chars().any(char::is_control));
        Some(Self(grapheme))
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

impl Deref for Grapheme {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Grapheme {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<Grapheme> for String {
    fn from(grapheme: Grapheme) -> Self {
        grapheme.0
    }
}

#[cfg(test)]
mod tests {
    use super::{Grapheme, GraphemeError};

    #[test]
    fn grapheme_rejects_empty_and_control_characters_and_keeps_valid_text() {
        assert_eq!(Grapheme::new(String::new()), Err(GraphemeError::Empty));
        assert_eq!(GraphemeError::Empty.to_string(), "a glyph has no grapheme");

        let control = Grapheme::new("\u{1b}[2J".to_owned()).unwrap_err();
        assert_eq!(
            control,
            GraphemeError::ControlCharacter("\u{1b}[2J".to_owned())
        );
        assert!(control.to_string().contains("control character"));

        let del = Grapheme::new("a\x7f".to_owned()).unwrap_err();
        assert_eq!(del, GraphemeError::ControlCharacter("a\x7f".to_owned()));

        let kept = Grapheme::new("👍🏽".to_owned()).unwrap();
        assert_eq!(kept.as_str(), "👍🏽");
        assert_eq!(kept.into_string(), "👍🏽");
    }

    #[test]
    fn sanitized_strips_controls_and_returns_none_when_empty() {
        assert_eq!(Grapheme::sanitized(String::new()), None);
        assert_eq!(Grapheme::sanitized("\x7f\u{0080}\u{009b}".to_owned()), None);
        let kept = Grapheme::sanitized("中\x7f\u{0080}".to_owned()).unwrap();
        assert_eq!(kept.as_str(), "中");
    }
}
