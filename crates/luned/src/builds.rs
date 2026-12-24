use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::api::{self, builds_response};
use crate::mux::own::server;
use crate::program::{self, Ran};
use crate::release::{self, Build};
use crate::terminate::Program;

pub const VERSION_LIMIT: Duration = Duration::from_secs(10);

const READ_MAX: usize = 32;

const PATH_DIRS_MAX: usize = 256;

const _: () = assert!(READ_MAX >= Program::ALL.len());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    bytes: u64,
    modified: i64,
    modified_nanos: i64,
}

impl Identity {
    fn of(path: &Path) -> Option<Identity> {
        let metadata = fs::metadata(path).ok()?;
        Some(Identity {
            device: metadata.dev(),
            inode: metadata.ino(),
            bytes: metadata.size(),
            modified: metadata.mtime(),
            modified_nanos: metadata.mtime_nsec(),
        })
    }
}

static READ: Mutex<BTreeMap<PathBuf, (Identity, Option<Build>)>> = Mutex::new(BTreeMap::new());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub build: Build,
    pub path: PathBuf,
}

impl Installed {
    #[must_use]
    pub fn to_api(&self) -> builds_response::Installed {
        builds_response::Installed {
            build: self.build.to_string(),
            path: self.path.as_os_str().as_bytes().to_vec(),
        }
    }

    #[must_use]
    pub fn of_api(said: &builds_response::Installed) -> Option<Installed> {
        let path = PathBuf::from(std::ffi::OsString::from_vec(said.path.clone()));
        if !path.is_absolute() {
            return None;
        }
        Some(Installed {
            build: Build::parse(&said.build)?,
            path,
        })
    }
}

#[must_use]
pub fn on_path(name: &str, dirs: &OsStr) -> Option<PathBuf> {
    assert!(!name.contains('/'), "a program on PATH is named bare");
    env::split_paths(dirs)
        .take(PATH_DIRS_MAX)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| runnable(candidate))
}

fn runnable(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[must_use]
pub fn installed(program: Program) -> Option<Installed> {
    let dirs = env::var_os("PATH")?;
    let found = on_path(program.name(), &dirs)?;
    let build = read(program, &found)?;
    Some(Installed { build, path: found })
}

fn read(program: Program, found: &Path) -> Option<Build> {
    let real = fs::canonicalize(found).ok()?;
    let identity = Identity::of(&real)?;
    let mut cache = READ.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((seen, build)) = cache.get(&real)
        && *seen == identity
    {
        return *build;
    }
    let Said::Answered(build) = said(program, &real) else {
        return None;
    };
    if cache.len() >= READ_MAX {
        cache.clear();
    }
    cache.insert(real, (identity, build));
    assert!(cache.len() <= READ_MAX);
    build
}

enum Said {
    Answered(Option<Build>),
    Unanswered,
}

fn said(program: Program, path: &Path) -> Said {
    let mut asked = Command::new(path);
    asked.arg("--version");
    match program::run(&mut asked, VERSION_LIMIT) {
        Ok(Ran::Ended { status, stdout, .. }) if status.success() => {
            Said::Answered(parse_version(program, &String::from_utf8_lossy(&stdout)))
        }
        Ok(Ran::Ended { status, .. }) if status.code().is_some() => Said::Answered(None),
        Ok(Ran::Ended { .. } | Ran::Stuck) | Err(_) => Said::Unanswered,
    }
}

#[must_use]
pub fn parse_version(program: Program, said: &str) -> Option<Build> {
    let build = said
        .trim()
        .strip_prefix(program.name())?
        .strip_prefix(' ')?;
    Build::parse(build)
}

#[must_use]
pub fn here() -> api::BuildsResponse {
    let installed = |program| installed(program).as_ref().map(Installed::to_api);
    let pid = rustix::process::getpid().as_raw_pid().cast_unsigned();
    let luned = builds_response::Program {
        running: Some(release::said().to_owned()),
        pid: Some(pid),
        installed: installed(Program::Luned),
    };
    let ran = server::ran();
    let lune_mux = builds_response::Program {
        running: ran
            .as_ref()
            .and_then(|ran| ran.build)
            .map(|build| build.to_string()),
        pid: ran
            .and_then(|ran| ran.pid)
            .map(|pid| pid.as_raw_pid().cast_unsigned()),
        installed: installed(Program::Mux),
    };
    let lune = builds_response::Program {
        running: None,
        pid: None,
        installed: installed(Program::Lune),
    };
    api::BuildsResponse {
        luned: Some(luned),
        lune_mux: Some(lune_mux),
        lune: Some(lune),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn script(dir: &Path, name: &str, says: &str) -> PathBuf {
        let path = dir.join(name);
        let written = Command::new("sh")
            .args([
                "-c",
                "printf '#!/bin/sh\\necho \"%s\"\\n' \"$1\" > \"$2.new\" && chmod 755 \"$2.new\" \
                 && mv \"$2.new\" \"$2\"",
                "sh",
                says,
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(written.success());
        path
    }

    #[test]
    fn a_program_on_path_is_the_first_runnable_one_of_its_name() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let unrunnable = first.path().join("luned");
        fs::write(&unrunnable, "not runnable").unwrap();
        fs::set_permissions(&unrunnable, fs::Permissions::from_mode(0o644)).unwrap();
        let runnable = script(second.path(), "luned", "luned 0.3.0+5");
        let dirs = env::join_paths([
            PathBuf::from("relative"),
            first.path().to_owned(),
            second.path().to_owned(),
        ])
        .unwrap();
        assert_eq!(on_path("luned", &dirs), Some(runnable));
        assert_eq!(on_path("lune-mux", &dirs), None);
        assert_eq!(on_path("luned", &OsString::new()), None);
    }

    #[test]
    fn an_installed_build_is_read_from_its_version_and_read_again_once_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = script(dir.path(), "lune-mux", "lune-mux 0.3.0+5");
        assert_eq!(read(Program::Mux, &path), Build::parse("0.3.0+5"));
        script(dir.path(), "lune-mux", "lune-mux 0.3.0+6 ");
        assert_eq!(read(Program::Mux, &path), Build::parse("0.3.0+6"));
        script(dir.path(), "lune-mux", "luned 0.3.0+7");
        assert_eq!(read(Program::Mux, &path), None, "another program's name");
    }

    #[test]
    fn a_program_ended_before_it_said_its_version_is_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let ends_once = "$([ -e $0.ran ] || { : > $0.ran; kill -KILL $$; })";
        let says = format!("lune-mux 0.3.0+5{ends_once}");
        let path = script(dir.path(), "lune-mux", &says);
        assert_eq!(read(Program::Mux, &path), None, "its first run is killed");
        assert_eq!(read(Program::Mux, &path), Build::parse("0.3.0+5"));
    }

    #[test]
    fn a_version_line_names_its_program_and_build() {
        let parsed = |said| parse_version(Program::Luned, said);
        assert_eq!(parsed("luned 0.3.0+12\n"), Build::parse("0.3.0+12"));
        assert_eq!(parsed("luned 0.3.0"), Build::parse("0.3.0"));
        assert_eq!(parsed("lune 0.3.0"), None);
        assert_eq!(parsed("luned0.3.0"), None);
        assert_eq!(parsed("luned 0.3"), None);
    }

    #[test]
    fn an_installed_build_crosses_the_wire_as_it_is() {
        let installed = Installed {
            build: Build::parse("0.3.0+9").unwrap(),
            path: PathBuf::from("/nix/profile/bin/luned"),
        };
        assert_eq!(Installed::of_api(&installed.to_api()), Some(installed));
        let relative = builds_response::Installed {
            build: "0.3.0+9".to_owned(),
            path: b"bin/luned".to_vec(),
        };
        assert_eq!(Installed::of_api(&relative), None);
    }
}
