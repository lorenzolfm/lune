use std::ffi::OsStr;
use std::fmt;
use std::path::Path;

use lune_protocol::said::Said;
use serde::{Deserialize, Serialize};

use crate::projects::{Dir, PATH_BYTES_MAX};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct OsDir(String);

impl OsDir {
    pub fn parse(text: &str) -> Result<OsDir, String> {
        if text.len() > PATH_BYTES_MAX {
            return Err(format!("a path is longer than {PATH_BYTES_MAX} bytes"));
        }
        if text.contains('\0') {
            return Err(format!("{text:?} has a NUL"));
        }
        if !text.starts_with('/') {
            return Err(format!("{text:?} is no absolute path"));
        }
        Ok(OsDir(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for OsDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&Dir> for OsDir {
    fn from(dir: &Dir) -> Self {
        OsDir(dir.as_str().to_owned())
    }
}

impl From<Dir> for OsDir {
    fn from(dir: Dir) -> Self {
        OsDir(String::from(dir))
    }
}

impl AsRef<Path> for OsDir {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl AsRef<OsStr> for OsDir {
    fn as_ref(&self) -> &OsStr {
        OsStr::new(&self.0)
    }
}

impl TryFrom<String> for OsDir {
    type Error = String;

    fn try_from(raw: String) -> Result<Self, String> {
        Self::parse(&raw)
    }
}

impl From<OsDir> for String {
    fn from(dir: OsDir) -> Self {
        dir.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ShortBranch(Said);

impl ShortBranch {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let Some(said) = Said::new(raw.to_owned()) else {
            return Err("branch name is empty".to_owned());
        };
        if said
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == ':')
        {
            return Err(format!("{raw:?} is no branch name"));
        }
        Ok(Self(said))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    #[must_use]
    pub fn as_said(&self) -> &Said {
        &self.0
    }
}

impl fmt::Display for ShortBranch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<ShortBranch> for String {
    fn from(branch: ShortBranch) -> Self {
        String::from(branch.0)
    }
}

impl TryFrom<String> for ShortBranch {
    type Error = String;

    fn try_from(raw: String) -> Result<Self, String> {
        Self::parse(&raw)
    }
}
