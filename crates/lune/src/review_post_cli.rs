use std::io::{self, BufRead, Read as _, Write};
use std::path::Path;
use std::process::ExitCode;

use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_domain::reviews::FINDINGS_MAX;
use lune_protocol::github::PullPage;
use luned::review_post::{
    self, InspectedReviewPost, PostOutcome, Unposted, parse_pull_link, short_sha,
};

use crate::agreed;

const INPUT_LINE_BYTES_MAX: usize = 1024;

const PROMPT_ATTEMPTS_MAX: usize = 8;

const _: () = assert!(INPUT_LINE_BYTES_MAX > 0);
const _: () = assert!(PROMPT_ATTEMPTS_MAX > 0);

pub fn run(link: &str) -> ExitCode {
    let state_dir = match luned::state::folder() {
        Ok(dir) => dir,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let cwd = match agreed::directory(None) {
        Ok(dir) => Some(dir),
        Err(why) => {
            luned::log::say(&format!("lune review --post ignoring cwd: {why}"));
            None
        }
    };
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut err = io::stderr().lock();
    let mut out = io::stdout().lock();
    run_with(
        &state_dir,
        link,
        cwd.as_ref(),
        &mut input,
        &mut err,
        &mut out,
    )
}

pub fn run_with(
    state_dir: &Path,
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
    let inspected = match review_post::inspect_at(state_dir, &page, cwd) {
        Ok(inspected) => inspected,
        Err(why) => {
            let _ = writeln!(prompt, "lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    run_inspected(
        &inspected,
        input,
        prompt,
        out,
        |reviewed_head, allow_outdated| {
            review_post::post_at(state_dir, &page, cwd, reviewed_head, allow_outdated)
        },
    )
}

fn run_inspected(
    inspected: &InspectedReviewPost,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    out: &mut impl Write,
    mut post: impl FnMut(&GitOid, bool) -> Result<PostOutcome, Unposted>,
) -> ExitCode {
    let target = format!("{}{}", inspected.page.repository(), inspected.page.number());
    assert!(inspected.candidates.len() <= FINDINGS_MAX);
    if inspected.candidates.is_empty() {
        let note = if inspected.already_posted > 0 {
            format!(
                "all {} comment finding(s) on {target} are already posted",
                inspected.already_posted
            )
        } else if inspected.skipped > 0 {
            format!(
                "no unposted comment findings to post for {target} ({} skipped)",
                inspected.skipped
            )
        } else {
            format!("no unposted comment findings to post for {target}")
        };
        if writeln!(prompt, "{note}").is_err() {
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }

    if write_summary(prompt, inspected, &target).is_err() {
        return ExitCode::FAILURE;
    }

    let count = inspected.candidates.len();
    let noun = comment_noun(count);
    let question = if inspected.head_moved() {
        format!(
            "Post {count} {noun} on {target} at reviewed commit {} anyway? [y/N] ",
            short_sha(&inspected.reviewed_head)
        )
    } else {
        format!("Post {count} {noun} on {target}? [y/N] ")
    };

    match ask_yes_no(prompt, input, &question) {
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

    let allow_outdated = inspected.head_moved();
    let outcome = post(&inspected.reviewed_head, allow_outdated);
    let outcome = match outcome {
        Ok(PostOutcome::HeadMoved {
            reviewed_head,
            live_head,
        }) => {
            assert!(
                !allow_outdated,
                "post with allow_outdated must not return HeadMoved"
            );
            assert_eq!(reviewed_head, inspected.reviewed_head);
            assert_ne!(reviewed_head, live_head);
            if write_head_moved_warning(prompt, &inspected.page, &reviewed_head, &live_head)
                .is_err()
            {
                return ExitCode::FAILURE;
            }
            let retry_question = format!(
                "Post {count} {noun} on {target} at reviewed commit {} anyway? [y/N] ",
                short_sha(&reviewed_head)
            );
            match ask_yes_no(prompt, input, &retry_question) {
                Ok(true) => post(&reviewed_head, true),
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
        other => other,
    };

    match outcome {
        Ok(PostOutcome::Posted(posted)) => {
            assert_eq!(posted.page, inspected.page);
            assert!(posted.posted_count > 0);
            let mut failed = false;
            if let Some(warning) = posted.save_warning
                && writeln!(prompt, "lune: warning: {warning}").is_err()
            {
                failed = true;
            }
            if let Err(error) = writeln!(out, "{}", posted.review_url.url()) {
                let _ = writeln!(prompt, "lune: stdout does not write: {error}");
                return ExitCode::FAILURE;
            }
            if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Ok(PostOutcome::HeadMoved { .. }) => {
            let _ = writeln!(
                prompt,
                "lune: review could not be posted because pull request head moved"
            );
            ExitCode::FAILURE
        }
        Err(Unposted::Refused(why)) => {
            let _ = writeln!(prompt, "lune: {why} (every finding remains unposted)");
            ExitCode::FAILURE
        }
        Err(Unposted::InDoubt(why)) => {
            let _ = writeln!(prompt, "lune: review may have been posted: {why}");
            ExitCode::FAILURE
        }
    }
}

fn comment_noun(count: usize) -> &'static str {
    if count == 1 { "comment" } else { "comments" }
}

fn write_head_moved_warning(
    prompt: &mut impl Write,
    page: &PullPage,
    reviewed_head: &GitOid,
    live_head: &GitOid,
) -> Result<(), String> {
    let target = format!("{}{}", page.repository(), page.number());
    writeln!(prompt, "warning: {target} head moved since the review ran:")
        .and_then(|()| {
            writeln!(
                prompt,
                "  reviewed: {} ({reviewed_head})",
                short_sha(reviewed_head)
            )
        })
        .and_then(|()| writeln!(prompt, "  current:  {} ({live_head})", short_sha(live_head)))
        .and_then(|()| {
            writeln!(
                prompt,
                "GitHub will show comments posted on {} as outdated.",
                short_sha(reviewed_head)
            )
        })
        .map_err(|error| format!("output does not write: {error}"))
}

fn write_summary(
    prompt: &mut impl Write,
    inspected: &InspectedReviewPost,
    target: &str,
) -> Result<(), String> {
    if inspected.head_moved() {
        write_head_moved_warning(
            prompt,
            &inspected.page,
            &inspected.reviewed_head,
            &inspected.live_head,
        )?;
    }
    let count = inspected.candidates.len();
    assert!(count <= FINDINGS_MAX);
    let noun = comment_noun(count);
    let mut extras = Vec::new();
    if inspected.already_posted > 0 {
        extras.push(format!("{} already posted", inspected.already_posted));
    }
    if inspected.skipped > 0 {
        extras.push(format!("{} skipped", inspected.skipped));
    }
    let extra_note = if extras.is_empty() {
        String::new()
    } else {
        format!(" ({})", extras.join(", "))
    };
    writeln!(
        prompt,
        "Will post {count} {noun} on {target} at commit {}{extra_note}:",
        short_sha(&inspected.reviewed_head)
    )
    .map_err(|error| format!("output does not write: {error}"))?;
    for (index, candidate) in inspected.candidates.iter().enumerate() {
        let location = match candidate.start_line {
            Some(start) => format!("{}:{start}-{}", candidate.path, candidate.line),
            None => format!("{}:{}", candidate.path, candidate.line),
        };
        writeln!(
            prompt,
            "  {}. {location} [{}] — {}",
            index + 1,
            candidate.side,
            candidate.summary
        )
        .map_err(|error| format!("output does not write: {error}"))?;
    }
    Ok(())
}

fn read_line(input: &mut impl BufRead) -> Result<Option<String>, String> {
    let mut bytes = Vec::new();
    let limit = u64::try_from(INPUT_LINE_BYTES_MAX + 1).expect("usize fits u64");
    let read = input
        .take(limit)
        .read_until(b'\n', &mut bytes)
        .map_err(|error| format!("stdin does not read: {error}"))?;
    assert_eq!(read, bytes.len());
    if read == 0 {
        return Ok(None);
    }
    if bytes.len() > INPUT_LINE_BYTES_MAX {
        return Err(format!("input line exceeds {INPUT_LINE_BYTES_MAX} bytes"));
    }
    assert!(bytes.len() <= INPUT_LINE_BYTES_MAX);
    let line =
        String::from_utf8(bytes).map_err(|error| format!("stdin is not valid UTF-8: {error}"))?;
    Ok(Some(line))
}

fn ask_yes_no(
    prompt: &mut impl Write,
    input: &mut impl BufRead,
    question: &str,
) -> Result<bool, String> {
    for _ in 0..PROMPT_ATTEMPTS_MAX {
        prompt
            .write_all(question.as_bytes())
            .and_then(|()| prompt.flush())
            .map_err(|error| format!("output does not write: {error}"))?;
        let Some(line) = read_line(input)? else {
            return Ok(false);
        };
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(true),
            "" | "n" | "no" | "q" => return Ok(false),
            _ => {
                writeln!(prompt, "please answer y or n")
                    .map_err(|error| format!("output does not write: {error}"))?;
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::num::NonZeroU32;

    use lune_domain::reviews::{DiffSide, FindingId, ReviewPath};
    use luned::review_post::{PostCandidate, PostedReview, ReviewLink};

    use super::*;

    const SHA_A: &str = "0123456789abcdef0123456789abcdef01234567";
    const SHA_B: &str = "fedcba9876543210fedcba9876543210fedcba98";

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }
    }

    struct FailAfter {
        remaining: usize,
        buf: Vec<u8>,
    }

    impl Write for FailAfter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if self.remaining == 0 {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"));
            }
            self.remaining -= 1;
            self.buf.extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn sample_inspected(reviewed: &str, live: &str) -> InspectedReviewPost {
        let page = PullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        InspectedReviewPost {
            page,
            reviewed_head: GitOid::parse(reviewed).unwrap(),
            live_head: GitOid::parse(live).unwrap(),
            candidates: vec![PostCandidate {
                id: FindingId::parse("f1").unwrap(),
                path: ReviewPath::parse("src/lib.rs").unwrap(),
                line: NonZeroU32::new(10).unwrap(),
                start_line: None,
                side: DiffSide::Right,
                summary: "check overflow".to_owned(),
                body: "checked_add?".to_owned(),
            }],
            already_posted: 0,
            skipped: 0,
        }
    }

    #[test]
    fn head_moved_race_prompts_again_and_retries_with_allow_outdated() {
        let inspected = sample_inspected(SHA_A, SHA_A);
        let mut input = Cursor::new(b"y\ny\n".as_slice());
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let mut calls = Vec::new();
        let url = "https://github.com/acme/widget/pull/42#pullrequestreview-7";

        let code = run_inspected(
            &inspected,
            &mut input,
            &mut prompt,
            &mut out,
            |head, allow| {
                calls.push((head.as_str().to_owned(), allow));
                if calls.len() == 1 {
                    Ok(PostOutcome::HeadMoved {
                        reviewed_head: head.clone(),
                        live_head: GitOid::parse(SHA_B).unwrap(),
                    })
                } else {
                    Ok(PostOutcome::Posted(PostedReview {
                        page: inspected.page.clone(),
                        reviewed_head: head.clone(),
                        review_url: ReviewLink::parse(url, &inspected.page).unwrap(),
                        posted_count: 1,
                        save_warning: None,
                    }))
                }
            },
        );

        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(
            calls,
            vec![(SHA_A.to_owned(), false), (SHA_A.to_owned(), true)]
        );
        assert_eq!(String::from_utf8(out).unwrap().trim(), url);
        let prompt_text = String::from_utf8(prompt).unwrap();
        assert!(prompt_text.contains("head moved"), "{prompt_text}");
    }

    #[test]
    fn in_doubt_and_unwritable_save_warning_return_failure() {
        let inspected = sample_inspected(SHA_A, SHA_A);
        let mut input = Cursor::new(b"y\n".as_slice());
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let code = run_inspected(&inspected, &mut input, &mut prompt, &mut out, |_, _| {
            Err(Unposted::InDoubt("timeout".to_owned()))
        });
        assert_eq!(code, ExitCode::FAILURE);
        let text = String::from_utf8(prompt).unwrap();
        assert!(text.contains("review may have been posted"), "{text}");

        let mut input = Cursor::new(b"y\n".as_slice());
        let mut counting = FailAfter {
            remaining: usize::MAX,
            buf: Vec::new(),
        };
        let mut in_probe = Cursor::new(b"y\n".as_slice());
        let mut out_probe = Vec::new();
        let url = "https://github.com/acme/widget/pull/42#pullrequestreview-9";
        let ok_code = run_inspected(
            &inspected,
            &mut in_probe,
            &mut counting,
            &mut out_probe,
            |head, _| {
                Ok(PostOutcome::Posted(PostedReview {
                    page: inspected.page.clone(),
                    reviewed_head: head.clone(),
                    review_url: ReviewLink::parse(url, &inspected.page).unwrap(),
                    posted_count: 1,
                    save_warning: Some("disk full".to_owned()),
                }))
            },
        );
        assert_eq!(ok_code, ExitCode::SUCCESS);
        let total_writes = usize::MAX - counting.remaining;
        assert!(total_writes > 1);

        let mut fail_on_warning = FailAfter {
            remaining: total_writes - 1,
            buf: Vec::new(),
        };
        let mut out_fail = Vec::new();
        let fail_code = run_inspected(
            &inspected,
            &mut input,
            &mut fail_on_warning,
            &mut out_fail,
            |head, _| {
                Ok(PostOutcome::Posted(PostedReview {
                    page: inspected.page.clone(),
                    reviewed_head: head.clone(),
                    review_url: ReviewLink::parse(url, &inspected.page).unwrap(),
                    posted_count: 1,
                    save_warning: Some("disk full".to_owned()),
                }))
            },
        );
        assert_eq!(fail_code, ExitCode::FAILURE);
        assert_eq!(String::from_utf8(out_fail).unwrap().trim(), url);
    }

    #[test]
    fn read_line_and_ask_yes_no_enforce_bounds_and_errors() {
        let mut eof = Cursor::new(b"".as_slice());
        assert_eq!(read_line(&mut eof), Ok(None));

        let too_long = vec![b'a'; INPUT_LINE_BYTES_MAX + 1];
        let mut long_cursor = Cursor::new(too_long.as_slice());
        assert!(read_line(&mut long_cursor).is_err());

        let mut bad_utf8 = Cursor::new([0xffu8, b'\n'].as_slice());
        assert!(read_line(&mut bad_utf8).is_err());

        let mut invalid_answers = Cursor::new("maybe\n".repeat(PROMPT_ATTEMPTS_MAX + 2));
        let mut prompt = Vec::new();
        assert_eq!(
            ask_yes_no(&mut prompt, &mut invalid_answers, "Post? "),
            Ok(false)
        );

        let mut ok_input = Cursor::new(b"y\n".as_slice());
        assert!(ask_yes_no(&mut FailingWriter, &mut ok_input, "Post? ").is_err());
    }
}
