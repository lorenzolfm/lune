use std::collections::BTreeSet;
use std::fmt;

use crate::{MUX_ENV_NAME_BYTES_MAX, MUX_ENV_VALUE_BYTES_MAX, MUX_ENV_VARS_MAX};

pub const TERMINAL_VAR: &str = "LUNE_MUX_TERMINAL";

pub const TERMINAL_MADE_VAR: &str = "LUNE_MUX_TERMINAL_MADE";

pub const MUX_RESERVED_ENV_NAMES: [&str; 5] = [
    TERMINAL_VAR,
    TERMINAL_MADE_VAR,
    crate::program_resume::TOKEN_VAR,
    "TERM",
    "COLORTERM",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvNameError {
    Empty,
    TooLong,
    HasNul,
    HasEquals,
    Reserved,
}

impl fmt::Display for EnvNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnvNameError::Empty => f.write_str("is empty"),
            EnvNameError::TooLong => write!(f, "is over {MUX_ENV_NAME_BYTES_MAX} bytes"),
            EnvNameError::HasNul => f.write_str("has a NUL"),
            EnvNameError::HasEquals => f.write_str("has '='"),
            EnvNameError::Reserved => f.write_str("is reserved by lune-mux"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvValueError {
    TooLong,
    HasNul,
}

impl fmt::Display for EnvValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnvValueError::TooLong => write!(f, "is over {MUX_ENV_VALUE_BYTES_MAX} bytes"),
            EnvValueError::HasNul => f.write_str("has a NUL"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvVarError {
    Name(EnvNameError),
    Value(EnvValueError),
}

impl fmt::Display for EnvVarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnvVarError::Name(error) => write!(f, "name {error}"),
            EnvVarError::Value(error) => write!(f, "value {error}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvPushError {
    Full,
    Duplicate,
}

impl fmt::Display for EnvPushError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnvPushError::Full => write!(f, "has over {MUX_ENV_VARS_MAX} entries"),
            EnvPushError::Duplicate => f.write_str("duplicates an earlier variable"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvListError {
    TooMany,
    Entry { index: usize, error: EnvVarError },
    Duplicate { index: usize },
}

#[derive(Clone, PartialEq, Eq)]
pub struct MuxEnvVar {
    name: String,
    value: String,
}

impl MuxEnvVar {
    pub fn parse(
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<MuxEnvVar, EnvVarError> {
        let name = name.into();
        let value = value.into();
        if name.is_empty() {
            return Err(EnvVarError::Name(EnvNameError::Empty));
        }
        if name.len() > MUX_ENV_NAME_BYTES_MAX {
            return Err(EnvVarError::Name(EnvNameError::TooLong));
        }
        if name.contains('\0') {
            return Err(EnvVarError::Name(EnvNameError::HasNul));
        }
        if name.contains('=') {
            return Err(EnvVarError::Name(EnvNameError::HasEquals));
        }
        if MUX_RESERVED_ENV_NAMES.contains(&name.as_str()) {
            return Err(EnvVarError::Name(EnvNameError::Reserved));
        }
        if value.len() > MUX_ENV_VALUE_BYTES_MAX {
            return Err(EnvVarError::Value(EnvValueError::TooLong));
        }
        if value.contains('\0') {
            return Err(EnvVarError::Value(EnvValueError::HasNul));
        }
        Ok(MuxEnvVar { name, value })
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }
}

impl fmt::Debug for MuxEnvVar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MuxEnvVar")
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MuxEnv(Vec<MuxEnvVar>);

impl MuxEnv {
    #[must_use]
    pub const fn new() -> MuxEnv {
        MuxEnv(Vec::new())
    }

    pub fn parse(raw: impl IntoIterator<Item = (String, String)>) -> Result<MuxEnv, EnvListError> {
        let mut iter = raw.into_iter();
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for index in 0..=MUX_ENV_VARS_MAX {
            let Some((name, value)) = iter.next() else {
                break;
            };
            if index == MUX_ENV_VARS_MAX {
                return Err(EnvListError::TooMany);
            }
            let parsed = MuxEnvVar::parse(name, value)
                .map_err(|error| EnvListError::Entry { index, error })?;
            if !seen.insert(parsed.name.clone()) {
                return Err(EnvListError::Duplicate { index });
            }
            out.push(parsed);
        }
        assert!(out.len() <= MUX_ENV_VARS_MAX);
        Ok(MuxEnv(out))
    }

    pub fn try_push(&mut self, var: MuxEnvVar) -> Result<(), EnvPushError> {
        if self.0.iter().any(|existing| existing.name == var.name) {
            return Err(EnvPushError::Duplicate);
        }
        if self.0.len() >= MUX_ENV_VARS_MAX {
            return Err(EnvPushError::Full);
        }
        self.0.push(var);
        Ok(())
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn as_slice(&self) -> &[MuxEnvVar] {
        &self.0
    }

    pub fn iter(&self) -> std::slice::Iter<'_, MuxEnvVar> {
        self.0.iter()
    }
}

impl IntoIterator for MuxEnv {
    type Item = MuxEnvVar;
    type IntoIter = std::vec::IntoIter<MuxEnvVar>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a> IntoIterator for &'a MuxEnv {
    type Item = &'a MuxEnvVar;
    type IntoIter = std::slice::Iter<'a, MuxEnvVar>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mux_env_var_rejects_invalid_and_reserved_names_and_redacts_value() {
        let valid = MuxEnvVar::parse("GEMINI_API_KEY", "super-secret").unwrap();
        assert_eq!(valid.name(), "GEMINI_API_KEY");
        assert_eq!(valid.value(), "super-secret");
        let debug = format!("{valid:?}");
        assert!(debug.contains("GEMINI_API_KEY"), "{debug}");
        assert!(!debug.contains("super-secret"), "{debug}");

        assert_eq!(
            MuxEnvVar::parse("", "v"),
            Err(EnvVarError::Name(EnvNameError::Empty))
        );
        assert_eq!(
            MuxEnvVar::parse("a".repeat(MUX_ENV_NAME_BYTES_MAX + 1), "v"),
            Err(EnvVarError::Name(EnvNameError::TooLong))
        );
        assert_eq!(
            MuxEnvVar::parse("A\0B", "v"),
            Err(EnvVarError::Name(EnvNameError::HasNul))
        );
        assert_eq!(
            MuxEnvVar::parse("A=B", "v"),
            Err(EnvVarError::Name(EnvNameError::HasEquals))
        );
        for reserved in MUX_RESERVED_ENV_NAMES {
            assert_eq!(
                MuxEnvVar::parse(reserved, "v"),
                Err(EnvVarError::Name(EnvNameError::Reserved)),
                "reserved name {reserved}"
            );
        }
        assert_eq!(
            MuxEnvVar::parse("OK", "x".repeat(MUX_ENV_VALUE_BYTES_MAX + 1)),
            Err(EnvVarError::Value(EnvValueError::TooLong))
        );
        assert_eq!(
            MuxEnvVar::parse("OK", "a\0b"),
            Err(EnvVarError::Value(EnvValueError::HasNul))
        );
    }

    #[test]
    fn mux_env_rejects_duplicates_and_excess_entries() {
        let dup = MuxEnv::parse([
            ("GEMINI_API_KEY".to_owned(), "one".to_owned()),
            ("GEMINI_API_KEY".to_owned(), "two".to_owned()),
        ]);
        assert_eq!(dup, Err(EnvListError::Duplicate { index: 1 }));

        let too_many =
            MuxEnv::parse((0..=MUX_ENV_VARS_MAX).map(|i| (format!("V_{i}"), "ok".to_owned())));
        assert_eq!(too_many, Err(EnvListError::TooMany));
    }
}
