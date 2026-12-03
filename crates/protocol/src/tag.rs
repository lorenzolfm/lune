use std::fmt;
use std::ops::Deref;

pub const TAG_BYTES_MAX: usize = 256;

const _: () = assert!(TAG_BYTES_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tag(Vec<u8>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagError {
    Empty,
    TooLarge { bytes: usize },
}

impl fmt::Display for TagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TagError::Empty => f.write_str("is empty"),
            TagError::TooLarge { .. } => write!(f, "is over {TAG_BYTES_MAX} bytes"),
        }
    }
}

impl std::error::Error for TagError {}

impl Tag {
    pub fn parse(tag: Vec<u8>) -> Result<Self, TagError> {
        if tag.is_empty() {
            return Err(TagError::Empty);
        }
        if tag.len() > TAG_BYTES_MAX {
            return Err(TagError::TooLarge { bytes: tag.len() });
        }
        Ok(Self(tag))
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    #[must_use]
    pub fn said(&self) -> Vec<u8> {
        self.0.clone()
    }
}

impl Deref for Tag {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8]> for Tag {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::{TAG_BYTES_MAX, Tag, TagError};

    #[test]
    fn tag_rejects_empty_and_over_limit_and_keeps_valid_bytes() {
        assert_eq!(Tag::parse(Vec::new()), Err(TagError::Empty));
        assert_eq!(TagError::Empty.to_string(), "is empty");

        let exact = vec![b't'; TAG_BYTES_MAX];
        let kept = Tag::parse(exact.clone()).unwrap();
        assert_eq!(kept.as_bytes(), exact.as_slice());
        assert_eq!(kept.said(), exact);
        assert_eq!(kept.into_bytes(), exact);

        let over = vec![b't'; TAG_BYTES_MAX + 1];
        assert_eq!(
            Tag::parse(over),
            Err(TagError::TooLarge {
                bytes: TAG_BYTES_MAX + 1,
            })
        );
        assert_eq!(
            TagError::TooLarge {
                bytes: TAG_BYTES_MAX + 1,
            }
            .to_string(),
            format!("is over {TAG_BYTES_MAX} bytes")
        );
    }
}
