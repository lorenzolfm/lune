use std::io::{self, BufRead, Read as _, Write};
use std::path::Path;
use std::process::ExitCode;

use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_protocol::github::PullPage;
use luned::review_post::{
    self, InspectedReviewPost, PostOutcome, Unposted, parse_pull_link, short_sha,
};

use crate::agreed;

const INPUT_LINE_BYTES_MAX: u64 = 1024;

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
    let cwd = agreed::directory(None).ok();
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

    if let Err(why) = write_summary(prompt, inspected, &target) {
        let _ = writeln!(prompt, "lune: {why}");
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
            if let Err(why) =
                write_head_moved_warning(prompt, &inspected.page, &reviewed_head, &live_head)
            {
                let _ = writeln!(prompt, "lune: {why}");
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
            if let Some(warning) = posted.save_warning {
                let _ = writeln!(prompt, "lune: warning: {warning}");
            }
            if let Err(error) = writeln!(out, "{}", posted.review_url.url()) {
                let _ = writeln!(prompt, "lune: stdout does not write: {error}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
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
    let read = input
        .take(INPUT_LINE_BYTES_MAX + 1)
        .read_until(b'\n', &mut bytes)
        .map_err(|error| format!("stdin does not read: {error}"))?;
    if read == 0 {
        return Ok(None);
    }
    if read as u64 > INPUT_LINE_BYTES_MAX {
        return Err(format!("input line exceeds {INPUT_LINE_BYTES_MAX} bytes"));
    }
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
