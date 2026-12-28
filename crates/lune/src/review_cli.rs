use std::io::{self, BufRead, Read as _, Write};
use std::num::NonZeroUsize;
use std::path::Path;
use std::process::ExitCode;

use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_protocol::github::{GitHubPullPage, PullPage};
use luned::ack::{
    self, AckKind, AckNote, InspectedAck, NOTE_BYTES_MAX, ReviewLink, Submission, Unposted,
    WorktreeHead, short_sha,
};

use crate::agreed;

pub(crate) const PROMPT_ATTEMPTS_MAX: usize = 8;

const INPUT_LINE_BYTES_MAX: NonZeroUsize =
    NonZeroUsize::new(NOTE_BYTES_MAX + 2).expect("note line bound is non-zero");

const _: () = assert!(PROMPT_ATTEMPTS_MAX > 0);
const _: () = assert!(INPUT_LINE_BYTES_MAX.get() > NOTE_BYTES_MAX);

enum CliError {
    Message(String),
    PromptIo,
}

pub fn run(page: &PullPage) -> ExitCode {
    let cwd = match agreed::directory(None) {
        Ok(dir) => dir,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut err = io::stderr().lock();
    let mut out = io::stdout().lock();
    let mut posted_watch = None;
    let code = run_ack_with_posted(
        page,
        Some(&cwd),
        &mut input,
        &mut err,
        &mut out,
        &mut posted_watch,
    );
    if let Some((gh_page, head)) = posted_watch {
        record_posted_watch(gh_page, head, Some(&cwd), None, &mut err);
    }
    code
}

pub(crate) fn record_posted_watch(
    page: GitHubPullPage,
    head: GitOid,
    cwd: Option<&Dir>,
    state_dir: Option<&Path>,
    err: &mut impl Write,
) {
    let matching_dir = cwd
        .filter(|dir| {
            luned::ack::cwd_matches_repo(dir, page.as_pull_page()).is_ok_and(|matched| matched)
        })
        .cloned();
    let notified_daemon = luned::folder::find()
        .ok()
        .and_then(|path| luned::folder::open(&path).ok().flatten())
        .filter(|folder| folder.socket().exists())
        .and_then(|folder| {
            crate::reach::Luned::at(
                folder.path(),
                &crate::machines::Machine::Local,
                crate::daemon::ASKING,
            )
            .ok()
        })
        .is_some_and(|mut daemon| {
            daemon
                .watch_review(&page, &head, matching_dir.as_ref())
                .is_ok()
        });
    if !notified_daemon {
        let resolved_dir;
        let state_dir = match state_dir {
            Some(dir) => Ok(dir),
            None => match luned::state::folder() {
                Ok(dir) => {
                    resolved_dir = dir;
                    Ok(resolved_dir.as_path())
                }
                Err(why) => Err(why.to_string()),
            },
        };
        if let Err(why) = state_dir.and_then(|dir| {
            luned::review_watch::record_user_posted_at(dir, page, head, matching_dir)
        }) {
            let _ = writeln!(err, "warning: could not record watched PR: {why}");
        }
    }
}

fn run_ack_with_posted(
    page: &PullPage,
    cwd: Option<&Dir>,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    out: &mut impl Write,
    posted_watch: &mut Option<(GitHubPullPage, GitOid)>,
) -> ExitCode {
    let inspected = match ack::inspect_for_cli(page, cwd) {
        Ok(inspected) => inspected,
        Err(why) => return report_error(prompt, &why),
    };
    run_ack_inspected(page, &inspected, input, prompt, out, |submission| {
        let link = submission.post()?;
        ack::record_draft_ack_posted(submission.page(), submission.head(), &link);
        if let Ok(gh_page) = GitHubPullPage::of(submission.page().clone()) {
            *posted_watch = Some((gh_page, submission.head().clone()));
        }
        Ok(link)
    })
}

fn run_ack_inspected(
    page: &PullPage,
    inspected: &InspectedAck,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    out: &mut impl Write,
    post: impl FnOnce(&Submission) -> Result<ReviewLink, Unposted>,
) -> ExitCode {
    match run_ack_inspected_checked(page, inspected, input, prompt, out, post) {
        Ok(code) => code,
        Err(CliError::Message(why)) => report_error(prompt, &why),
        Err(CliError::PromptIo) => ExitCode::FAILURE,
    }
}

fn run_ack_inspected_checked(
    page: &PullPage,
    inspected: &InspectedAck,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    out: &mut impl Write,
    post: impl FnOnce(&Submission) -> Result<ReviewLink, Unposted>,
) -> Result<ExitCode, CliError> {
    let target = format!("{}{}", page.repository(), page.number());
    if let WorktreeHead::Moved(moved) = inspected.worktree() {
        let local = moved.local_head();
        let head = moved.head();
        write_prompt_line(
            prompt,
            &format!(
                "warning: worktree is on {} ({local}), but {target} on GitHub is on {} ({head})",
                short_sha(local),
                short_sha(head),
            ),
        )?;
        write_prompt_line(prompt, "you reviewed one commit and would ACK another.")?;
        if !ask_yes_no(prompt, input, "Continue anyway? [y/N] ")? {
            write_prompt_line(prompt, "cancelled; nothing posted")?;
            return Ok(ExitCode::FAILURE);
        }
    }

    let Some(kind) = ask_kind(
        prompt,
        input,
        &format!(
            "ACK or utACK for {target} at {}? [a=ACK / u=utACK / q=cancel] (a): ",
            short_sha(inspected.head())
        ),
    )?
    else {
        write_prompt_line(prompt, "cancelled; nothing posted")?;
        return Ok(ExitCode::FAILURE);
    };

    let note = ask_note(prompt, input)?;
    let submission = Submission::new(page.clone(), inspected.head().clone(), kind, note);
    let body = submission.body();
    write_prompt_line(prompt, &format!("Will post COMMENT review on {target}:"))?;
    for line in body.lines() {
        write_prompt_line(prompt, &format!("  {line}"))?;
    }
    if !ask_yes_no(prompt, input, "Post COMMENT review? [y/N] ")? {
        write_prompt_line(prompt, "cancelled; nothing posted")?;
        return Ok(ExitCode::FAILURE);
    }

    match post(&submission) {
        Ok(review_url) => {
            writeln!(out, "{}", review_url.url())
                .map_err(|error| CliError::Message(format!("stdout does not write: {error}")))?;
            Ok(ExitCode::SUCCESS)
        }
        Err(Unposted::Refused(why)) => Err(CliError::Message(why)),
        Err(Unposted::InDoubt(why)) => Err(CliError::Message(format!(
            "review may have been posted: {why}"
        ))),
    }
}

fn report_error(prompt: &mut impl Write, why: &str) -> ExitCode {
    assert_ne!(why, "");
    if writeln!(prompt, "lune: {why}").is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::FAILURE
}

fn write_prompt(prompt: &mut impl Write, text: &str) -> Result<(), CliError> {
    write!(prompt, "{text}").map_err(|_| CliError::PromptIo)?;
    prompt.flush().map_err(|_| CliError::PromptIo)
}

fn write_prompt_line(prompt: &mut impl Write, text: &str) -> Result<(), CliError> {
    writeln!(prompt, "{text}").map_err(|_| CliError::PromptIo)
}

pub(crate) fn read_bounded_line(
    input: &mut impl BufRead,
    max_bytes: NonZeroUsize,
) -> Result<Option<String>, String> {
    let max_bytes = max_bytes.get();
    let mut bytes = Vec::new();
    let limit = u64::try_from(max_bytes)
        .expect("input line bound fits in u64")
        .saturating_add(1);
    let read = input
        .by_ref()
        .take(limit)
        .read_until(b'\n', &mut bytes)
        .map_err(|error| format!("stdin does not read: {error}"))?;
    assert_eq!(read, bytes.len());
    if read == 0 {
        return Ok(None);
    }
    if bytes.len() > max_bytes {
        return Err(format!("input line exceeds {max_bytes} bytes"));
    }
    assert!(bytes.len() <= max_bytes);
    let line =
        String::from_utf8(bytes).map_err(|error| format!("stdin is not valid UTF-8: {error}"))?;
    Ok(Some(line))
}

fn read_line(input: &mut impl BufRead) -> Result<Option<String>, CliError> {
    read_bounded_line(input, INPUT_LINE_BYTES_MAX).map_err(CliError::Message)
}

fn ask_yes_no(
    prompt: &mut impl Write,
    input: &mut impl BufRead,
    question: &str,
) -> Result<bool, CliError> {
    assert_ne!(question, "");
    write_prompt(prompt, question)?;
    let Some(answer) = read_line(input)? else {
        return Ok(false);
    };
    let trimmed = answer.trim();
    Ok(trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes"))
}

fn ask_kind(
    prompt: &mut impl Write,
    input: &mut impl BufRead,
    question: &str,
) -> Result<Option<AckKind>, CliError> {
    assert_ne!(question, "");
    for _ in 0..PROMPT_ATTEMPTS_MAX {
        write_prompt(prompt, question)?;
        let Some(answer) = read_line(input)? else {
            return Ok(None);
        };
        match answer.trim().to_ascii_lowercase().as_str() {
            "" | "a" | "ack" => return Ok(Some(AckKind::Ack)),
            "u" | "utack" => return Ok(Some(AckKind::UtAck)),
            "q" | "quit" | "n" | "no" | "cancel" => return Ok(None),
            _ => {
                write_prompt_line(prompt, "enter `a` for ACK, `u` for utACK, or `q` to cancel")?;
            }
        }
    }
    Err(CliError::Message("too many invalid answers".to_owned()))
}

fn ask_note(
    prompt: &mut impl Write,
    input: &mut impl BufRead,
) -> Result<Option<AckNote>, CliError> {
    write_prompt(prompt, "Optional note (leave blank for none): ")?;
    let Some(answer) = read_line(input)? else {
        return Ok(None);
    };
    let line = answer
        .strip_suffix("\r\n")
        .or_else(|| answer.strip_suffix('\n'))
        .unwrap_or(&answer);
    AckNote::parse(line).map_err(CliError::Message)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io::Cursor;

    use lune_domain::flows::GitOid;
    use lune_protocol::github::PullPage;
    use luned::ack::ReviewLink;

    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn page() -> PullPage {
        PullPage::parse("https://github.com/owner/repo/pull/42").unwrap()
    }

    #[test]
    fn posts_utack_with_note_and_prints_review_link_when_confirmed() {
        let sha = GitOid::parse(SHA_A).unwrap();
        let inspected = InspectedAck::checked(sha.clone(), sha);
        let mut input = Cursor::new("u\nread the diff carefully\ny\n");
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let posted_submission = RefCell::new(None);
        let review_url = "https://github.com/owner/repo/pull/42#pullrequestreview-101";

        let code = run_ack_inspected(
            &page(),
            &inspected,
            &mut input,
            &mut prompt,
            &mut out,
            |sub| {
                *posted_submission.borrow_mut() = Some(sub.clone());
                Ok(ReviewLink::parse_for_pull(review_url, sub.page()).unwrap())
            },
        );

        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(String::from_utf8(out).unwrap().trim(), review_url);
        let sub = posted_submission.into_inner().expect("posted once");
        assert_eq!(sub.kind(), AckKind::UtAck);
        assert_eq!(
            sub.body(),
            format!("read the diff carefully\n\nutACK {SHA_A}")
        );
    }

    #[test]
    fn moved_head_warns_and_aborts_when_not_confirmed() {
        let inspected =
            InspectedAck::checked(GitOid::parse(SHA_B).unwrap(), GitOid::parse(SHA_A).unwrap());
        let mut input = Cursor::new("n\n");
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let called = RefCell::new(false);

        let code = run_ack_inspected(
            &page(),
            &inspected,
            &mut input,
            &mut prompt,
            &mut out,
            |_| {
                *called.borrow_mut() = true;
                unreachable!("must not post when moved-head is declined")
            },
        );

        assert_eq!(code, ExitCode::FAILURE);
        assert!(!*called.borrow());
        let shown = String::from_utf8(prompt).unwrap();
        assert!(
            shown.contains("you reviewed one commit and would ACK another"),
            "{shown}"
        );
        assert_eq!(out, Vec::<u8>::new());
    }

    #[test]
    fn declines_post_when_final_confirmation_is_no() {
        let inspected = InspectedAck::unchecked(GitOid::parse(SHA_A).unwrap());
        let mut input = Cursor::new("a\n\nn\n");
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let called = RefCell::new(false);

        let code = run_ack_inspected(
            &page(),
            &inspected,
            &mut input,
            &mut prompt,
            &mut out,
            |_| {
                *called.borrow_mut() = true;
                unreachable!("must not post without final confirmation")
            },
        );

        assert_eq!(code, ExitCode::FAILURE);
        assert!(!*called.borrow());
        assert_eq!(out, Vec::<u8>::new());
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }
    }

    #[test]
    fn accepts_max_size_note_with_crlf_and_rejects_oversized_stdin_line() {
        let inspected = InspectedAck::unchecked(GitOid::parse(SHA_A).unwrap());
        let max_note = "x".repeat(NOTE_BYTES_MAX);
        let mut exact_input = Cursor::new(format!("a\n{max_note}\r\ny\n"));
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let review_url = "https://github.com/owner/repo/pull/42#pullrequestreview-101";
        let posted = RefCell::new(None);
        let code = run_ack_inspected(
            &page(),
            &inspected,
            &mut exact_input,
            &mut prompt,
            &mut out,
            |sub| {
                *posted.borrow_mut() = Some(sub.body());
                Ok(ReviewLink::parse_for_pull(review_url, sub.page()).unwrap())
            },
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(
            posted.into_inner().as_deref(),
            Some(format!("{max_note}\n\nACK {SHA_A}").as_str())
        );

        let huge = format!("a\n{}", "x".repeat(INPUT_LINE_BYTES_MAX.get() + 64));
        let mut input = Cursor::new(huge);
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let code = run_ack_inspected(
            &page(),
            &inspected,
            &mut input,
            &mut prompt,
            &mut out,
            |_| unreachable!("must not post on oversized input line"),
        );
        assert_eq!(code, ExitCode::FAILURE);
        let shown = String::from_utf8(prompt).unwrap();
        assert!(shown.contains("exceeds"), "{shown}");
    }

    #[test]
    fn aborts_before_posting_when_prompt_write_fails() {
        let inspected = InspectedAck::unchecked(GitOid::parse(SHA_A).unwrap());
        let mut input = Cursor::new("a\n\ny\n");
        let mut prompt = FailingWriter;
        let mut out = Vec::new();
        let code = run_ack_inspected(
            &page(),
            &inspected,
            &mut input,
            &mut prompt,
            &mut out,
            |_| unreachable!("must not post when prompt could not be written"),
        );
        assert_eq!(code, ExitCode::FAILURE);
        assert_eq!(out, Vec::<u8>::new());
    }

    #[test]
    fn returns_failure_when_stdout_write_fails() {
        let inspected = InspectedAck::unchecked(GitOid::parse(SHA_A).unwrap());
        let mut input = Cursor::new("a\n\ny\n");
        let mut prompt = Vec::new();
        let mut out = FailingWriter;
        let review_url = "https://github.com/owner/repo/pull/42#pullrequestreview-101";
        let code = run_ack_inspected(
            &page(),
            &inspected,
            &mut input,
            &mut prompt,
            &mut out,
            |sub| Ok(ReviewLink::parse_for_pull(review_url, sub.page()).unwrap()),
        );
        assert_eq!(code, ExitCode::FAILURE);
        let shown = String::from_utf8(prompt).unwrap();
        assert!(shown.contains("stdout does not write"), "{shown}");
    }

    #[test]
    fn read_bounded_line_handles_eof_exact_limit_overflow_and_invalid_utf8() {
        let max_bytes = NonZeroUsize::new(8).unwrap();

        let mut eof = Cursor::new(b"".as_slice());
        assert_eq!(read_bounded_line(&mut eof, max_bytes), Ok(None));

        let mut sequential = Cursor::new(b"1234567\nabcdefgh".as_slice());
        assert_eq!(
            read_bounded_line(&mut sequential, max_bytes),
            Ok(Some("1234567\n".to_owned()))
        );
        assert_eq!(
            read_bounded_line(&mut sequential, max_bytes),
            Ok(Some("abcdefgh".to_owned()))
        );
        assert_eq!(read_bounded_line(&mut sequential, max_bytes), Ok(None));

        let mut overflow = Cursor::new(b"123456789\n".as_slice());
        let overflow_err = read_bounded_line(&mut overflow, max_bytes).unwrap_err();
        assert_eq!(overflow_err, "input line exceeds 8 bytes");

        let mut oversized_bad_utf8 = Cursor::new([0xffu8; 9].as_slice());
        let oversized_err = read_bounded_line(&mut oversized_bad_utf8, max_bytes).unwrap_err();
        assert_eq!(oversized_err, "input line exceeds 8 bytes");

        let mut bad_utf8 = Cursor::new([0xffu8, b'\n'].as_slice());
        let utf8_err = read_bounded_line(&mut bad_utf8, max_bytes).unwrap_err();
        assert!(utf8_err.contains("not valid UTF-8"), "{utf8_err}");

        let mut max_bound = Cursor::new(b"ok\n".as_slice());
        assert_eq!(
            read_bounded_line(&mut max_bound, NonZeroUsize::MAX),
            Ok(Some("ok\n".to_owned()))
        );
    }
}
