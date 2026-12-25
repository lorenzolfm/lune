use std::io::{self, BufRead, Read as _, Write};
use std::path::Path;
use std::process::ExitCode;

use lune_domain::flows::GitOid;
use lune_domain::projects::Dir;
use lune_domain::reviews::ReportDigest;
use lune_protocol::github::GitHubPullPage;
use luned::review_post::{
    self, InspectedReviewPost, PostHeadPolicy, PostOutcome, ReadyToPost, Unposted, parse_pull_link,
    short_sha,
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
    if let Err(why) = luned::log::start(luned::log::Process::Lune) {
        eprintln!(
            "lune: review --post keeps no log: {}",
            sanitize_terminal(&why)
        );
    }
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
    let mut posted_watch = None;
    let code = run_with_posted(
        &state_dir,
        link,
        cwd.as_ref(),
        &mut input,
        &mut err,
        &mut out,
        &mut posted_watch,
    );
    if let Some((page, head)) = posted_watch {
        let pull_page = page.clone().into_pull_page();
        let matching_dir = cwd
            .as_ref()
            .filter(|dir| {
                luned::ack::cwd_matches_repo(dir, &pull_page)
                    .ok()
                    .unwrap_or(false)
            })
            .cloned();
        if !notify_daemon_watch(&page, &head, matching_dir.as_ref())
            && let Err(why) =
                luned::review_watch::record_user_posted_at(&state_dir, page, head, matching_dir)
        {
            let _ = writeln!(err, "warning: could not record watched PR: {why}");
        }
    }
    code
}

fn notify_daemon_watch(page: &GitHubPullPage, head: &GitOid, dir: Option<&Dir>) -> bool {
    luned::folder::find()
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
        .is_some_and(|mut daemon| daemon.watch_review(page, head, dir).is_ok())
}

fn run_with_posted(
    state_dir: &Path,
    link: &str,
    cwd: Option<&Dir>,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    out: &mut impl Write,
    posted_watch: &mut Option<(GitHubPullPage, GitOid)>,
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
            let _ = writeln!(prompt, "lune: {}", sanitize_terminal(&why));
            return ExitCode::FAILURE;
        }
    };
    run_inspected(
        &inspected,
        input,
        prompt,
        out,
        |reviewed_head, head_policy, digest| {
            let outcome =
                review_post::post_at(state_dir, &page, cwd, reviewed_head, head_policy, digest)?;
            if let PostOutcome::Posted(ref posted) = outcome {
                *posted_watch = Some((posted.page().clone(), posted.reviewed_head().clone()));
            }
            Ok(outcome)
        },
    )
}

fn run_inspected(
    inspected: &InspectedReviewPost,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    out: &mut impl Write,
    mut post: impl FnMut(&GitOid, PostHeadPolicy, &ReportDigest) -> Result<PostOutcome, Unposted>,
) -> ExitCode {
    let ready = match inspected {
        InspectedReviewPost::NothingToPost {
            page,
            counts,
            already_posted_replies,
            ..
        } => {
            let target = format!("{}{}", page.repository(), page.number());
            let total_already = counts
                .already_posted
                .saturating_add(*already_posted_replies);
            let note = if total_already > 0 {
                format!("all {total_already} comment/reply item(s) on {target} are already posted")
            } else if counts.skipped > 0 {
                format!(
                    "no unposted comment findings to post for {target} ({} skipped)",
                    counts.skipped
                )
            } else {
                format!("no unposted comment findings or replies to post for {target}")
            };
            if writeln!(prompt, "{note}").is_err() {
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        InspectedReviewPost::Ready(ready) => ready,
    };

    let target = format!("{}{}", ready.page().repository(), ready.page().number());
    if write_summary(prompt, ready, &target).is_err() {
        return ExitCode::FAILURE;
    }

    let items_phrase = post_items_phrase(ready.candidates().len(), ready.replies().len());
    let question = if ready.head_moved() {
        format!(
            "Post {items_phrase} on {target} at reviewed commit {} anyway? [y/N] ",
            short_sha(ready.reviewed_head())
        )
    } else {
        format!("Post {items_phrase} on {target}? [y/N] ")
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

    let policy = ready.head().post_policy();
    let outcome = post(ready.reviewed_head(), policy, ready.digest());
    let outcome = match outcome {
        Ok(PostOutcome::HeadMoved(moved)) if policy == PostHeadPolicy::RequireCurrent => {
            if moved.reviewed() != ready.reviewed_head() {
                let _ = writeln!(
                    prompt,
                    "lune: review may have been posted: unexpected reviewed commit {}",
                    moved.reviewed()
                );
                return ExitCode::FAILURE;
            }
            if write_head_moved_warning(prompt, ready.page(), moved.reviewed(), moved.live())
                .is_err()
            {
                return ExitCode::FAILURE;
            }
            let retry_question = format!(
                "Post {items_phrase} on {target} at reviewed commit {} anyway? [y/N] ",
                short_sha(moved.reviewed())
            );
            match ask_yes_no(prompt, input, &retry_question) {
                Ok(true) => post(
                    moved.reviewed(),
                    PostHeadPolicy::AllowOutdated,
                    ready.digest(),
                ),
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
            assert_eq!(posted.page(), ready.page());
            let mut failed = false;
            if let Some(warning) = posted.save_warning()
                && writeln!(
                    prompt,
                    "lune: warning: {}",
                    sanitize_terminal(warning.as_str())
                )
                .is_err()
            {
                failed = true;
            }
            if let Err(error) = writeln!(out, "{}", posted.review_url().url()) {
                let _ = writeln!(prompt, "lune: stdout does not write: {error}");
                return ExitCode::FAILURE;
            }
            if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Ok(PostOutcome::HeadMoved(_)) => {
            let _ = writeln!(
                prompt,
                "lune: review could not be posted because pull request head moved"
            );
            ExitCode::FAILURE
        }
        Ok(PostOutcome::Changed) => {
            let _ = writeln!(
                prompt,
                "lune: {}",
                lune_protocol::copy::format(lune_protocol::copy::CatalogEntry::ReviewPost(
                    lune_protocol::copy::ReviewPostState::ReviewChangedCli,
                ))
                .render()
            );
            ExitCode::FAILURE
        }
        Err(Unposted::Refused(why)) => {
            let _ = writeln!(
                prompt,
                "lune: {} (every finding remains unposted)",
                sanitize_terminal(&why)
            );
            ExitCode::FAILURE
        }
        Err(Unposted::InDoubt(why)) => {
            let _ = writeln!(
                prompt,
                "lune: review may have been posted: {}",
                sanitize_terminal(&why)
            );
            ExitCode::FAILURE
        }
    }
}

fn sanitize_terminal(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn post_items_phrase(comments: usize, replies: usize) -> String {
    match (comments, replies) {
        (0, r) => format!("{r} {}", if r == 1 { "reply" } else { "replies" }),
        (c, 0) => format!("{c} {}", comment_noun(c)),
        (c, r) => format!(
            "{c} {} and {r} {}",
            comment_noun(c),
            if r == 1 { "reply" } else { "replies" }
        ),
    }
}

fn comment_noun(count: usize) -> &'static str {
    if count == 1 { "comment" } else { "comments" }
}

fn write_head_moved_warning(
    prompt: &mut impl Write,
    page: &GitHubPullPage,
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

fn write_summary(prompt: &mut impl Write, ready: &ReadyToPost, target: &str) -> Result<(), String> {
    if ready.head_moved() {
        write_head_moved_warning(
            prompt,
            ready.page(),
            ready.reviewed_head(),
            ready.live_head(),
        )?;
    }
    let items_phrase = post_items_phrase(ready.candidates().len(), ready.replies().len());
    let counts = ready.counts();
    let mut extras = Vec::new();
    let already = counts
        .already_posted
        .saturating_add(ready.already_posted_replies());
    if already > 0 {
        extras.push(format!("{already} already posted"));
    }
    if counts.skipped > 0 {
        extras.push(format!("{} skipped", counts.skipped));
    }
    let extra_note = if extras.is_empty() {
        String::new()
    } else {
        format!(" ({})", extras.join(", "))
    };
    writeln!(
        prompt,
        "Will post {items_phrase} on {target} at commit {}{extra_note}:",
        short_sha(ready.reviewed_head())
    )
    .map_err(|error| format!("output does not write: {error}"))?;
    let mut index = 0usize;
    for candidate in ready.candidates() {
        index += 1;
        let location = match candidate.start_line() {
            Some(start) => format!("{}:{start}-{}", candidate.path(), candidate.line()),
            None => format!("{}:{}", candidate.path(), candidate.line()),
        };
        writeln!(
            prompt,
            "  {index}. {location} [{}] — {}",
            candidate.side(),
            sanitize_terminal(candidate.summary().as_str())
        )
        .map_err(|error| format!("output does not write: {error}"))?;
    }
    for reply in ready.replies() {
        index += 1;
        let location = match (reply.path(), reply.line()) {
            (Some(path), Some(line)) => format!("{path}:{line}"),
            (Some(path), None) => path.to_string(),
            (None, _) => format!("comment #{}", reply.comment_id()),
        };
        writeln!(
            prompt,
            "  {index}. reply {location} — {}",
            sanitize_terminal(reply.body().as_str())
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

    use lune_domain::reviews::{
        CommentCounts, DiffSide, FindingBody, FindingId, FindingSummary, LineSpan, ReviewPath,
    };
    use luned::review_post::{
        HeadState, MovedHead, PostCandidate, PostCandidates, PostedCount, PostedReview, ReviewLink,
        SaveWarning,
    };

    use super::*;

    const SHA_A: &str = "0123456789abcdef0123456789abcdef01234567";
    const SHA_B: &str = "fedcba9876543210fedcba9876543210fedcba98";
    const DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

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
        let page = GitHubPullPage::parse("https://github.com/acme/widget/pull/42").unwrap();
        let candidates = PostCandidates::new(vec![PostCandidate::new(
            FindingId::parse("f1").unwrap(),
            ReviewPath::parse("src/lib.rs").unwrap(),
            LineSpan::Single(NonZeroU32::new(10).unwrap()),
            DiffSide::Right,
            FindingSummary::parse("check overflow").unwrap(),
            FindingBody::parse("checked_add?").unwrap(),
        )])
        .unwrap();
        InspectedReviewPost::Ready(
            ReadyToPost::new(
                page,
                HeadState::of(
                    GitOid::parse(reviewed).unwrap(),
                    GitOid::parse(live).unwrap(),
                ),
                ReportDigest::parse(DIGEST_A).unwrap(),
                candidates,
                CommentCounts {
                    already_posted: 0,
                    skipped: 0,
                },
            )
            .unwrap(),
        )
    }

    #[test]
    fn head_moved_race_prompts_again_and_retries_with_allow_outdated() {
        let inspected = sample_inspected(SHA_A, SHA_A);
        let page = inspected.page().clone();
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
            |head, policy, _| {
                calls.push((head.as_str().to_owned(), policy));
                if calls.len() == 1 {
                    Ok(PostOutcome::HeadMoved(
                        MovedHead::new(head.clone(), GitOid::parse(SHA_B).unwrap()).unwrap(),
                    ))
                } else {
                    Ok(PostOutcome::Posted(PostedReview::new(
                        page.clone(),
                        head.clone(),
                        ReviewLink::parse_for_pull(url, &page).unwrap(),
                        PostedCount::of(1).unwrap(),
                        None,
                    )))
                }
            },
        );

        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(
            calls,
            vec![
                (SHA_A.to_owned(), PostHeadPolicy::RequireCurrent),
                (SHA_A.to_owned(), PostHeadPolicy::AllowOutdated),
            ]
        );
        assert_eq!(String::from_utf8(out).unwrap().trim(), url);
        let prompt_text = String::from_utf8(prompt).unwrap();
        assert!(prompt_text.contains("head moved"), "{prompt_text}");
    }

    #[test]
    fn in_doubt_changed_and_unwritable_save_warning_return_failure() {
        let inspected = sample_inspected(SHA_A, SHA_A);
        let page = inspected.page().clone();
        let mut input = Cursor::new(b"y\n".as_slice());
        let mut prompt = Vec::new();
        let mut out = Vec::new();
        let code = run_inspected(&inspected, &mut input, &mut prompt, &mut out, |_, _, _| {
            Err(Unposted::InDoubt("timeout".to_owned()))
        });
        assert_eq!(code, ExitCode::FAILURE);
        let text = String::from_utf8(prompt).unwrap();
        assert!(text.contains("review may have been posted"), "{text}");

        let mut input_changed = Cursor::new(b"y\n".as_slice());
        let mut prompt_changed = Vec::new();
        let mut out_changed = Vec::new();
        let changed_code = run_inspected(
            &inspected,
            &mut input_changed,
            &mut prompt_changed,
            &mut out_changed,
            |_, _, _| Ok(PostOutcome::Changed),
        );
        assert_eq!(changed_code, ExitCode::FAILURE);
        let changed_text = String::from_utf8(prompt_changed).unwrap();
        assert!(
            changed_text.contains("Review findings changed"),
            "{changed_text}"
        );
        assert_eq!(
            lune_protocol::copy::has_banned_term(&changed_text),
            None,
            "{changed_text}"
        );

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
            |head, _, _| {
                Ok(PostOutcome::Posted(PostedReview::new(
                    page.clone(),
                    head.clone(),
                    ReviewLink::parse_for_pull(url, &page).unwrap(),
                    PostedCount::of(1).unwrap(),
                    Some(SaveWarning::parse("disk full").unwrap()),
                )))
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
            |head, _, _| {
                Ok(PostOutcome::Posted(PostedReview::new(
                    page.clone(),
                    head.clone(),
                    ReviewLink::parse_for_pull(url, &page).unwrap(),
                    PostedCount::of(1).unwrap(),
                    Some(SaveWarning::parse("disk full").unwrap()),
                )))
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

        let sanitized = sanitize_terminal("err\x1b[31mred\r\nnext");
        assert!(!sanitized.contains('\x1b'), "{sanitized:?}");
        assert!(!sanitized.contains('\r'), "{sanitized:?}");
        assert!(!sanitized.contains('\n'), "{sanitized:?}");
    }
}
