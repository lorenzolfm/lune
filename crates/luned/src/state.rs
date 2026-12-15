use std::env;
use std::fmt;
use std::path::PathBuf;

pub fn path(name: &str) -> Result<PathBuf, Unset> {
    Ok(folder()?.join(name))
}

pub fn folder() -> Result<PathBuf, Unset> {
    let set = |name: &str| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|value| value.is_absolute())
    };
    let state = set("XDG_STATE_HOME")
        .or_else(|| set("HOME").map(|home| home.join(".local").join("state")))
        .ok_or(Unset)?;
    Ok(state.join("lune"))
}

pub fn worktrees_folder() -> Result<PathBuf, DataUnset> {
    worktrees_folder_in(env::var_os("XDG_DATA_HOME"), env::var_os("HOME"))
}

fn worktrees_folder_in(
    xdg_data_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Result<PathBuf, DataUnset> {
    let absolute = |value: Option<std::ffi::OsString>| {
        value.map(PathBuf::from).filter(|path| path.is_absolute())
    };
    let data = absolute(xdg_data_home)
        .or_else(|| absolute(home).map(|home| home.join(".local").join("share")))
        .ok_or(DataUnset)?;
    Ok(data.join("lune").join("worktrees"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unset;

impl fmt::Display for Unset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("neither XDG_STATE_HOME nor HOME is set to an absolute path")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataUnset;

impl fmt::Display for DataUnset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("neither XDG_DATA_HOME nor HOME is set to an absolute path")
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn worktrees_folder_uses_xdg_data_home_or_home_and_refuses_relative() {
        assert_eq!(
            worktrees_folder_in(
                Some(OsString::from("/data/home")),
                Some(OsString::from("/home/user")),
            ),
            Ok(PathBuf::from("/data/home/lune/worktrees"))
        );
        assert_eq!(
            worktrees_folder_in(None, Some(OsString::from("/home/user"))),
            Ok(PathBuf::from("/home/user/.local/share/lune/worktrees"))
        );
        assert_eq!(
            worktrees_folder_in(
                Some(OsString::from("relative/data")),
                Some(OsString::from("/home/user")),
            ),
            Ok(PathBuf::from("/home/user/.local/share/lune/worktrees"))
        );
        assert_eq!(
            worktrees_folder_in(
                Some(OsString::from("relative/data")),
                Some(OsString::from("relative/home")),
            ),
            Err(DataUnset)
        );
        assert_eq!(worktrees_folder_in(None, None), Err(DataUnset));
    }
}
