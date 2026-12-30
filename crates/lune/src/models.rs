use std::env;
use std::ffi::OsString;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use luned::program::{self, Wanted};

use crate::brief::Asking;
use crate::host::{Event, Events};
use crate::jobs;

#[derive(Clone, Copy, Debug)]
pub struct Pin {
    pub file: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Fetched {
    Got(u64),
    Ended(Result<(), String>),
}

#[cfg(target_os = "macos")]
const SUM: &[&str] = &["shasum", "-a", "256"];
#[cfg(not(target_os = "macos"))]
const SUM: &[&str] = &["sha256sum"];

const FETCH: Duration = Duration::from_hours(1);

const CHECK: Duration = Duration::from_mins(2);

const PROGRESS: Duration = Duration::from_millis(250);

const LOCK_WAITS_MAX: usize = 32_768;

const PROGRESS_TICKS_MAX: usize = 32_768;

const _: () = assert!(LOCK_WAITS_MAX as u128 > FETCH.as_millis() / PROGRESS.as_millis());
const _: () = assert!(PROGRESS_TICKS_MAX as u128 > FETCH.as_millis() / PROGRESS.as_millis());

impl Pin {
    pub fn path(&self) -> Result<PathBuf, String> {
        self.kept_in(env::var_os("XDG_DATA_HOME"), env::var_os("HOME"))
    }

    pub(crate) fn kept_in(
        &self,
        data: Option<OsString>,
        home: Option<OsString>,
    ) -> Result<PathBuf, String> {
        let set =
            |value: Option<OsString>| value.map(PathBuf::from).filter(|path| path.is_absolute());
        let data = set(data)
            .or_else(|| set(home).map(|home| home.join(".local").join("share")))
            .ok_or("neither XDG_DATA_HOME nor HOME is set to an absolute path")?;
        Ok(data
            .join("lune")
            .join("models")
            .join(self.sha256)
            .join(self.file))
    }

    pub(crate) fn whole(&self, path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|kept| kept.is_file() && kept.len() == self.bytes)
    }
}

pub fn fetched(pins: &[Pin]) -> bool {
    pins.iter()
        .all(|pin| pin.path().is_ok_and(|path| pin.whole(&path)))
}

pub const fn bytes(pins: &[Pin]) -> u64 {
    let (mut at, mut bytes) = (0, 0);
    while at < pins.len() {
        bytes += pins[at].bytes;
        at += 1;
    }
    bytes
}

pub fn fetch(
    pins: &'static [Pin],
    events: &Events,
    event: impl Fn(Fetched) -> Event + Copy + Send + Sync + 'static,
    useful: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<Asking, jobs::Busy> {
    let slot = jobs::try_slot()?;
    let to_loop = Mutex::new(events.to_loop());
    Ok(Asking::on_slot_due(
        slot,
        events,
        move |ended| event(Fetched::Ended(ended)),
        move |wanted, due| {
            let tell = |got: u64| {
                let _ = to_loop
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .send(event(Fetched::Got(got)));
            };
            due.pay(useful().and_then(|()| all(pins, wanted, &tell)));
        },
    ))
}

fn all(pins: &[Pin], wanted: &Wanted, tell: &(dyn Fn(u64) + Sync)) -> Result<(), String> {
    let mut before = 0;
    for pin in pins {
        fetching(pin, wanted, &|got| tell(before + got))?;
        before += pin.bytes;
    }
    Ok(())
}

fn fetching(pin: &Pin, wanted: &Wanted, tell: &(dyn Fn(u64) + Sync)) -> Result<(), String> {
    let path = pin.path()?;
    let mut sum = Command::new(SUM[0]);
    sum.args(&SUM[1..]);
    fetching_at(pin, &path, Command::new("curl"), sum, wanted, tell)
}

fn fetching_at(
    pin: &Pin,
    path: &Path,
    mut curl: Command,
    sum: Command,
    wanted: &Wanted,
    tell: &(dyn Fn(u64) + Sync),
) -> Result<(), String> {
    if pin.whole(path) {
        return Ok(());
    }
    let folder = path.parent().ok_or("the model is kept in no folder")?;
    fs::create_dir_all(folder)
        .map_err(|error| format!("no folder for the model, {}: {error}", folder.display()))?;
    let part = path.with_added_extension("part");
    let report = || {
        if let Ok(got) = fs::metadata(&part) {
            tell(got.len());
        }
    };
    let lock = File::create(path.with_added_extension("lock"))
        .map_err(|error| format!("the model takes no lock: {error}"))?;
    let lock_deadline = Instant::now() + FETCH;
    let mut locked = false;
    for _ in 0..LOCK_WAITS_MAX {
        match lock.try_lock() {
            Ok(()) => {
                locked = true;
                break;
            }
            Err(TryLockError::WouldBlock) => {
                report();
                if Instant::now() >= lock_deadline {
                    return Err("another fetch held the model lock too long".to_owned());
                }
                if !wanted.wait_for(PROGRESS) {
                    return Err("given up".to_owned());
                }
            }
            Err(TryLockError::Error(error)) => {
                return Err(format!("the model takes no lock: {error}"));
            }
        }
    }
    if !locked {
        return Err("another fetch held the model lock too long".to_owned());
    }
    if pin.whole(path) {
        return Ok(());
    }
    if fs::metadata(&part).is_ok_and(|kept| kept.len() > pin.bytes) {
        fs::remove_file(&part)
            .map_err(|error| format!("a model file too long to go on with stays: {error}"))?;
    }
    let fetched = if pin.whole(&part) {
        Ok(())
    } else {
        curl.args([
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--retry",
            "3",
            "--continue-at",
            "-",
        ]);
        curl.arg("--output").arg(&part).arg(pin.url);
        let held = lock
            .try_clone()
            .map_err(|error| format!("the model takes no lock: {error}"))?;
        let ran = thread::scope(|scope| {
            let (done, finished) = mpsc::sync_channel(1);
            let _progress = thread::Builder::new()
                .name("model fetch progress".to_owned())
                .spawn_scoped(scope, move || {
                    for _ in 0..PROGRESS_TICKS_MAX {
                        match finished.recv_timeout(PROGRESS) {
                            Err(RecvTimeoutError::Timeout) => report(),
                            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                })?;
            let ran = program::run_while_reading(&mut curl, FETCH, wanted, Stdio::from(held));
            match done.try_send(()) {
                Ok(()) | Err(TrySendError::Disconnected(())) => {}
                Err(TrySendError::Full(())) => {
                    unreachable!("fetch progress channel takes one done message");
                }
            }
            ran
        });
        match ran {
            Ok(Some(ran)) => ran.answer().map(drop).map_err(|why| format!("curl: {why}")),
            Ok(None) => Err("given up".to_owned()),
            Err(error) => Err(format!("lune fetches the model with curl: {error}")),
        }
    };
    fetched?;
    if let Err(error) = check(pin, &part, sum, wanted) {
        let why = match error {
            CheckError::Mismatch(why) => {
                let _ = fs::remove_file(&part);
                why
            }
            CheckError::Other(why) => why,
        };
        return Err(why);
    }
    fs::rename(&part, path).map_err(|error| format!("the model is not kept: {error}"))
}

enum CheckError {
    Mismatch(String),
    Other(String),
}

fn check(pin: &Pin, file: &Path, mut sum: Command, wanted: &Wanted) -> Result<(), CheckError> {
    let bytes = fs::metadata(file)
        .map_err(|error| CheckError::Other(format!("the model is gone: {error}")))?
        .len();
    if bytes != pin.bytes {
        return Err(CheckError::Mismatch(format!(
            "{} came {bytes} bytes long, and not {}",
            pin.file, pin.bytes
        )));
    }
    sum.arg(file);
    let said = program::run_while(&mut sum, CHECK, wanted)
        .map_err(|error| CheckError::Other(format!("{}: {error}", SUM[0])))?
        .ok_or_else(|| CheckError::Other("given up".to_owned()))?
        .answer()
        .map_err(|why| CheckError::Other(format!("{}: {why}", SUM[0])))?;
    match String::from_utf8_lossy(&said).split_whitespace().next() {
        Some(sum) if sum == pin.sha256 => Ok(()),
        _ => Err(CheckError::Mismatch(format!(
            "the {} that came is not lune's pin: its SHA-256 differs",
            pin.file
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: Pin = Pin {
        file: "model.gguf",
        url: "",
        bytes: 1024,
        sha256: "abc",
    };

    #[test]
    fn a_file_is_kept_where_xdg_data_home_says_or_under_home() {
        let set = |value: &str| Some(OsString::from(value));
        let kept = PIN.kept_in(set("/data"), set("/home/you"));
        assert_eq!(kept, Ok(PathBuf::from("/data/lune/models/abc/model.gguf")));
        let kept = PIN.kept_in(set("relative"), set("/home/you"));
        let under_home = "/home/you/.local/share/lune/models/abc/model.gguf";
        assert_eq!(kept, Ok(PathBuf::from(under_home)));
        assert!(PIN.kept_in(None, set("relative")).is_err());
    }

    #[test]
    fn only_a_file_of_its_size_is_in() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join(PIN.file);
        assert!(!PIN.whole(&path));
        let file = File::create(&path).unwrap();
        file.set_len(PIN.bytes / 2).unwrap();
        assert!(!PIN.whole(&path));
        file.set_len(PIN.bytes).unwrap();
        assert!(PIN.whole(&path));
    }

    #[test]
    fn a_model_is_as_many_bytes_as_its_files() {
        assert_eq!(bytes(&[PIN, Pin { bytes: 1, ..PIN }]), 1025);
    }

    #[test]
    fn a_model_of_no_use_is_not_fetched() {
        let (events, heard) = crate::host::events();
        let no_use = || Err("this machine has no speakers".to_owned());
        let _asking = fetch(&[PIN], &events, Event::VoiceFetched, no_use);
        let Event::VoiceFetched(fetched) = heard.wait("how the fetch went") else {
            panic!("it says how the fetch went");
        };
        let why = "this machine has no speakers".to_owned();
        assert_eq!(fetched, Fetched::Ended(Err(why)));
    }

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script, "curl"]);
        command
    }

    #[test]
    fn part_file_is_kept_on_cancel_and_network_error_and_deleted_on_mismatch() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("model.gguf");
        let part = path.with_added_extension("part");

        fs::write(&part, b"partial").unwrap();
        let (cancel, wanted) = program::cancel();
        cancel.give_up();
        let pin = Pin {
            file: "model.gguf",
            url: "https://example.invalid/model.gguf",
            bytes: 16,
            sha256: "0000",
        };
        let cancelled = fetching_at(
            &pin,
            &path,
            shell("exit 0"),
            shell("printf '0000  %s\\n' \"$1\""),
            &wanted,
            &|_| {},
        );
        assert_eq!(cancelled, Err("given up".to_owned()));
        assert_eq!(fs::read(&part).unwrap(), b"partial");

        let (_cancel, wanted) = program::cancel();
        let network_err = fetching_at(
            &pin,
            &path,
            shell("exit 22"),
            shell("printf '0000  %s\\n' \"$1\""),
            &wanted,
            &|_| {},
        );
        assert!(
            network_err
                .as_ref()
                .is_err_and(|why| why.starts_with("curl:")),
            "{network_err:?}"
        );
        assert_eq!(fs::read(&part).unwrap(), b"partial");

        let size_mismatch = fetching_at(
            &pin,
            &path,
            shell("exit 0"),
            shell("printf '0000  %s\\n' \"$1\""),
            &wanted,
            &|_| {},
        );
        assert!(
            size_mismatch
                .as_ref()
                .is_err_and(|why| why.contains("came 7 bytes long")),
            "{size_mismatch:?}"
        );
        assert!(!part.exists());

        fs::write(&part, b"0123456789abcdef").unwrap();
        let mismatch = fetching_at(
            &pin,
            &path,
            shell("exit 0"),
            shell("printf 'deadbeef  %s\\n' \"$1\""),
            &wanted,
            &|_| {},
        );
        assert!(
            mismatch
                .as_ref()
                .is_err_and(|why| why.contains("SHA-256 differs")),
            "{mismatch:?}"
        );
        assert!(!part.exists());
    }

    #[test]
    fn a_part_file_longer_than_its_pin_is_fetched_anew() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("model.gguf");
        let part = path.with_added_extension("part");
        fs::write(&part, b"longer than the pin").unwrap();
        let pin = Pin {
            file: "model.gguf",
            url: "https://example.invalid/model.gguf",
            bytes: 5,
            sha256: "abcd",
        };
        let (_cancel, wanted) = program::cancel();
        let from_nothing = r#"
set -eu
while [ "$1" != "--output" ]; do shift; done
test ! -e "$2"
printf 'model' > "$2"
"#;
        let fetched = fetching_at(
            &pin,
            &path,
            shell(from_nothing),
            shell("printf 'abcd  %s\\n' \"$1\""),
            &wanted,
            &|_| {},
        );
        assert_eq!(fetched, Ok(()));
        assert_eq!(fs::read(&path).unwrap(), b"model");
        assert!(!part.exists());
    }

    #[test]
    fn curl_resumes_from_existing_part_file() {
        let body = b"hello resumable model";
        let sha256 = "f6c85a21641291a0c7f88b837f4b5ea7dec05d1d775290f721d7cf90f9a98602";
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("model.gguf");
        let part = path.with_added_extension("part");
        fs::write(&part, &body[..6]).unwrap();

        let pin = Pin {
            file: "model.gguf",
            url: "https://example.invalid/model.gguf",
            bytes: body.len() as u64,
            sha256,
        };
        let resume_script = r#"
set -eu
resume=0
out=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --continue-at)
      if [ "${2:-}" = "-" ]; then resume=1; fi
      shift 2
      ;;
    --output)
      out="$2"
      shift 2
      ;;
    *)
      shift
      ;;
  esac
done
test "$resume" -eq 1
test -n "$out"
printf '%s' 'resumable model' >> "$out"
"#;
        let sum_script = format!("printf '{sha256}  %s\\n' \"$1\"");
        let (_cancel, wanted) = program::cancel();
        let result = fetching_at(
            &pin,
            &path,
            shell(resume_script),
            shell(&sum_script),
            &wanted,
            &|_| {},
        );
        assert_eq!(result, Ok(()));
        assert_eq!(fs::read(&path).unwrap(), body);
        assert!(!part.exists());
    }
}
