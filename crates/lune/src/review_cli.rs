use std::io::{self, BufRead, Read as _, Write};
use std::process::ExitCode;

use lune_domain::projects::Dir;
use luned::ack::{
    self, AckKind, AckNote, InspectedAck, NOTE_BYTES_MAX, PostedAck, Submission, Unposted,
    format_body, parse_pull_link, short_sha,
};

use crate::agreed;

const PROMPT_ATTEMPTS_MAX: usize = 8;

const INPUT_LINE_BYTES_MAX: usize = NOTE_BYTES_MAX + 2;

const _: () = assert!(PROMPT_ATTEMPTS_MAX > 0);
const _: () = assert!(INPUT_LINE_BYTES_MAX > NOTE_BYTES_MAX);

enum CliError {
    Message(String),
    PromptIo,
}

pub fn run(link: &str, ack: bool) -> ExitCode {
    if !ack {
        eprintln!("lune: `lune review` currently requires `--ack <PR link>`");
        return ExitCode::FAILURE;
    }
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
    run_ack_with(link, Some(&cwd), &mut input, &mut err, &mut out)
}

pub fn run_ack_with(
    link: &str,
    cwd: Option<&Dir>,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    out: &mut impl Write,
) -> ExitCode {
    let page = match parse_pull_link(link) {
        Ok(page) => page,
        Err(why) => return report_error(prompt, &why),
    };
    let inspected = match ack::inspect_for_cli(&page, cwd) {
        Ok(inspected) => inspected,
        Err(why) => return report_error(prompt, &why),
    };
    run_ack_inspected(&inspected, input, prompt, out, |submission| {
        submission.post()
    })
}

fn run_ack_inspected(
    inspected: &InspectedAck,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    out: &mut impl Write,
    post: impl FnOnce(&Submission) -> Result<PostedAck, Unposted>,
) -> ExitCode {
    match run_ack_inspected_checked(inspected, input, prompt, out, post) {
        Ok(code) => code,
        Err(CliError::Message(why)) => report_error(prompt, &why),
        Err(CliError::PromptIo) => ExitCode::FAILURE,
    }
}

fn run_ack_inspected_checked(
    inspected: &InspectedAck,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    out: &mut impl Write,
    post: impl FnOnce(&Submission) -> Result<PostedAck, Unposted>,
) -> Result<ExitCode, CliError> {
    let target = format!("{}{}", inspected.page.repository(), inspected.page.number());
    assert_ne!(target, "");
    if let Some(local) = inspected.head_moved() {
        assert_ne!(local, &inspected.head);
        write_prompt_line(
            prompt,
            &format!(
                "warning: worktree is on {} ({local}), but {target} on GitHub is on {} ({})",
                short_sha(local),
                short_sha(&inspected.head),
                inspected.head,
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
            short_sha(&inspected.head)
        ),
    )?
    else {
        write_prompt_line(prompt, "cancelled; nothing posted")?;
        return Ok(ExitCode::FAILURE);
    };

    let note = ask_note(prompt, input)?;

    let body = format_body(kind, &inspected.head, note.as_ref());
    assert_ne!(body, "");
    write_prompt_line(prompt, &format!("Will post COMMENT review on {target}:"))?;
    for line in body.lines() {
        write_prompt_line(prompt, &format!("  {line}"))?;
    }
    if !ask_yes_no(prompt, input, "Post COMMENT review? [y/N] ")? {
        write_prompt_line(prompt, "cancelled; nothing posted")?;
        return Ok(ExitCode::FAILURE);
    }

    let submission = Submission::new(inspected.page.clone(), inspected.head.clone(), kind, note);
    assert_eq!(submission.body(), body);
    match post(&submission) {
        Ok(posted) => {
            assert_eq!(posted.page, inspected.page);
            assert_eq!(posted.head, inspected.head);
            assert_eq!(posted.kind, kind);
            writeln!(out, "{}", posted.review_url.url())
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

fn read_line(input: &mut impl BufRead) -> Result<Option<String>, CliError> {
    let mut line = String::new();
    let limit = u64::try_from(INPUT_LINE_BYTES_MAX + 1).expect("input line bound fits in u64");
    let read = input
        .by_ref()
        .take(limit)
        .read_line(&mut line)
        .map_err(|error| CliError::Message(format!("stdin does not read: {error}")))?;
    if read == 0 {
        return Ok(None);
    }
    if line.len() > INPUT_LINE_BYTES_MAX {
        return Err(CliError::Message(format!(
            "input line exceeds {INPUT_LINE_BYTES_MAX} bytes"
        )));
    }
    assert!(line.len() <= INPUT_LINE_BYTES_MAX);
    Ok(Some(line))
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
    AckNote::parse(&answer).map_err(CliError::Message)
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
        let inspected = InspectedAck {
            page: page(),
            head: GitOid::parse(SHA_A).unwrap(),
            local_head: Some(GitOid::parse(SHA_A).unwrap()),
        };
        let mut input = Cursor::new("u\nread the diff carefully\ny\n");
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let posted_submission = RefCell::new(None);
        let review_url = "https://github.com/owner/repo/pull/42#pullrequestreview-101";

        let code = run_ack_inspected(&inspected, &mut input, &mut prompt, &mut out, |sub| {
            *posted_submission.borrow_mut() = Some(sub.clone());
            Ok(PostedAck {
                page: sub.page().clone(),
                kind: sub.kind(),
                head: sub.head().clone(),
                review_url: ReviewLink::parse(review_url).unwrap(),
            })
        });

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
        let inspected = InspectedAck {
            page: page(),
            head: GitOid::parse(SHA_B).unwrap(),
            local_head: Some(GitOid::parse(SHA_A).unwrap()),
        };
        let mut input = Cursor::new("n\n");
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let called = RefCell::new(false);

        let code = run_ack_inspected(&inspected, &mut input, &mut prompt, &mut out, |_| {
            *called.borrow_mut() = true;
            unreachable!("must not post when moved-head is declined")
        });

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
        let inspected = InspectedAck {
            page: page(),
            head: GitOid::parse(SHA_A).unwrap(),
            local_head: None,
        };
        let mut input = Cursor::new("a\n\nn\n");
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let called = RefCell::new(false);

        let code = run_ack_inspected(&inspected, &mut input, &mut prompt, &mut out, |_| {
            *called.borrow_mut() = true;
            unreachable!("must not post without final confirmation")
        });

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
    fn rejects_oversized_stdin_line_without_unbounded_read() {
        let inspected = InspectedAck {
            page: page(),
            head: GitOid::parse(SHA_A).unwrap(),
            local_head: None,
        };
        let huge = format!("a\n{}", "x".repeat(INPUT_LINE_BYTES_MAX + 64));
        let mut input = Cursor::new(huge);
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let code = run_ack_inspected(&inspected, &mut input, &mut prompt, &mut out, |_| {
            unreachable!("must not post on oversized input line")
        });
        assert_eq!(code, ExitCode::FAILURE);
        let shown = String::from_utf8(prompt).unwrap();
        assert!(shown.contains("exceeds"), "{shown}");
    }

    #[test]
    fn aborts_before_posting_when_prompt_write_fails() {
        let inspected = InspectedAck {
            page: page(),
            head: GitOid::parse(SHA_A).unwrap(),
            local_head: None,
        };
        let mut input = Cursor::new("a\n\ny\n");
        let mut prompt = FailingWriter;
        let mut out = Vec::new();
        let code = run_ack_inspected(&inspected, &mut input, &mut prompt, &mut out, |_| {
            unreachable!("must not post when prompt could not be written")
        });
        assert_eq!(code, ExitCode::FAILURE);
        assert_eq!(out, Vec::<u8>::new());
    }

    #[test]
    fn returns_failure_when_stdout_write_fails() {
        let inspected = InspectedAck {
            page: page(),
            head: GitOid::parse(SHA_A).unwrap(),
            local_head: None,
        };
        let mut input = Cursor::new("a\n\ny\n");
        let mut prompt = Vec::new();
        let mut out = FailingWriter;
        let review_url = "https://github.com/owner/repo/pull/42#pullrequestreview-101";
        let code = run_ack_inspected(&inspected, &mut input, &mut prompt, &mut out, |sub| {
            Ok(PostedAck {
                page: sub.page().clone(),
                kind: sub.kind(),
                head: sub.head().clone(),
                review_url: ReviewLink::parse(review_url).unwrap(),
            })
        });
        assert_eq!(code, ExitCode::FAILURE);
        let shown = String::from_utf8(prompt).unwrap();
        assert!(shown.contains("stdout does not write"), "{shown}");
    }
}
