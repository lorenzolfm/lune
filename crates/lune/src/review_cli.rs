use std::io::{self, BufRead, Write};
use std::process::ExitCode;

use lune_domain::projects::Dir;
use luned::ack::{
    self, AckKind, AckNote, InspectedAck, PostedAck, Submission, Unposted, format_body,
    parse_pull_link, short_sha,
};

use crate::agreed;

const PROMPT_ATTEMPTS_MAX: usize = 8;

const _: () = assert!(PROMPT_ATTEMPTS_MAX > 0);

pub fn run(link: &str, ack: bool) -> ExitCode {
    if !ack {
        eprintln!("lune: `lune review` currently requires `--ack <PR link>`");
        return ExitCode::FAILURE;
    }
    let cwd = agreed::directory(None).ok();
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut err = io::stderr().lock();
    let mut out = io::stdout().lock();
    run_ack_with(link, cwd.as_ref(), &mut input, &mut err, &mut out)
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
        Err(why) => {
            let _ = writeln!(prompt, "lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let inspected = match ack::inspect_for_cli(&page, cwd) {
        Ok(inspected) => inspected,
        Err(why) => {
            let _ = writeln!(prompt, "lune: {why}");
            return ExitCode::FAILURE;
        }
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
    let target = format!("{}{}", inspected.page.repository(), inspected.page.number());
    if let Some(local) = inspected.head_moved() {
        let _ = writeln!(
            prompt,
            "warning: worktree is on {} ({local}), but {target} on GitHub is on {} ({})",
            short_sha(local),
            short_sha(&inspected.head),
            inspected.head,
        );
        let _ = writeln!(prompt, "you reviewed one commit and would ACK another.");
        match ask_yes_no(prompt, input, "Continue anyway? [y/N] ") {
            Ok(true) => {}
            Ok(false) => {
                let _ = writeln!(prompt, "cancelled; nothing posted");
                return ExitCode::FAILURE;
            }
            Err(why) => {
                let _ = writeln!(prompt, "lune: {why}");
                return ExitCode::FAILURE;
            }
        }
    }

    let kind = match ask_kind(
        prompt,
        input,
        &format!(
            "ACK or utACK for {target} at {}? [a=ACK / u=utACK / q=cancel] (a): ",
            short_sha(&inspected.head)
        ),
    ) {
        Ok(Some(kind)) => kind,
        Ok(None) => {
            let _ = writeln!(prompt, "cancelled; nothing posted");
            return ExitCode::FAILURE;
        }
        Err(why) => {
            let _ = writeln!(prompt, "lune: {why}");
            return ExitCode::FAILURE;
        }
    };

    let note = match ask_note(prompt, input) {
        Ok(note) => note,
        Err(why) => {
            let _ = writeln!(prompt, "lune: {why}");
            return ExitCode::FAILURE;
        }
    };

    let body = format_body(kind, &inspected.head, note.as_ref());
    let _ = writeln!(prompt, "Will post COMMENT review on {target}:");
    for line in body.lines() {
        let _ = writeln!(prompt, "  {line}");
    }
    match ask_yes_no(prompt, input, "Post COMMENT review? [y/N] ") {
        Ok(true) => {}
        Ok(false) => {
            let _ = writeln!(prompt, "cancelled; nothing posted");
            return ExitCode::FAILURE;
        }
        Err(why) => {
            let _ = writeln!(prompt, "lune: {why}");
            return ExitCode::FAILURE;
        }
    }

    let submission = Submission::new(inspected.page.clone(), inspected.head.clone(), kind, note);
    match post(&submission) {
        Ok(posted) => {
            let _ = writeln!(out, "{}", posted.review_url.url());
            ExitCode::SUCCESS
        }
        Err(Unposted::Refused(why)) => {
            let _ = writeln!(prompt, "lune: {why}");
            ExitCode::FAILURE
        }
        Err(Unposted::InDoubt(why)) => {
            let _ = writeln!(prompt, "lune: review may have been posted: {why}");
            ExitCode::FAILURE
        }
    }
}

fn read_line(input: &mut impl BufRead) -> Result<Option<String>, String> {
    let mut line = String::new();
    let read = input
        .read_line(&mut line)
        .map_err(|error| format!("stdin does not read: {error}"))?;
    if read == 0 {
        return Ok(None);
    }
    Ok(Some(line))
}

fn ask_yes_no(
    prompt: &mut impl Write,
    input: &mut impl BufRead,
    question: &str,
) -> Result<bool, String> {
    let _ = write!(prompt, "{question}");
    let _ = prompt.flush();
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
) -> Result<Option<AckKind>, String> {
    for _ in 0..PROMPT_ATTEMPTS_MAX {
        let _ = write!(prompt, "{question}");
        let _ = prompt.flush();
        let Some(answer) = read_line(input)? else {
            return Ok(None);
        };
        let trimmed = answer.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("a")
            || trimmed.eq_ignore_ascii_case("ack")
        {
            return Ok(Some(AckKind::Ack));
        }
        if trimmed.eq_ignore_ascii_case("u") || trimmed.eq_ignore_ascii_case("utack") {
            return Ok(Some(AckKind::UtAck));
        }
        if trimmed.eq_ignore_ascii_case("q")
            || trimmed.eq_ignore_ascii_case("quit")
            || trimmed.eq_ignore_ascii_case("n")
            || trimmed.eq_ignore_ascii_case("no")
            || trimmed.eq_ignore_ascii_case("cancel")
        {
            return Ok(None);
        }
        let _ = writeln!(prompt, "enter `a` for ACK, `u` for utACK, or `q` to cancel");
    }
    Err("too many invalid answers".to_owned())
}

fn ask_note(prompt: &mut impl Write, input: &mut impl BufRead) -> Result<Option<AckNote>, String> {
    let _ = write!(prompt, "Optional note (leave blank for none): ");
    let _ = prompt.flush();
    let Some(answer) = read_line(input)? else {
        return Ok(None);
    };
    AckNote::parse(&answer)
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
}
