use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;

const INLINE_MAX: usize = 22;

#[derive(Clone)]
enum Storage {
    Inline { bytes: [u8; INLINE_MAX], len: u8 },
    Heap(Box<str>),
}

impl Storage {
    fn from_valid_str(grapheme: &str) -> Self {
        debug_assert_ne!(grapheme, "");
        debug_assert!(!grapheme.chars().any(char::is_control));
        if grapheme.len() <= INLINE_MAX {
            let mut bytes = [0u8; INLINE_MAX];
            bytes[..grapheme.len()].copy_from_slice(grapheme.as_bytes());
            let len = u8::try_from(grapheme.len()).expect("inline grapheme fits in u8");
            Self::Inline { bytes, len }
        } else {
            Self::Heap(Box::from(grapheme))
        }
    }

    fn from_valid_string(grapheme: String) -> Self {
        debug_assert_ne!(grapheme, "");
        debug_assert!(!grapheme.chars().any(char::is_control));
        if grapheme.len() <= INLINE_MAX {
            Self::from_valid_str(&grapheme)
        } else {
            Self::Heap(grapheme.into_boxed_str())
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Inline { bytes, len } => {
                std::str::from_utf8(&bytes[..usize::from(*len)]).expect("inline grapheme is utf-8")
            }
            Self::Heap(boxed) => boxed,
        }
    }

    fn into_string(self) -> String {
        match self {
            Self::Inline { bytes, len } => std::str::from_utf8(&bytes[..usize::from(len)])
                .expect("inline grapheme is utf-8")
                .to_owned(),
            Self::Heap(boxed) => boxed.into_string(),
        }
    }
}

#[derive(Clone)]
pub struct Grapheme(Storage);

const _: () = assert!(std::mem::size_of::<Grapheme>() <= 24);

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
        Ok(Self(Storage::from_valid_string(grapheme)))
    }

    #[expect(
        clippy::should_implement_trait,
        reason = "inherent constructor mirrors Grapheme::new without requiring FromStr in scope"
    )]
    pub fn from_str(grapheme: &str) -> Result<Self, GraphemeError> {
        if grapheme.is_empty() {
            return Err(GraphemeError::Empty);
        }
        if grapheme.chars().any(char::is_control) {
            return Err(GraphemeError::ControlCharacter(grapheme.to_owned()));
        }
        Ok(Self(Storage::from_valid_str(grapheme)))
    }

    #[must_use]
    pub fn sanitized(mut grapheme: String) -> Option<Self> {
        grapheme.retain(|character| !character.is_control());
        if grapheme.is_empty() {
            return None;
        }
        debug_assert!(!grapheme.chars().any(char::is_control));
        Some(Self(Storage::from_valid_string(grapheme)))
    }

    #[must_use]
    pub fn sanitized_str(grapheme: &str) -> Option<Self> {
        if grapheme.is_empty() {
            return None;
        }
        if !grapheme.chars().any(char::is_control) {
            return Some(Self(Storage::from_valid_str(grapheme)));
        }
        let mut bytes = [0u8; INLINE_MAX];
        let mut len = 0usize;
        let mut overflow: Option<String> = None;
        for character in grapheme.chars().filter(|character| !character.is_control()) {
            if let Some(heap) = &mut overflow {
                heap.push(character);
                continue;
            }
            let encoded_len = character.len_utf8();
            if len + encoded_len <= INLINE_MAX {
                character.encode_utf8(&mut bytes[len..len + encoded_len]);
                len += encoded_len;
            } else {
                let mut heap = String::with_capacity(grapheme.len());
                let prefix =
                    std::str::from_utf8(&bytes[..len]).expect("inline grapheme prefix is utf-8");
                heap.push_str(prefix);
                heap.push(character);
                overflow = Some(heap);
            }
        }
        if let Some(heap) = overflow {
            debug_assert_ne!(heap, "");
            debug_assert!(!heap.chars().any(char::is_control));
            return Some(Self(Storage::Heap(heap.into_boxed_str())));
        }
        if len == 0 {
            return None;
        }
        let len = u8::try_from(len).expect("inline grapheme fits in u8");
        Some(Self(Storage::Inline { bytes, len }))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0.into_string()
    }
}

impl fmt::Debug for Grapheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Grapheme").field(&self.as_str()).finish()
    }
}

impl fmt::Display for Grapheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq for Grapheme {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for Grapheme {}

impl PartialOrd for Grapheme {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Grapheme {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Hash for Grapheme {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl Deref for Grapheme {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Grapheme {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<Grapheme> for String {
    fn from(grapheme: Grapheme) -> Self {
        grapheme.into_string()
    }
}

impl std::str::FromStr for Grapheme {
    type Err = GraphemeError;

    fn from_str(grapheme: &str) -> Result<Self, Self::Err> {
        Self::from_str(grapheme)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    use super::{Grapheme, GraphemeError, INLINE_MAX, Storage};

    fn hash_of(grapheme: &Grapheme) -> u64 {
        let mut hasher = DefaultHasher::new();
        grapheme.hash(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn grapheme_rejects_empty_and_control_characters_and_keeps_valid_text() {
        assert_eq!(Grapheme::new(String::new()), Err(GraphemeError::Empty));
        assert_eq!(Grapheme::from_str(""), Err(GraphemeError::Empty));
        assert_eq!(GraphemeError::Empty.to_string(), "a glyph has no grapheme");

        let control = Grapheme::new("\u{1b}[2J".to_owned()).unwrap_err();
        assert_eq!(
            control,
            GraphemeError::ControlCharacter("\u{1b}[2J".to_owned())
        );
        assert_eq!(Grapheme::from_str("\u{1b}[2J"), Err(control.clone()));
        assert!(control.to_string().contains("control character"));

        let del = Grapheme::new("a\x7f".to_owned()).unwrap_err();
        assert_eq!(del, GraphemeError::ControlCharacter("a\x7f".to_owned()));
        assert_eq!(Grapheme::from_str("a\x7f"), Err(del));

        let kept = Grapheme::new("👍🏽".to_owned()).unwrap();
        let kept_from_str = Grapheme::from_str("👍🏽").unwrap();
        assert_eq!(kept, kept_from_str);
        assert!(matches!(kept_from_str.0, Storage::Inline { .. }));
        assert_eq!(kept.as_str(), "👍🏽");
        assert_eq!(kept.into_string(), "👍🏽");

        let exact_inline = "z".repeat(INLINE_MAX);
        let inline = Grapheme::from_str(&exact_inline).unwrap();
        assert!(matches!(inline.0, Storage::Inline { .. }));
        assert_eq!(inline.as_str(), exact_inline);

        let heap_str = "z".repeat(INLINE_MAX + 1);
        let heap = Grapheme::from_str(&heap_str).unwrap();
        assert!(matches!(heap.0, Storage::Heap(_)));
        assert_eq!(heap.as_str(), heap_str);
    }

    #[test]
    fn sanitized_strips_controls_and_returns_none_when_empty() {
        assert_eq!(Grapheme::sanitized(String::new()), None);
        assert_eq!(Grapheme::sanitized("\x7f\u{0080}\u{009b}".to_owned()), None);
        let kept = Grapheme::sanitized("中\x7f\u{0080}".to_owned()).unwrap();
        assert_eq!(kept.as_str(), "中");
    }

    #[test]
    fn sanitized_str_matches_sanitized_for_empty_controls_and_utf8() {
        assert_eq!(Grapheme::sanitized_str(""), None);
        assert_eq!(
            Grapheme::sanitized_str("\x00\x1b\x7f\u{0080}\u{009b}"),
            None
        );

        for sample in [
            " ",
            "a",
            "中",
            "👍🏽",
            "e\u{0301}",
            "中\x7f\u{0080}",
            "\x1b👨\u{200d}👩\u{200d}👧\x7f",
        ] {
            let from_str = Grapheme::sanitized_str(sample);
            let from_string = Grapheme::sanitized(sample.to_owned());
            assert_eq!(from_str, from_string);
        }
    }

    #[test]
    fn inline_length_boundaries_and_heap_fallback_round_trip() {
        let exact_inline = "a".repeat(INLINE_MAX);
        assert_eq!(exact_inline.len(), INLINE_MAX);
        let inline_new = Grapheme::new(exact_inline.clone()).unwrap();
        let inline_sanitized = Grapheme::sanitized_str(&exact_inline).unwrap();
        assert!(matches!(inline_new.0, Storage::Inline { .. }));
        assert!(matches!(inline_sanitized.0, Storage::Inline { .. }));
        assert_eq!(inline_new.as_str(), exact_inline);
        assert_eq!(&*inline_new, exact_inline.as_str());
        assert_eq!(inline_new.as_ref(), exact_inline.as_str());
        assert_eq!(format!("{inline_new}"), exact_inline);
        assert_eq!(inline_new.clone().into_string(), exact_inline);
        assert_eq!(String::from(inline_sanitized), exact_inline);

        let exact_inline_with_controls = format!("\x1b{}\x7f", "b".repeat(INLINE_MAX));
        let sanitized_inline = Grapheme::sanitized_str(&exact_inline_with_controls).unwrap();
        assert!(matches!(sanitized_inline.0, Storage::Inline { .. }));
        assert_eq!(sanitized_inline.as_str(), "b".repeat(INLINE_MAX));

        let family_four = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        assert!(family_four.len() > INLINE_MAX);
        let heap_new = Grapheme::new(family_four.to_owned()).unwrap();
        let heap_sanitized = Grapheme::sanitized_str(family_four).unwrap();
        assert!(matches!(heap_new.0, Storage::Heap(_)));
        assert!(matches!(heap_sanitized.0, Storage::Heap(_)));
        assert_eq!(heap_new, heap_sanitized);
        assert_eq!(heap_new.as_str(), family_four);
        assert_eq!(format!("{heap_new}"), family_four);
        assert_eq!(heap_new.clone().into_string(), family_four);
        assert_eq!(String::from(heap_sanitized), family_four);

        let heap_with_controls = format!("\x1b{family_four}\x7f");
        let sanitized_heap = Grapheme::sanitized_str(&heap_with_controls).unwrap();
        assert!(matches!(sanitized_heap.0, Storage::Heap(_)));
        assert_eq!(sanitized_heap.as_str(), family_four);
        assert_eq!(sanitized_heap, heap_new);
    }

    #[test]
    fn equality_ordering_and_hashing_are_canonical_across_storage_variants() {
        let short_inline = Grapheme::new("a".to_owned()).unwrap();
        let short_heap = Grapheme(Storage::Heap(Box::from("a")));
        assert_eq!(short_inline, short_heap);
        assert_eq!(short_inline.cmp(&short_heap), std::cmp::Ordering::Equal);
        assert_eq!(hash_of(&short_inline), hash_of(&short_heap));
        assert_eq!(format!("{short_inline}"), format!("{short_heap}"));
        assert_eq!(format!("{short_inline:?}"), format!("{short_heap:?}"));

        let b_inline = Grapheme::new("b".to_owned()).unwrap();
        let long_heap = Grapheme::new("a".repeat(INLINE_MAX + 5)).unwrap();
        assert!(short_inline < long_heap);
        assert!(long_heap < b_inline);
    }
}
