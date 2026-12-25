use std::io::{self, ErrorKind};
#[cfg(target_os = "macos")]
use std::os::unix::process::CommandExt as _;
#[cfg(target_os = "macos")]
use std::process::Child;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use lune_protocol::forwards::ForwardUrl;
use lune_protocol::said::Said;

use crate::desktop;
use crate::host::{Event, Events};
use crate::jobs;
use crate::notices::Level;
use crate::pull::PageLink;

const OPENER: &str = if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

const HELD: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub struct Browser {
    asked: Option<(String, Instant)>,
}

impl Browser {
    pub fn open(&mut self, link: &PageLink, events: &Events, now: Instant) -> Result<(), String> {
        if desktop::elsewhere() {
            let why = "lune runs over ssh, far from your browser: `y p` copies the link";
            return Err(why.to_owned());
        }
        self.open_with(Command::new(OPENER), &link.url(), events, now)
    }

    pub fn open_forward(
        &mut self,
        url: &ForwardUrl,
        events: &Events,
        now: Instant,
    ) -> Result<(), String> {
        if desktop::elsewhere() {
            let why = "lune runs over ssh, far from your browser: Ctrl+y copies the URL";
            return Err(why.to_owned());
        }
        self.open_with(Command::new(OPENER), url.as_str(), events, now)
    }

    fn open_with(
        &mut self,
        opener: Command,
        url: &str,
        events: &Events,
        now: Instant,
    ) -> Result<(), String> {
        let held = self
            .asked
            .as_ref()
            .is_some_and(|(page, then)| page == url && now.saturating_duration_since(*then) < HELD);
        if !held {
            open_by(opener, url, events)?;
        }
        self.asked = Some((url.to_owned(), now));
        Ok(())
    }
}

fn open_by(mut opener: Command, url: &str, events: &Events) -> Result<(), String> {
    let slot = jobs::try_slot().map_err(|busy| busy.to_string())?;
    let program = opener.get_program().to_string_lossy().into_owned();
    opener
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut opening = spawn_detached(&mut opener).map_err(|error| match error.kind() {
        ErrorKind::NotFound => format!("{program} is not on the PATH"),
        _ => format!("{program}: {error}"),
    })?;
    let events = events.to_loop();
    slot.run(move || {
        let why = match opening.child().wait() {
            Ok(status) if status.success() => return,
            Ok(status) => format!("{program} did not open the link: {status}"),
            Err(error) => format!("{program}: {error}"),
        };
        let why = Said::new(why).expect("an opener error says why");
        let _ = events.send(Event::Notice(Level::Error, why));
    });
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) struct Opening(Child);

#[cfg(target_os = "macos")]
impl Opening {
    pub(crate) fn child(&mut self) -> &mut Child {
        &mut self.0
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn spawn_detached(opener: &mut Command) -> io::Result<Opening> {
    luned::program::spawn(opener.process_group(0)).map(Opening)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn spawn_detached(opener: &mut Command) -> io::Result<luned::program::Alone> {
    luned::program::Alone::started(opener)
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::pull::Link;

    const URL: &str = "https://github.com/owner/repo/pull/249";

    fn said_by(opener: Command) -> (Result<(), String>, Vec<String>) {
        let (events, heard) = crate::host::events();
        let started = open_by(opener, &Link::parse(URL).expect("a link").url(), &events);
        drop(events);
        let notice = |event| match event {
            Event::Notice(_, notice) => notice.into(),
            _ => panic!("an event other than a notice"),
        };
        (started, heard.into_iter().map(notice).collect())
    }

    fn shell(script: &str) -> Command {
        let mut shell = Command::new("sh");
        shell.args(["-c", script, "opener"]);
        shell
    }

    #[test]
    fn what_opens_a_page_is_handed_it_and_says_nothing_of_it() {
        let script = format!("test \"$1\" = {URL}");
        assert_eq!(said_by(shell(&script)), (Ok(()), Vec::new()));
    }

    #[test]
    fn what_fails_to_open_a_page_says_so() {
        let (started, said) = said_by(shell("exit 3"));
        assert_eq!(started, Ok(()));
        assert_eq!(said, ["sh did not open the link: exit status: 3"]);
    }

    #[test]
    fn what_is_not_there_to_open_a_page_says_so() {
        let (started, said) = said_by(Command::new("lune-no-such-opener"));
        assert_eq!(
            started,
            Err("lune-no-such-opener is not on the PATH".to_owned())
        );
        assert_eq!(said, Vec::<String>::new());
    }

    #[test]
    fn a_key_held_opens_its_page_once() {
        let (events, heard) = crate::host::events();
        let page = Link::parse(URL).expect("a link");
        let other = Link::parse("https://github.com/owner/repo/pull/250").expect("a link");
        let mut browser = Browser::default();
        let start = Instant::now();
        assert_eq!(
            browser.open_with(shell("exit 0"), &page.url(), &events, start),
            Ok(())
        );

        let mut asks = |link: &Link, at: Instant| {
            browser
                .open_with(
                    Command::new("lune-no-such-opener"),
                    &link.url(),
                    &events,
                    at,
                )
                .is_err()
        };
        let just_short = HELD.saturating_sub(Duration::from_millis(1));
        let first_repeat = start + just_short;
        let next_repeat = first_repeat + just_short;
        assert!(!asks(&page, first_repeat), "the first repeat");
        assert!(!asks(&page, next_repeat), "a repeat after it");
        assert!(asks(&other, next_repeat), "another page");
        let pressed_again = next_repeat + HELD;
        assert!(asks(&page, pressed_again), "the same page, later");
        assert!(asks(&page, pressed_again), "what could not start");
        drop(events);
        assert_eq!(heard.into_iter().count(), 0);
    }

    #[test]
    fn open_by_refuses_without_spawning_when_the_job_pool_is_full() {
        let dir = tempfile::tempdir().expect("a temp folder");
        let marker = dir.path().join("ran");
        let script = format!("touch '{}'", marker.display());
        let (events, _heard) = crate::host::events();
        let started = jobs::with_full_pool(|| {
            open_by(
                shell(&script),
                &Link::parse(URL).expect("a link").url(),
                &events,
            )
        });

        let err = started.expect_err("a full job pool refuses before spawning");
        assert!(
            err.contains(&format!("at most {} background jobs", jobs::JOBS_MAX)),
            "unexpected error: {err}"
        );
        assert!(
            !marker.exists(),
            "opener process must not spawn when no job slot is available"
        );
    }

    #[test]
    fn detached_opener_runs_in_a_process_group_of_its_own() {
        let mut sleeps = Command::new("sleep");
        sleeps
            .arg("10")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut opening = spawn_detached(&mut sleeps).expect("sleep runs");
        let pid = rustix::process::Pid::from_child(opening.child());
        let group = rustix::process::getpgid(Some(pid));
        opening.child().kill().expect("sleep is killed");
        opening.child().wait().expect("sleep ends");
        assert_eq!(group, Ok(pid));
    }
}
