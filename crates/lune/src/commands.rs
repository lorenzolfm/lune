use std::error::Error;
use std::future::Future;
use std::io::{self, Read as _, Write as _};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use clap::{ArgGroup, Args, Subcommand};
use lune_domain::mux::TerminalKey;
use lune_protocol::agent_status::AgentStatus;
use lune_protocol::github::PullPage;
use lune_protocol::level::{Levels, Speaks};
use lune_protocol::unread::Unread;
use lune_protocol::watch::{HostVersion, WatchedAfter};
use luned::api::projects::Held;
use luned::api::remote::Reached;
use luned::api::say::Does;
use luned::api::{Agent, InfoResponse, ListAgentsResponse, Say, SayRequest, Utterance};
use luned::folder::SOCKET;
pub use luned::log::causes;
use luned::sayings::BYTES_MAX;
use luned::{Destination, LocalWatch, PeerPid, Shared, release};
use prost::Message as _;

use crate::agreed::{self, Agreed};
use crate::automations_cli;
use crate::bridge;
use crate::daemon::{self, Unreached};
use crate::devices_cli;
use crate::doctor;
use crate::flow;
use crate::forward_cli;
use crate::handoff;
use crate::journal_cli;
use crate::machines::{self, Added, Forgotten};
use crate::mcp_cli;
use crate::orchestrate;
use crate::prune;
use crate::rebase;
use crate::resume;
use crate::review_cli;
use crate::review_post_cli;
use crate::run_cli;
use crate::search_cli;
use crate::source_control_cli;
use crate::start;
use crate::term_cli;
use crate::terminate;

#[derive(Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "clap derives one bool per CLI flag"
)]
pub struct StartArgs {
    #[arg(
        value_name = "WHAT",
        help = "A folder, a branch, an issue as `#<number>` or by its GitHub or Linear link, \
                or the link of a pull request on GitHub, with or without its `https://`. A \
                folder of the name goes before a branch of it"
    )]
    what: String,
    #[arg(
        long,
        help = "Start a worktree flow on the opened worktree without taking focus (unattended \
                by default). Pass `--hold` or `--land-after` to hold before the land stage \
                instead of starting a separate flow without land, and `--start-after` to \
                wait for another flow before the first step"
    )]
    ship: bool,
    #[arg(
        long,
        value_name = "NAME",
        requires = "ship",
        help = "Flow name from config.toml to start with `--ship`"
    )]
    flow: Option<String>,
    #[arg(
        long,
        requires = "ship",
        help = "Run the started flow in interactive mode instead of unattended"
    )]
    interactive: bool,
    #[arg(
        long,
        value_enum,
        help = "Choose the harness for this ship flow or issue agent. Applies to this run only"
    )]
    harness: Option<start::StartHarness>,
    #[arg(
        long,
        value_name = "LEVEL",
        help = "Override reasoning effort for this ship run or interactive agent"
    )]
    effort: Option<lune_domain::agent::Effort>,
    #[arg(
        long,
        value_name = "MODEL",
        help = "Override model for this interactive agent"
    )]
    model: Option<lune_domain::agent::ModelName>,
    #[arg(
        long,
        value_enum,
        value_name = "MODE",
        help = "Override permission mode for this interactive agent"
    )]
    permission_mode: Option<start::StartPermissionMode>,
    #[arg(
        long,
        value_name = "SKILLS",
        requires = "ship",
        help = "Comma-separated review skills for `--ship` (replaces the review stage's \
                skills for this run only; pass an empty string to skip review)"
    )]
    skills: Option<String>,
    #[arg(
        long,
        value_name = "WHY",
        num_args = 0..=1,
        default_missing_value = "",
        requires = "ship",
        conflicts_with = "land_after",
        help = "Stop before the land stage as `held` (with an optional reason) until \
                `lune flow advance`"
    )]
    hold: Option<String>,
    #[arg(
        long,
        value_name = "TARGET",
        requires = "ship",
        conflicts_with = "hold",
        help = "Stop before the land stage until `<PR URL>`, `#N`, or `<worktree dir>` \
                merges or lands; pauses if it closes unmerged or aborts"
    )]
    land_after: Option<String>,
    #[arg(
        long,
        value_name = "TARGET",
        requires = "ship",
        help = "Wait to start, taking no slot, until `<PR URL>`, `#N`, or `<worktree dir>` \
                merges or lands, then bring a branch with no commits of its own up to its \
                base; pauses if the target closes unmerged or aborts"
    )]
    start_after: Option<String>,
    #[arg(
        long,
        requires_all = ["ship", "harness"],
        help = "With `--ship --harness`, allow moving to another harness from `[harnesses].order` \
                when this harness runs out of quota"
    )]
    fallback: bool,
    #[arg(
        long,
        requires = "ship",
        help = "Put the flow before every other flow in the order instead of last"
    )]
    first: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshAction {
    Add(Destination),
    List,
    Remove(Destination),
}

#[derive(Args)]
#[command(group(
    ArgGroup::new("ssh_action")
        .required(true)
        .multiple(false)
        .args(["destination", "list", "remove"])
))]
struct SshArgs {
    #[arg(
        help = "What ssh takes for a destination: a Tailscale name, a `Host` of your ssh \
                config, or `me@vps`"
    )]
    destination: Option<Destination>,
    #[arg(long, help = "List saved ssh destinations from lune's hosts file")]
    list: bool,
    #[arg(
        long,
        value_name = "DESTINATION",
        help = "Remove a saved ssh destination from lune's hosts file"
    )]
    remove: Option<Destination>,
}

impl clap::Args for SshAction {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        SshArgs::augment_args(cmd)
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        SshArgs::augment_args_for_update(cmd)
    }
}

impl clap::FromArgMatches for SshAction {
    fn from_arg_matches(matches: &clap::ArgMatches) -> Result<Self, clap::Error> {
        SshArgs::from_arg_matches(matches).and_then(Self::try_from)
    }

    fn update_from_arg_matches(&mut self, matches: &clap::ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl TryFrom<SshArgs> for SshAction {
    type Error = clap::Error;

    fn try_from(args: SshArgs) -> Result<Self, Self::Error> {
        match (args.destination, args.list, args.remove) {
            (Some(destination), false, None) => Ok(Self::Add(destination)),
            (None, true, None) => Ok(Self::List),
            (None, false, Some(destination)) => Ok(Self::Remove(destination)),
            (None, false, None) => Err(clap::Error::raw(
                clap::error::ErrorKind::MissingRequiredArgument,
                "provide a destination, `--list`, or `--remove <DESTINATION>`",
            )),
            _ => Err(clap::Error::raw(
                clap::error::ErrorKind::ArgumentConflict,
                "destination, `--list`, and `--remove` cannot be combined",
            )),
        }
    }
}

#[derive(Subcommand)]
pub enum Command {
    #[command(
        about = "Say which luned, lune-mux and lune run, each one's build and protocol level, \
                 and whether luned is too old or too new for this lune. Where no luned runs, it \
                 says so and exits 5"
    )]
    Info,
    #[command(
        about = "Check external tools (git, gh, gh auth status, zoxide, eza, and agent harnesses) \
                 and report luned and lune-mux socket readiness without starting either daemon. \
                 Exits 1 only when git or a required socket fails"
    )]
    Doctor,
    #[command(
        about = "List the agents that run, and the terminal each is in. Where no luned runs, it \
                 says so and exits 5"
    )]
    Agents,
    #[command(
        about = "Restart luned onto the build installed on PATH, where it runs an older one. \
                 Terminals live in lune-mux, so they keep running; where the lune-mux that runs \
                 cannot work with the installed luned, it refuses without --mux. luned is \
                 started where none runs"
    )]
    Update {
        #[arg(
            long,
            help = "Restart lune-mux onto the build installed too, which restarts every \
                    terminal and resumes their agents"
        )]
        mux: bool,
    },
    #[command(
        about = "Wait for the host to change, and write it out as the protocol encodes it, for a \
                 program to read. luned is started where none runs, and again where one too old \
                 for this lune does. A luned this lune cannot talk with, and does not replace, \
                 is refused"
    )]
    Watch {
        #[arg(
            long,
            value_parser = version,
            help = "The host as last seen, `<pid>:<seq>` from its version, to wait for the next. \
                    Without it, the host is written out at once"
        )]
        after: Option<HostVersion>,
        #[arg(
            long,
            help = "Write a WatchResponse instead of a Host, so an unchanged timeout carries \
                    only its version"
        )]
        changes: bool,
    },
    #[command(
        about = "Show a moon in the menu bar or system tray with a count of what waits on you, \
                 and a menu of the sidebar's worktrees, those that need you on top, each with \
                 its views. A click takes the lune that is open to the worktree or view, or \
                 opens one. luned is started where none runs"
    )]
    Tray,
    #[command(
        hide = true,
        about = "Hand on what comes on stdin to luned's socket, and what comes on the socket to \
                 stdout, until either end hangs up, for a client on another host to ask it \
                 through ssh. luned is started where none runs, and again where one too old for \
                 this lune does, a luned it cannot talk with and does not replace is refused, \
                 and once \
                 it answers, `luned` and a newline go to stdout before anything it says"
    )]
    Bridge,
    #[command(
        about = "Have luned watch another machine through ssh, as the sidebar's `Space m a` does: \
                 add it to lune's hosts file, and say how the first ssh to it goes, where luned \
                 runs. luned's ssh asks you nothing, so a machine whose host key ssh has yet to \
                 know is reached once you have run `ssh` to it yourself. Pass `--list` to list \
                 saved hosts, or `--remove` to delete one from lune's hosts file"
    )]
    Ssh(SshAction),
    #[command(
        about = "Start a worktree, and say its folder. A folder opens a worktree there, in \
                 the project it is in, or in a project made of it, named after it. A branch has \
                 a worktree made of it, as `wt add` does, in the clone wt made that this runs \
                 in. An issue has a branch and a worktree made for it, as a pasted link has, and \
                 an agent started there on it. A pull request has a worktree made of it. Run in \
                 a terminal of lune's, it takes the lune on that terminal to the worktree \
                 unless `--ship` is passed"
    )]
    Start(StartArgs),
    #[command(
        about = "Review a pull request from its GitHub link: open its worktree synced to head, \
                 run the built-in review prompts (`correctness-review` and \
                 `state-invariants-review`, or `[review].skills` from config.toml / `--skills`) \
                 unattended, then triage their findings (using `[review].voice_skill` when \
                 configured) under lune's state directory (nothing is edited, committed, pushed, \
                 or posted to GitHub; run in a terminal of lune's, it takes the lune on that \
                 terminal to the worktree). With `--ack`, read its current head commit from \
                 GitHub, warn if this worktree is on another commit, and post a COMMENT review \
                 whose last line is `ACK <sha>` or `utACK <sha>` once confirmed. With `--post`, \
                 ask first and post the review's unposted `comment` findings as one GitHub \
                 COMMENT review"
    )]
    Review {
        #[arg(
            long,
            conflicts_with_all = ["harness", "post"],
            help = "Post an ACK (or utACK) COMMENT review with the pull request's current head commit"
        )]
        ack: bool,
        #[arg(
            value_name = "PR_LINK",
            value_parser = PullPage::of_link,
            help = "The link of a pull request on GitHub, with or without its `https://`"
        )]
        link: PullPage,
        #[arg(
            long,
            conflicts_with_all = ["harness", "ack"],
            help = "Post the review's unposted `comment` findings for this pull request as one \
                    GitHub review after confirming"
        )]
        post: bool,
        #[arg(
            long,
            value_enum,
            conflicts_with_all = ["ack", "post"],
            help = "Choose the harness for this review. Defaults to the harness picked last in \
                    lune's menu"
        )]
        harness: Option<crate::step::StepHarness>,
        #[arg(
            long,
            value_name = "SKILLS",
            conflicts_with_all = ["ack", "post"],
            help = "Comma-separated review skills to audit before triage (defaults to \
                    `[review].skills` from config.toml, or built-in \
                    correctness-review,state-invariants-review)"
        )]
        skills: Option<String>,
    },
    #[command(
        about = "Hand a task to an agent of another harness, in a view of its own, and say its \
                 answer. Run in a terminal of lune's, it opens the agent in a new background view \
                 of that terminal's worktree, types the brief there, waits for the agent's turn \
                 to end, and writes the last thing the agent said on stdout. Once it answers, the \
                 view closes by itself after a short grace unless `--keep` was passed, the user \
                 focused or typed in it, or the turn waits on the user (exit 6), failed or was \
                 stopped (exit 7), or went unanswered (exit 8). Use `--keep` when you plan to \
                 continue with `--to`, and `--close <terminal>` once you are done with it. Exits \
                 5 where no luned runs"
    )]
    Ask {
        #[arg(
            value_name = "WORDS",
            num_args = 0..=2,
            help = "Without `--to`: the harness to ask, `claude` or `codex`, and then the brief. \
                    With `--to`: the brief alone. Without a brief, it is read from stdin"
        )]
        words: Vec<String>,
        #[arg(
            long,
            value_name = "TERMINAL",
            conflicts_with = "close",
            help = "Ask the agent in this terminal again, instead of opening a view: the key an \
                    earlier ask named it by, as `12@1765000000`, which refuses a terminal made \
                    again since, or its number alone, as `lune agents` names it"
        )]
        to: Option<handoff::Named>,
        #[arg(
            long,
            conflicts_with_all = ["to", "close"],
            help = "Start Claude Code with its browser tools (`claude --chrome`)"
        )]
        chrome: bool,
        #[arg(
            long,
            requires = "to",
            conflicts_with = "close",
            help = "Type nothing: wait for the turn of the agent in `--to`'s terminal to end, \
                    and say its answer"
        )]
        wait: bool,
        #[arg(
            long,
            conflicts_with = "close",
            help = "Keep the ask view open after it answers so you can follow up with `--to` and \
                    close it later with `--close`"
        )]
        keep: bool,
        #[arg(
            long,
            value_name = "TERMINAL",
            conflicts_with_all = ["to", "chrome", "wait", "keep"],
            help = "Close an ask view opened by `lune ask` once you are done with it (leaves the \
                    view open if the user took it over)"
        )]
        close: Option<handoff::Named>,
        #[arg(
            long,
            value_name = "SECS",
            default_value_t = handoff::TIMEOUT_SECS_DEFAULT,
            value_parser = clap::value_parser!(u64)
                .range(handoff::TIMEOUT_SECS_MIN..=handoff::TIMEOUT_SECS_MAX),
            help = "How long to wait for the answer, in seconds. The agent works on past it"
        )]
        timeout_secs: u64,
    },
    #[command(
        about = "Start, inspect, or control worktree flows managed by luned. Without an action, \
                 shows the flow on this worktree (or lists all active flows). Exits 5 where no \
                 luned runs"
    )]
    Flow {
        #[arg(
            value_enum,
            help = "Action: status, list, start, advance, auto, pause, resume, retry, skip, \
                    takeover, dismiss, hold, move, limit, report, or abort"
        )]
        action: Option<flow::Action>,
        #[arg(
            value_name = "ARG",
            num_args = 0..,
            help = "For `lune flow limit`: `<SECS>`, `<DIR> <SECS>`, or `<DIR>` with \
                    `--timeout-secs`/`--idle-secs`. For `lune flow report`: `\"<WHY>\"`"
        )]
        positional: Vec<String>,
        #[arg(
            long,
            value_name = "DIR",
            help = "A directory inside the target worktree. Without one, this directory"
        )]
        dir: Option<PathBuf>,
        #[arg(
            long,
            value_name = "TEXT",
            help = "Initial implementation prompt for `lune flow start` (Step 0 before opening PR)"
        )]
        prompt: Option<String>,
        #[arg(
            long,
            value_name = "NAME",
            help = "Flow name from config.toml for `lune flow start` (defaults to `default`)"
        )]
        flow: Option<String>,
        #[arg(
            long,
            help = "Run `lune flow start` in interactive mode instead of unattended"
        )]
        interactive: bool,
        #[arg(
            long,
            value_enum,
            help = "Choose the harness for `lune flow start`. With `resume` or `retry`, switch \
                    a paused or failed flow to it and rerun its step there, keeping its stage, \
                    pull request and counters; a running flow switches at its next step"
        )]
        harness: Option<crate::step::StepHarness>,
        #[arg(
            long,
            help = "With `lune flow start --harness`, allow moving to another harness from \
                    `[harnesses].order` when this harness runs out of quota"
        )]
        fallback: bool,
        #[arg(
            long,
            value_name = "LEVEL",
            help = "Override reasoning effort for every stage of this ship run"
        )]
        effort: Option<lune_domain::flows::Effort>,
        #[arg(
            long,
            value_name = "SKILLS",
            help = "Comma-separated review skills for `lune flow start` (replaces the review \
                    stage's skills for this run only; pass an empty string to skip review)"
        )]
        skills: Option<String>,
        #[arg(
            long,
            value_name = "WHY",
            num_args = 0..=1,
            default_missing_value = "",
            conflicts_with = "land_after",
            help = "Hold before the land stage for `lune flow start` or `lune flow hold` (with an \
                    optional reason) until `lune flow advance`"
        )]
        hold: Option<String>,
        #[arg(
            long,
            value_name = "TARGET",
            conflicts_with = "hold",
            help = "Hold before the land stage for `lune flow start` or `lune flow hold` until \
                    `<PR URL>`, `#N`, or `<worktree dir>` merges or lands; pauses if it closes \
                    unmerged or aborts"
        )]
        land_after: Option<String>,
        #[arg(
            long,
            value_name = "TARGET",
            help = "With `lune flow start`, or `lune flow hold` on a flow that has not started, \
                    wait to start, taking no slot, until `<PR URL>`, `#N`, or `<worktree dir>` \
                    merges or lands; pauses if it closes unmerged or aborts"
        )]
        start_after: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["hold", "land_after", "start_after"],
            help = "With `lune flow hold`, clear the land hold and what the flow starts after"
        )]
        clear: bool,
        #[arg(
            long,
            conflicts_with_all = ["last", "before"],
            help = "With `lune flow start` or `lune flow move`, put the flow before every other \
                    flow in the order"
        )]
        first: bool,
        #[arg(
            long,
            conflicts_with = "before",
            help = "With `lune flow move`, put the flow after every other flow in the order"
        )]
        last: bool,
        #[arg(
            long,
            value_name = "DIR",
            help = "With `lune flow move`, put the flow just before the flow of this worktree"
        )]
        before: Option<String>,
        #[arg(
            long,
            value_name = "SECS",
            help = "Step wall-clock limit in seconds for `lune flow limit`"
        )]
        timeout_secs: Option<u64>,
        #[arg(
            long,
            value_name = "SECS",
            help = "Step idle limit in seconds for `lune flow limit`"
        )]
        idle_secs: Option<u64>,
        #[arg(
            long,
            value_name = "NAME",
            requires = "harness",
            help = "With `resume --harness` or `retry --harness`, switch every active flow of \
                    this project instead of the one on --dir"
        )]
        project: Option<String>,
        #[arg(
            long,
            value_enum,
            value_name = "HARNESS",
            requires = "harness",
            help = "With `resume --harness` or `retry --harness`, switch every active flow on \
                    this harness instead of the one on --dir"
        )]
        from: Option<crate::step::StepHarness>,
    },
    #[command(
        about = "Delete the worktrees of a repository whose pull requests are merged, with their \
                 branches, as the menu's `w m` does. Without `--yes`, say what would go, what \
                 stays and why, and the plan to tell `--yes`, and delete nothing. It asks gh of \
                 each worktree of the repository"
    )]
    Prune {
        #[arg(
            long,
            value_name = "DIR",
            help = "A directory of the repository. Without one, this one"
        )]
        repo: Option<PathBuf>,
        #[arg(
            long,
            value_name = "PLAN",
            value_parser = agreed::agreed,
            help = "Delete them, while what would go is still the plan said as `PLAN`"
        )]
        yes: Option<Agreed>,
    },
    #[command(
        about = "Rebase the branch of a worktree onto upstream, as the menu's `g r` does: onto \
                 the default branch of the repository's `upstream`, `github` or `origin` \
                 remote, fetched first, or else its own main or master. It pushes nothing. A \
                 rebase that stops on conflicts is left stopped, an agent is started on them in \
                 a view of the worktree, and it exits 4, as it does when it cannot tell how \
                 the rebase ended. Where it rebased nothing, it exits 1"
    )]
    Rebase {
        #[arg(
            value_name = "DIR",
            help = "A directory of the worktree. Without one, this one"
        )]
        dir: Option<PathBuf>,
    },
    #[command(
        about = "Stage optional paths and commit or amend changes in a worktree through luned, \
                 keeping git hooks enabled and refusing when a rebase, merge, cherry-pick, or \
                 revert is in progress"
    )]
    Commit {
        #[arg(
            short = 'm',
            long = "message",
            value_name = "MESSAGE",
            help = "The commit message"
        )]
        message: String,
        #[arg(long, help = "Amend the previous commit instead of creating a new one")]
        amend: bool,
        #[arg(
            short = 'a',
            long,
            conflicts_with = "paths",
            help = "Stage all modified and untracked files before committing"
        )]
        all: bool,
        #[arg(
            long = "dir",
            value_name = "DIR",
            help = "A directory of the worktree. Without one, this one"
        )]
        dir: Option<PathBuf>,
        #[arg(
            long = "on",
            value_name = "MACHINE",
            help = "Run the commit on this remote machine through luned's ssh bridge"
        )]
        on: Option<Destination>,
        #[arg(
            value_name = "PATH",
            help = "Specific file paths to stage before committing"
        )]
        paths: Vec<String>,
    },
    #[command(
        about = "Push the current worktree branch through luned with lease safety and stale-remote \
                 protection. Diverged local rewrites require explicit --force-with-lease"
    )]
    Push {
        #[arg(
            long = "force-with-lease",
            help = "Confirm a --force-with-lease push for a locally rewritten branch"
        )]
        force_with_lease: bool,
        #[arg(
            long = "dir",
            value_name = "DIR",
            help = "A directory of the worktree. Without one, this one"
        )]
        dir: Option<PathBuf>,
        #[arg(
            value_name = "DIR",
            conflicts_with = "dir",
            help = "A directory of the worktree. Without one, this one"
        )]
        positional_dir: Option<PathBuf>,
        #[arg(
            long = "on",
            value_name = "MACHINE",
            help = "Run the push on this remote machine through luned's ssh bridge"
        )]
        on: Option<Destination>,
    },
    #[command(
        alias = "create-pr",
        about = "Create a GitHub pull request for the current worktree branch through luned using \
                 gh pr create"
    )]
    Pr {
        #[arg(
            short = 't',
            long = "title",
            value_name = "TITLE",
            help = "The pull request title"
        )]
        title: String,
        #[arg(
            short = 'b',
            long = "body",
            default_value = "",
            value_name = "BODY",
            help = "The pull request body"
        )]
        body: String,
        #[arg(
            long = "base",
            value_name = "BRANCH",
            help = "The base branch to target on GitHub"
        )]
        base: Option<String>,
        #[arg(long, help = "Create the pull request as a draft")]
        draft: bool,
        #[arg(
            long = "dir",
            value_name = "DIR",
            help = "A directory of the worktree. Without one, this one"
        )]
        dir: Option<PathBuf>,
        #[arg(
            long = "on",
            value_name = "MACHINE",
            help = "Run pull request creation on this remote machine through luned's ssh bridge"
        )]
        on: Option<Destination>,
    },
    #[command(
        about = "Reset lune: end every lune, luned and lune-mux, on this machine and on \
                 each machine of lune's hosts file, and the shells and agents in lune-mux's \
                 terminals with them, and forget every project and worktree, so that the next \
                 `lune` starts with none. lune's hosts file, its logs and the rest of its \
                 state stay. A machine ssh does not reach is skipped, and keeps its own. Without \
                 `--yes`, say what would end on each machine, and the plan to tell `--yes`, and \
                 end nothing. Run in a terminal of lune's, it ends with lune"
    )]
    Terminate {
        #[arg(
            long,
            value_name = "PLAN",
            value_parser = agreed::agreed,
            conflicts_with_all = ["here", "ending"],
            help = "End it all, while what would end is still the plan said as `PLAN`"
        )]
        yes: Option<Agreed>,
        #[arg(
            long,
            hide = true,
            help = "On this machine alone, and for the lune that asks it through ssh: say \
                    what would end here, as a key and then in words, and end nothing"
        )]
        here: bool,
        #[arg(
            long,
            hide = true,
            value_name = "KEY",
            value_parser = terminate::key,
            requires = "here",
            help = "End it all here at once, while what would end here is still what `--here` \
                    said as `KEY`, and say what ended; refused in a terminal of lune's"
        )]
        ending: Option<terminate::Key>,
    },
    #[command(
        about = "Read text aloud on the machine you sit at, whichever machine this runs on: queue \
                 it, after what waits to be read, and return once luned has it, without waiting \
                 for it to be read. It fails at once where no luned runs, and exits 5"
    )]
    Say {
        #[arg(
            allow_hyphen_values = true,
            help = "What to read. Without it, what comes on stdin"
        )]
        text: Option<String>,
        #[arg(long, help = "Read it first, and cut off what is being read")]
        now: bool,
        #[arg(
            long,
            conflicts_with_all = ["text", "now"],
            help = "Stop what is being read, and let go of what waits"
        )]
        stop: bool,
    },
    #[command(
        args_conflicts_with_subcommands = true,
        about = "Say when the user last had a brief in lune's Talk view, its Claude Code \
                 session, whether it speaks its answers, and its folder, which lune keeps \
                 under its state directory"
    )]
    Talk {
        #[command(subcommand)]
        action: Option<crate::talk::Action>,
        #[arg(
            long,
            conflicts_with_all = ["open", "new"],
            help = "Keep now as the time of the last brief, and say it"
        )]
        briefed: bool,
        #[arg(
            long,
            conflicts_with = "new",
            help = "Open the Talk view, resuming its session, and take the lune on this \
                    terminal there. luned is started where none runs"
        )]
        open: bool,
        #[arg(
            long,
            help = "Open the Talk view on a fresh session, seeded with the last, and close the \
                    view of the last"
        )]
        new: bool,
        #[arg(
            long,
            conflicts_with_all = ["briefed", "open", "new"],
            help = "Read the first part of Talk's last answer aloud where Talk speaks its \
                    answers (Talk › Speak answers), with links and long ids left out, and say \
                    the rest is on screen. Claude Code's Stop hook in Talk's folder runs it, \
                    with the hook's JSON on stdin"
        )]
        answered: bool,
        #[arg(
            long,
            conflicts_with_all = ["briefed", "open", "new", "answered"],
            help = "Where Talk speaks its answers, print the hook JSON that tells Talk's agent \
                    to answer for listening; print nothing where it does not. Claude Code's \
                    UserPromptSubmit hook in Talk's folder runs it on every turn"
        )]
        asked: bool,
    },
    #[command(
        about = "Inspect program resume rules and per-terminal OSC 7577 resume records, or \
                 reload resume settings from config.toml. Without `--rules`, asks luned and \
                 exits 5 where none runs"
    )]
    Resume {
        #[arg(
            long,
            conflicts_with_all = ["reload", "terminal"],
            help = "Validate config.toml locally and print active and disabled resume rules"
        )]
        rules: bool,
        #[arg(
            long,
            conflicts_with_all = ["rules", "terminal"],
            help = "Reload resume trust rules from config.toml in the running luned"
        )]
        reload: bool,
        #[arg(
            long,
            value_name = "ID",
            conflicts_with_all = ["rules", "reload"],
            help = "Show resume records for a single terminal id"
        )]
        terminal: Option<NonZeroU32>,
    },
    #[command(
        about = "Forward remote TCP ports to this machine through luned's ssh bridge, list \
                 detected remote listening ports, or manage active forwards. Exits 5 where no \
                 luned runs"
    )]
    Forward {
        #[command(subcommand)]
        action: forward_cli::Action,
    },
    #[command(
        about = "Say what happened: the flows, pull requests, agents and reviews luned's \
                 journal holds, oldest first, from this machine and every other one reached. \
                 Exits 5 where no luned runs",
        args_conflicts_with_subcommands = true
    )]
    Journal {
        #[command(subcommand)]
        write: Option<journal_cli::Write>,
        #[arg(
            long,
            value_name = "WHEN",
            value_parser = journal_cli::since,
            help = "Only what happened since then: a span back from now, as 30m, 2h, 1d or \
                    1h30m, or a time, as 2026-12-13T01:00:00Z"
        )]
        since: Option<journal_cli::Since>,
        #[arg(
            long = "kind",
            value_name = "KIND",
            help = "Only events of this kind, as flow_paused or pr_merged; give it again for more"
        )]
        kinds: Vec<luned::journal::Kind>,
        #[arg(long, help = "One JSON object a line, for a program to read")]
        json: bool,
        #[arg(
            long,
            value_name = "MACHINE",
            help = "Only the journal of this machine of the hosts file"
        )]
        on: Option<Destination>,
    },
    #[command(
        about = "Ask the user for what only they can do, once per cause: luned keeps it open, \
                 journals it as needs_you, reads it aloud once, and shows it in the Dashboard's \
                 Needs you and the tray until `--done`. Without what, list the open ones on \
                 this machine and every other one reached. Exits 5 where no luned runs"
    )]
    Needs {
        #[arg(
            value_name = "WHAT",
            requires = "action",
            conflicts_with_all = ["done", "json", "on"],
            help = "What is needed, in one sentence, for the project of the folder this runs \
                    in (main elsewhere)"
        )]
        what: Option<String>,
        #[arg(
            long = "do",
            value_name = "ACTION",
            requires = "what",
            help = "The exact action that unblocks it, as `gh auth refresh -s workflow`"
        )]
        action: Option<String>,
        #[arg(
            long,
            value_name = "ID",
            conflicts_with = "json",
            help = "Clear the open need of this id, once it is done (with --on, the need of \
                    that machine)"
        )]
        done: Option<u32>,
        #[arg(long, help = "One JSON object a line, for a program to read")]
        json: bool,
        #[arg(
            long,
            value_name = "MACHINE",
            help = "Only the needs of this machine of the hosts file, or the one --done clears"
        )]
        on: Option<Destination>,
    },
    #[command(
        about = "Start, show, list, or stop project orchestrators and the main orchestrator. \
                 lune paces each orchestrator's passes on orchestrators.pass_secs (600s by \
                 default) and sooner when a flow of its project pauses, lands, finishes, or \
                 aborts, checks fail, a collaborator comments or reviews an open pull request, \
                 or a need is done, telling it what happened since its last pass. When a paced \
                 one's agent exits, luned restarts it in the same place with a growing delay \
                 up to a fixed maximum of tries, then notes it and opens a need; a stopped or \
                 closed one stays stopped"
    )]
    Orchestrate {
        #[arg(
            value_name = "PROJECT",
            conflicts_with_all = ["main", "list"],
            help = "Project name (or path) whose orchestrator to start, show, or stop"
        )]
        project: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["project", "list"],
            help = "Act on the main orchestrator, kept in its own folder under lune's state directory"
        )]
        main: bool,
        #[arg(
            long,
            conflicts_with_all = ["project", "main", "stop", "harness"],
            help = "List orchestrators, whether each one is paced, stopped or ended, and its \
                    last pass"
        )]
        list: bool,
        #[arg(
            long,
            conflicts_with_all = ["list", "harness"],
            help = "Stop pacing passes for this orchestrator and leave its view open"
        )]
        stop: bool,
        #[arg(
            long,
            value_enum,
            conflicts_with_all = ["list", "stop"],
            help = "Agent harness: claude, pi, agy, or codex. Without it, the one the \
                    orchestrator ran before, or claude"
        )]
        harness: Option<start::StartHarness>,
    },
    #[command(
        about = "Create, list, show, edit, pause, resume, trigger, inspect run history, and \
                 remove scheduled agent automations, locally or on a remote machine with `--on`"
    )]
    Automations {
        #[command(subcommand)]
        action: automations_cli::Action,
    },
    #[command(
        about = "List, open, split, close, rename, focus, send keys to, or read any terminal \
                 managed by luned, locally or on a remote machine with `--on`. Exits 5 where no \
                 luned runs"
    )]
    Term {
        #[command(subcommand)]
        action: term_cli::Action,
    },
    #[command(
        about = "List or run saved global, repository, and local quick commands via luned, \
                 locally or on a remote machine with `--on`. Exits 5 where no luned runs"
    )]
    Run(run_cli::RunArgs),
    #[command(
        about = "List, add, remove, toggle, or import centralized MCP servers in config.toml"
    )]
    Mcp {
        #[command(subcommand)]
        action: mcp_cli::Action,
    },
    #[command(
        about = "Search past agent session transcripts across Claude, Codex, Pi, and Antigravity \
                 (supports case-insensitive keywords and quoted exact phrases), locally or on a \
                 remote machine with `--on`. Exits 5 where no luned runs"
    )]
    Search {
        #[arg(
            value_name = "QUERY",
            help = "Search terms; wrap exact phrases in double quotes"
        )]
        query: String,
        #[arg(
            long,
            value_enum,
            default_value_t = search_cli::Scope::All,
            help = "Limit search to the worktree or the project of this folder, or to neither"
        )]
        scope: search_cli::Scope,
        #[arg(
            long,
            value_enum,
            help = "Filter sessions by harness (claude, pi, agy, or codex)"
        )]
        harness: Option<start::StartHarness>,
        #[arg(
            long,
            value_name = "N",
            default_value_t = 20,
            value_parser = clap::value_parser!(u32).range(1..=i64::from(luned::sessions::SESSIONS_LIMIT_MAX)),
            help = "Maximum number of matching sessions to return, at most 200"
        )]
        limit: u32,
        #[arg(long, help = "One JSON object a line, for a program to read")]
        json: bool,
        #[arg(
            long,
            value_name = "MACHINE",
            help = "Search sessions on this machine of the hosts file"
        )]
        on: Option<Destination>,
    },
    #[command(
        about = "Pair a phone over Tailscale with a one-time QR code or link, list paired \
                 devices, or revoke a device (starts luned automatically if needed)"
    )]
    Devices(devices_cli::DevicesArgs),
}

fn version(spelled: &str) -> Result<HostVersion, String> {
    spelled.parse()
}

pub fn run(command: &Command, folder: &Path) -> ExitCode {
    match command {
        Command::Info => ask(folder, daemon::info(folder), |said| info(said, folder)),
        Command::Doctor => doctor::run(folder),
        Command::Update { mux } => update(folder, *mux),
        Command::Agents => ask(folder, daemon::running(folder), agents),
        Command::Watch { after, changes } => {
            let current = async {
                let current = daemon::current(folder).await.map_err(Unreached::Failed)?;
                Ok(current.daemon)
            };
            let output = if *changes {
                WatchOutput::Changes
            } else {
                WatchOutput::Host
            };
            ask(folder, current, |daemon| watch(daemon, *after, output))
        }
        Command::Bridge => bridge::run(folder),
        Command::Devices(args) => devices_cli::run(args, folder),
        Command::Mcp { action } => mcp_cli::run(action, folder),
        Command::Tray => crate::tray::run(folder),
        Command::Ssh(action) => match action {
            SshAction::Add(destination) => ssh(destination, folder),
            SshAction::List => ssh_list(),
            SshAction::Remove(destination) => ssh_remove(destination),
        },
        Command::Prune { repo, yes } => prune::run(repo.as_deref(), *yes, folder),
        Command::Rebase { dir } => rebase::run(dir.as_deref(), folder),
        Command::Commit {
            dir,
            on,
            message,
            amend,
            all,
            paths,
        } => source_control_cli::commit(
            dir.as_deref(),
            on.as_ref(),
            message,
            *amend,
            *all,
            paths,
            folder,
        ),
        Command::Push {
            dir,
            positional_dir,
            on,
            force_with_lease,
        } => source_control_cli::push(
            dir.as_deref().or(positional_dir.as_deref()),
            on.as_ref(),
            *force_with_lease,
            folder,
        ),
        Command::Pr {
            dir,
            on,
            title,
            body,
            base,
            draft,
        } => source_control_cli::create_pr(
            dir.as_deref(),
            on.as_ref(),
            title,
            body,
            base.as_deref(),
            *draft,
            folder,
        ),
        Command::Say { text, now, stop } => say(text.as_deref(), *now, *stop, folder),
        Command::Talk {
            action: Some(action),
            ..
        } => action.run(folder),
        Command::Talk {
            action: None,
            briefed,
            open,
            new,
            answered,
            asked,
        } => {
            let said = match (*asked, *answered, *briefed, *open, *new) {
                (true, _, _, _, _) => crate::talk::Said::Asked,
                (false, true, _, _, _) => crate::talk::Said::Answered,
                (false, false, true, _, _) => crate::talk::Said::Briefed,
                (false, false, false, true, _) => {
                    crate::talk::Said::Opened(crate::talk::Asked::Open)
                }
                (false, false, false, false, true) => {
                    crate::talk::Said::Opened(crate::talk::Asked::Fresh)
                }
                (false, false, false, false, false) => crate::talk::Said::Last,
            };
            crate::talk::run(said, folder)
        }
        Command::Resume {
            rules,
            reload,
            terminal,
        } => {
            let action = if *rules {
                resume::Action::Rules
            } else if *reload {
                resume::Action::Reload
            } else {
                resume::Action::List {
                    terminal: *terminal,
                }
            };
            resume::run(action, folder)
        }
        Command::Terminate { yes, here, ending } => terminate::run(*yes, *here, *ending, folder),
        Command::Start(StartArgs {
            what,
            ship,
            flow,
            interactive,
            effort,
            model,
            permission_mode,
            harness,
            fallback,
            skills,
            hold,
            land_after,
            start_after,
            first,
        }) => {
            let terms = flow::TermFlags {
                hold: hold.as_deref(),
                land_after: land_after.as_deref(),
                start_after: start_after.as_deref(),
                first: *first,
            };
            let mode = if *ship {
                if model.is_some() || permission_mode.is_some() {
                    Err("--model and --permission-mode cannot be used with --ship".to_owned())
                } else {
                    let flow_mode = if *interactive {
                        lune_domain::flows::FlowMode::Interactive
                    } else {
                        lune_domain::flows::FlowMode::Unattended
                    };
                    start::Mode::ship_with_fallback(
                        flow.clone(),
                        flow_mode,
                        *harness,
                        *fallback,
                        skills.as_deref(),
                        *effort,
                        terms,
                    )
                }
            } else if flow.is_some()
                || *interactive
                || *fallback
                || skills.is_some()
                || terms.is_said()
            {
                Err(
                    "--flow, --interactive, --fallback, --skills, --hold, --land-after, \
                     --start-after and --first require --ship"
                        .to_owned(),
                )
            } else {
                let launch = lune_domain::agent::LaunchOptions {
                    model: model.clone(),
                    effort: *effort,
                    permission_mode: permission_mode.map(start::StartPermissionMode::into_mode),
                };
                Ok(start::Mode::open_with(*harness, launch))
            };
            match mode {
                Ok(mode) => start::run(what, &mode, folder),
                Err(why) => {
                    eprintln!("lune: {why}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Review {
            ack,
            link,
            post,
            harness,
            skills,
        } => {
            if *ack {
                review_cli::run(link)
            } else if *post {
                review_post_cli::run(link.url())
            } else {
                start::review(link.url(), *harness, skills.as_deref(), folder)
            }
        }
        Command::Ask {
            words,
            to,
            chrome,
            wait,
            keep,
            close,
            timeout_secs,
        } => handoff::run(
            &handoff::Args {
                words: words.clone(),
                to: *to,
                chrome: *chrome,
                wait: *wait,
                keep: *keep,
                close: *close,
                timeout_secs: *timeout_secs,
            },
            folder,
        ),
        Command::Flow {
            action,
            positional,
            dir,
            prompt,
            flow,
            interactive,
            effort,
            harness,
            fallback,
            skills,
            hold,
            land_after,
            start_after,
            clear,
            first,
            last,
            before,
            timeout_secs,
            idle_secs,
            project,
            from,
        } => flow::run(
            &flow::Args {
                action: *action,
                positional: positional.clone(),
                dir: dir.clone(),
                prompt: prompt.clone(),
                flow: flow.clone(),
                interactive: *interactive,
                effort: *effort,
                harness: *harness,
                fallback: *fallback,
                skills: skills.clone(),
                hold: hold.clone(),
                land_after: land_after.clone(),
                start_after: start_after.clone(),
                order: flow::OrderArgs {
                    first: *first,
                    last: *last,
                    before: before.clone(),
                },
                clear: *clear,
                timeout_secs: *timeout_secs,
                idle_secs: *idle_secs,
                project: project.clone(),
                from: *from,
            },
            folder,
        ),
        Command::Forward { action } => forward_cli::run(action, folder),
        Command::Automations { action } => automations_cli::run(action, folder),
        Command::Term { action } => term_cli::run(action, folder),
        Command::Run(args) => run_cli::run(args, folder),
        Command::Search {
            query,
            scope,
            harness,
            limit,
            json,
            on,
        } => search_cli::run(
            &search_cli::SearchArgs {
                query,
                scope: *scope,
                harness: *harness,
                limit: *limit,
                json: *json,
                on: on.as_ref(),
            },
            folder,
        ),
        Command::Journal {
            write: Some(journal_cli::Write::Note { text }),
            ..
        } => journal_cli::note(text, folder),
        Command::Journal {
            write: None,
            since,
            kinds,
            json,
            on,
        } => journal_cli::run(
            &journal_cli::Args {
                since: *since,
                kinds: kinds.clone(),
                json: *json,
                on: on.clone(),
            },
            folder,
        ),
        Command::Needs {
            what,
            action,
            done,
            json,
            on,
        } => {
            let asked = match (what, action, done) {
                (Some(what), Some(action), None) => journal_cli::Needs::Open {
                    what: what.clone(),
                    action: action.clone(),
                },
                (None, None, Some(id)) => journal_cli::Needs::Done {
                    id: *id,
                    on: on.clone(),
                },
                (None, None, None) => journal_cli::Needs::List {
                    json: *json,
                    on: on.clone(),
                },
                _ => unreachable!("clap keeps what, --do and --done apart"),
            };
            journal_cli::needs(&asked, folder)
        }
        Command::Orchestrate {
            project,
            main,
            list,
            stop,
            harness,
        } => match orchestrate::Action::parse(project.as_deref(), *main, *list, *stop, *harness) {
            Ok(action) => orchestrate::run(action, folder),
            Err(why) => {
                eprintln!("lune: orchestrate: {why}");
                ExitCode::FAILURE
            }
        },
    }
}

fn ask<C, R, F, Asked>(folder: &Path, reaching: R, asking: F) -> ExitCode
where
    R: Future<Output = Result<C, Unreached>>,
    F: FnOnce(C) -> Asked,
    Asked: Future<Output = Result<(), Box<dyn Error>>>,
{
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(reaching) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    if let Err(error) = tasks.block_on(asking(daemon)) {
        eprintln!(
            "lune: {}: {}",
            folder.join(SOCKET).display(),
            causes(&*error)
        );
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

pub fn say(text: Option<&str>, now: bool, stop: bool, folder: &Path) -> ExitCode {
    let does = if stop {
        Does::Stop(())
    } else {
        let text = match text.map_or_else(from_stdin, |text| Ok(text.to_owned())) {
            Ok(text) => text,
            Err(why) => {
                eprintln!("lune: {why}");
                return ExitCode::FAILURE;
            }
        };
        let utterance = Utterance { text };
        if now {
            Does::Now(utterance)
        } else {
            Does::InTurn(utterance)
        }
    };
    let say = Some(Say { does: Some(does) });
    ask(folder, daemon::running(folder), |daemon| async move {
        daemon.say(daemon::ASKING, SayRequest { say }).await?;
        Ok(())
    })
}

fn from_stdin() -> Result<String, String> {
    let limit = BYTES_MAX as u64 + 1;
    let mut read = Vec::new();
    let got = io::stdin().take(limit).read_to_end(&mut read);
    got.map_err(|error| format!("stdin does not read: {error}"))?;
    Ok(String::from_utf8_lossy(&read).into_owned())
}

fn ssh(destination: &Destination, folder: &Path) -> ExitCode {
    assert_ne!(destination.as_str(), "");
    assert!(!destination.as_str().starts_with('-'));
    let added = match machines::add(destination) {
        Ok(Added::Named) => {
            println!("{destination}: added to lune's hosts file");
            Added::Named
        }
        Ok(Added::Already) => {
            println!("{destination}: lune's hosts file names it already");
            Added::Already
        }
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(why) => {
            println!("{destination}: luned reaches it once it runs: {why}");
            return ExitCode::SUCCESS;
        }
    };
    match tasks.block_on(first_reach(daemon, destination)) {
        Ok(Some(Reached::Host(host))) => {
            match host.projects.and_then(|projects| projects.held) {
                Some(Held::Kept(kept)) => match kept.projects.len() {
                    1 => println!("{destination}: reached, 1 project"),
                    n => println!("{destination}: reached, {n} projects"),
                },
                Some(Held::Unkept(_)) | None => println!("{destination}: reached"),
            }
            ExitCode::SUCCESS
        }
        Ok(Some(Reached::Unreached(unreached))) => {
            eprintln!("lune: {destination}: unreached: {}", unreached.why);
            if let Some(said) = &unreached.ssh_said {
                eprintln!("lune: ssh said \"{said}\"");
            }
            if added == Added::Named {
                ssh_rollback(destination);
            }
            ExitCode::FAILURE
        }
        Ok(Some(Reached::Here(()))) => {
            eprintln!("lune: {destination}: {}", luned::THIS_MACHINE);
            if added == Added::Named {
                ssh_rollback(destination);
            }
            ExitCode::FAILURE
        }
        Ok(Some(Reached::Reaching(())) | None) => {
            println!("{destination}: luned reaches it still; the sidebar says how it went");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!(
                "lune: {}: {}",
                folder.join(SOCKET).display(),
                causes(&*error)
            );
            ExitCode::FAILURE
        }
    }
}

fn ssh_rollback(destination: &Destination) {
    assert_ne!(destination.as_str(), "");
    assert!(!destination.as_str().starts_with('-'));
    match machines::forget(destination) {
        Ok(Forgotten::Removed) => {
            eprintln!("lune: {destination}: removed from lune's hosts file (not saved)");
        }
        Ok(Forgotten::Absent) => {
            eprintln!("lune: {destination}: already removed from lune's hosts file (not saved)");
        }
        Err(why) => {
            eprintln!("lune: {destination}: could not remove from lune's hosts file: {why}");
        }
    }
}

const SSH_LIST_LINES_MAX: usize = 1024;

const _: () = assert!(SSH_LIST_LINES_MAX >= luned::HOSTS_MAX);

fn ssh_list() -> ExitCode {
    let parsed = match machines::parsed() {
        Ok(parsed) => parsed,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    if let Err(error) = write_ssh_list(&parsed, &mut stdout, &mut stderr) {
        eprintln!("lune: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn write_ssh_list(
    parsed: &luned::HostsParsed,
    stdout: &mut impl io::Write,
    stderr: &mut impl io::Write,
) -> io::Result<()> {
    let mut unread_written: usize = 0;
    for why in parsed.unread.iter().take(SSH_LIST_LINES_MAX) {
        writeln!(stderr, "lune: hosts file: {why}")?;
        unread_written += 1;
    }
    assert!(unread_written <= SSH_LIST_LINES_MAX);
    if let Some(omitted) = parsed.unread.len().checked_sub(SSH_LIST_LINES_MAX)
        && omitted > 0
    {
        writeln!(
            stderr,
            "lune: hosts file: {omitted} more unread lines omitted"
        )?;
    }
    if parsed.lines.is_empty() {
        writeln!(stdout, "no ssh hosts saved in lune's hosts file")?;
        return Ok(());
    }
    let mut lines_written: usize = 0;
    for line in parsed.lines.iter().take(SSH_LIST_LINES_MAX) {
        writeln!(stdout, "{}", line.destination())?;
        lines_written += 1;
    }
    assert!(lines_written > 0);
    assert!(lines_written <= SSH_LIST_LINES_MAX);
    if let Some(omitted) = parsed.lines.len().checked_sub(SSH_LIST_LINES_MAX)
        && omitted > 0
    {
        writeln!(
            stderr,
            "lune: hosts file: {omitted} more saved hosts omitted"
        )?;
    }
    Ok(())
}

fn ssh_remove(destination: &Destination) -> ExitCode {
    assert_ne!(destination.as_str(), "");
    assert!(!destination.as_str().starts_with('-'));
    match machines::forget(destination) {
        Ok(Forgotten::Removed) => {
            println!("{destination}: removed from lune's hosts file");
            ExitCode::SUCCESS
        }
        Ok(Forgotten::Absent) => {
            eprintln!("lune: {destination}: not in lune's hosts file");
            ExitCode::FAILURE
        }
        Err(why) => {
            eprintln!("lune: {why}");
            ExitCode::FAILURE
        }
    }
}

const FIRST_REACH_WATCHES_MAX: usize = 128;

const _: () = assert!(FIRST_REACH_WATCHES_MAX > 0);

async fn first_reach(
    daemon: Shared,
    destination: &Destination,
) -> Result<Option<Reached>, Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + luned::REACH + Duration::from_secs(5);
    let spelled = destination.to_string();
    assert!(!spelled.is_empty(), "a destination is not blank");
    let mut watching = daemon.watching(daemon::ASKING, LocalWatch::Client)?;
    for _ in 0..FIRST_REACH_WATCHES_MAX {
        let Ok(watched) = tokio::time::timeout_at(deadline, watching.next()).await else {
            return Ok(None);
        };
        let host = watched?.host;
        let named = host
            .remotes
            .into_iter()
            .find(|remote| remote.destination == spelled);
        match named.and_then(|remote| remote.reached) {
            None | Some(Reached::Reaching(())) => {}
            reached => return Ok(reached),
        }
    }
    Ok(None)
}

pub fn listed_agents(folder: &Path) -> Result<ListAgentsResponse, String> {
    luned::tasks::shared().block_on(async {
        let daemon = daemon::running(folder).await?;
        daemon
            .list_agents(daemon::ASKING)
            .await
            .map_err(|error| causes(&error))
    })
}

fn update(folder: &Path, mux: bool) -> ExitCode {
    match luned::tasks::shared().block_on(updated(folder, mux)) {
        Ok(said) => {
            for line in said {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("lune: {why}");
            ExitCode::FAILURE
        }
    }
}

async fn updated(folder: &Path, mux: bool) -> Result<Vec<String>, String> {
    assert!(
        !folder.as_os_str().is_empty(),
        "daemon folder path is not empty"
    );
    let installed =
        luned::builds::installed(luned::terminate::Program::Luned).ok_or_else(|| {
            "no luned on PATH says its build, so there is none to update to".to_owned()
        })?;
    if !mux {
        terminals_kept(folder, installed.build).await?;
    }
    updated_with(
        mux,
        || daemon::update_mux(folder),
        || daemon::update_luned(folder, &installed),
        || async {
            let current = daemon::current(folder).await?;
            if let Some(why) = daemon::not_installed(folder, installed.build).await {
                eprintln!("lune: {why}");
            }
            Ok(current)
        },
        |current| async move {
            let request = luned::api::UpdateMuxRequest::default();
            let response = current
                .daemon
                .update_mux(daemon::ASKING, request)
                .await
                .map_err(|error| causes(&error))?;
            crate::update::MuxUpdated::parse(&response)
        },
    )
    .await
}

async fn updated_with<C, FutMuxBefore, FutLuned, FutCurrent, FutMuxAfter>(
    mux: bool,
    update_mux_before: impl FnOnce() -> FutMuxBefore,
    update_luned: impl FnOnce() -> FutLuned,
    current_daemon: impl FnOnce() -> FutCurrent,
    update_mux_after: impl FnOnce(C) -> FutMuxAfter,
) -> Result<Vec<String>, String>
where
    FutMuxBefore: Future<Output = Result<daemon::PreUpdateMux, String>>,
    FutLuned: Future<Output = Result<String, String>>,
    FutCurrent: Future<Output = Result<C, String>>,
    FutMuxAfter: Future<Output = Result<crate::update::MuxUpdated, String>>,
{
    let stopped_before = if mux {
        match update_mux_before().await? {
            daemon::PreUpdateMux::Updated(updated) if updated.was_stopped() => Some(updated),
            daemon::PreUpdateMux::Updated(_)
            | daemon::PreUpdateMux::NotRunning
            | daemon::PreUpdateMux::Unimplemented => None,
        }
    } else {
        None
    };
    let expected_lines = if mux { 2 } else { 1 };
    let mut said = Vec::with_capacity(expected_lines);
    said.push(update_luned().await?);
    let current = current_daemon().await?;
    if mux {
        let updated = match stopped_before {
            Some(updated) => updated,
            None => update_mux_after(current).await?,
        };
        said.push(updated.said());
    }
    assert_eq!(said.len(), expected_lines);
    Ok(said)
}

async fn terminals_kept(folder: &Path, installed: release::Build) -> Result<(), String> {
    let info = match daemon::info(folder).await {
        Ok(info) => info,
        Err(Unreached::NoneRuns(_)) => return Ok(()),
        Err(Unreached::Failed(why)) => return Err(why),
    };
    let running = release::Build::of(&info.version, info.built);
    if running.is_some_and(|running| running >= installed) {
        return Ok(());
    }
    let spelled = release::spelled(&info.version, info.built);
    let Some(said) = daemon::builds(folder).await? else {
        return Err(format!(
            "luned {spelled} says not which lune-mux runs, so its update may restart every \
             terminal: pass --mux to restart lune-mux with it"
        ));
    };
    let builds = crate::update::Builds::of_api(&said, None);
    let mux = builds.of(crate::update::Program::Mux).build;
    match mux {
        Some(mux) if !release::talks(mux, installed) => Err(format!(
            "lune-mux {mux} works with no luned {installed}, so luned's update restarts every \
             terminal too: pass --mux to say so"
        )),
        Some(_) | None => Ok(()),
    }
}

async fn info(info: InfoResponse, folder: &Path) -> Result<(), Box<dyn Error>> {
    let started = info.started_at.and_then(|at| SystemTime::try_from(at).ok());
    let build = release::spelled(&info.version, info.built);
    let pid = PeerPid::new(info.pid);
    let pid_said = pid.map_or_default(|pid| format!(" (pid {pid})"));
    let speaks = Speaks::said(info.protocol, info.protocol_min);
    match started.and_then(|at| at.elapsed().ok()) {
        Some(up) => println!(
            "luned {build}{pid_said}, up {}, {speaks}",
            span(up.as_secs())
        ),
        None => println!("luned {build}{pid_said}, {speaks}"),
    }
    if let Some(mux) = &info.mux {
        let build = release::spelled(&mux.version, mux.built);
        let speaks = Speaks::said(mux.protocol, mux.protocol_min);
        println!("lune-mux {build} (pid {}), {speaks}", mux.pid);
    }
    println!("lune {}, {}", release::said(), Levels::OWN);
    if let release::Of::Incompatible(build) =
        release::of(&info.version, info.built, info.protocol, info.protocol_min)
    {
        eprintln!("lune: {}", luned::Incompatible::of(build, pid));
    }
    match daemon::builds(folder).await {
        Ok(Some(said)) => {
            for line in behind(&said, info.mux.is_none()) {
                println!("{line}");
            }
        }
        Ok(None) => {}
        Err(why) => eprintln!("lune: what runs behind is unread: {why}"),
    }
    if let Some(usage) = &info.graphql_usage {
        for line in graphql_usage_lines(usage) {
            println!("{line}");
        }
    }
    if let Some(line) = lune_domain::harnesses::format_api_harness_statuses(&info.harnesses) {
        println!("harnesses: {line}");
    }
    let quotas = tokio::task::spawn_blocking(|| {
        luned::github_quota::read_within(luned::github_quota::READ_SOON)
    });
    if let Ok(Ok(quotas)) = quotas.await {
        for line in quotas_low(&quotas) {
            println!("{line}");
        }
    }
    Ok(())
}

fn graphql_usage_lines(usage: &luned::api::GraphQlUsage) -> Vec<String> {
    let window = if usage.window_secs == 3600 {
        "last hour".to_owned()
    } else {
        format!("last {}", span(u64::from(usage.window_secs)))
    };
    let request_word = if usage.requests == 1 {
        "request"
    } else {
        "requests"
    };
    let point_word = if usage.points == 1 { "point" } else { "points" };
    let mut lines = vec![format!(
        "GitHub GraphQL ({window}): {} {request_word}, {} {point_word}",
        usage.requests, usage.points
    )];
    let width = usage
        .callers
        .iter()
        .map(|entry| entry.caller.len())
        .max()
        .unwrap_or(0);
    for entry in &usage.callers {
        let request_word = if entry.requests == 1 {
            "request"
        } else {
            "requests"
        };
        let point_word = if entry.points == 1 { "point" } else { "points" };
        lines.push(format!(
            "  {:<width$}  {} {request_word}, {} {point_word}",
            entry.caller, entry.requests, entry.points
        ));
    }
    assert_eq!(lines.len(), usage.callers.len() + 1);
    lines
}

fn quotas_low(quotas: &luned::github_quota::Quotas) -> Vec<String> {
    [("GraphQL", quotas.graphql), ("REST", quotas.core)]
        .into_iter()
        .filter(|(_, quota)| quota.is_low())
        .map(|(named, quota)| {
            format!(
                "GitHub {named} quota low: {} of {} left until {} UTC",
                quota.remaining,
                quota.limit,
                lune_domain::flows::utc_clock(quota.reset)
            )
        })
        .collect()
}

fn behind(said: &luned::api::BuildsResponse, mux_unsaid: bool) -> Vec<String> {
    use crate::update::{Builds, Program};

    let builds = Builds::of_api(said, None);
    let mut lines = Vec::new();
    let mux = builds.of(Program::Mux);
    if mux_unsaid && let Some(build) = mux.build {
        let pid = mux.pid.map_or_default(|pid| format!(" (pid {pid})"));
        lines.push(format!("lune-mux {build}{pid}"));
    }
    for program in builds.behind() {
        let running = builds.of(program);
        let (Some(build), Some(installed)) = (running.build, &running.installed) else {
            continue;
        };
        let does = match program {
            Program::Mux => "`lune update --mux` restarts it, and every terminal with it",
            Program::Luned
                if builds
                    .plan(program)
                    .is_some_and(|plan| plan.has(Program::Mux)) =>
            {
                "`lune update --mux` restarts it and lune-mux, and every terminal with it"
            }
            Program::Luned => "`lune update` restarts it, and terminals keep running",
            Program::Lune => "it starts again from Space u",
        };
        lines.push(format!(
            "{} {build} runs older than the {} installed: {does}",
            program.name(),
            installed.build
        ));
    }
    lines
}

async fn agents(daemon: Shared) -> Result<(), Box<dyn Error>> {
    let listed = daemon.list_agents(daemon::ASKING).await?;
    let seated = |agent: &Agent| {
        seat_of(agent).unwrap_or_else(|(seat, why)| {
            eprintln!("lune: luned lists an agent in {why}");
            seat
        })
    };
    let mut rows: Vec<(String, &Agent)> = listed
        .agents
        .iter()
        .map(|agent| (seated(agent), agent))
        .collect();
    rows.sort_by(|(a, _), (b, _)| a.cmp(b));
    let width = rows.iter().map(|(seat, _)| seat.len()).max().unwrap_or(0);
    for (seat, agent) in rows {
        println!("{}", line(&seat, width, agent));
    }
    if let Some(count) = listed.unread_count() {
        eprintln!("lune: {}", unread(count));
    }
    Ok(())
}

fn seat_of(agent: &Agent) -> Result<String, (String, String)> {
    match &agent.terminal {
        Some(key) => TerminalKey::of(key)
            .map(terminal_seat)
            .map_err(|why| (format!("terminal {} (unread)", key.id), why)),
        None => Ok("-".to_owned()),
    }
}

fn terminal_seat(key: TerminalKey) -> String {
    format!("terminal {}", key.id)
}

fn line(seat: &str, width: usize, agent: &Agent) -> String {
    let parsed = AgentStatus::of_api(agent);
    let status = match &parsed {
        AgentStatus::Working => "busy",
        AgentStatus::Idle => "idle",
        AgentStatus::Stopped => "stopped",
        AgentStatus::Done { .. } => "done",
        AgentStatus::Blocked { .. } => "waiting",
        AgentStatus::Error { .. } => "error",
        AgentStatus::Shell => "shell",
        AgentStatus::Other(word) => word.as_str(),
        AgentStatus::Unreported => "?",
    };
    let label = agent
        .name
        .as_ref()
        .map_or(agent.cwd.as_str(), |name| name.text.as_str());
    format!("{seat:<width$}  {status:<7}  {:>7}  {label}", agent.pid)
}

pub fn unread(unread: Unread) -> String {
    format!("{unread}, and its log says which")
}

#[derive(Clone, Copy)]
enum WatchOutput {
    Host,
    Changes,
}

async fn watch(
    daemon: Shared,
    after: Option<HostVersion>,
    output: WatchOutput,
) -> Result<(), Box<dyn Error>> {
    let encoded = match output {
        WatchOutput::Host => {
            let host = match after {
                None => daemon.snapshot(daemon::ASKING, LocalWatch::Client).await?,
                Some(seen) => match daemon
                    .watching(daemon::ASKING, LocalWatch::Client)?
                    .once_changes(seen)
                    .await?
                {
                    WatchedAfter::Host(host) => host,
                    WatchedAfter::Unchanged => {
                        daemon.snapshot(daemon::ASKING, LocalWatch::Client).await?
                    }
                },
            };
            host.into_host().encode_to_vec()
        }
        WatchOutput::Changes => {
            let response = match after {
                None => daemon
                    .snapshot(daemon::ASKING, LocalWatch::Client)
                    .await?
                    .into_response(),
                Some(seen) => daemon
                    .watching(daemon::ASKING, LocalWatch::Client)?
                    .once_changes(seen)
                    .await?
                    .into_response(seen),
            };
            response.encode_to_vec()
        }
    };
    assert!(
        !encoded.is_empty(),
        "a validated watch response encodes non-empty"
    );
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&encoded)?;
    stdout.flush()?;
    Ok(())
}

fn span(secs: u64) -> String {
    let (hours, minutes, seconds) = (secs / 3600, secs / 60 % 60, secs % 60);
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m {seconds}s"),
        _ => format!("{hours}h {minutes}m"),
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Command, Destination, SSH_LIST_LINES_MAX, SshAction, SshArgs, write_ssh_list};

    #[derive(Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: Command,
    }

    #[test]
    fn parses_commit_push_and_pr_subcommands() {
        let parsed = TestCli::try_parse_from([
            "lune",
            "commit",
            "-m",
            "feat: add source control",
            "--all",
            "--amend",
            "--on",
            "devbox",
        ])
        .unwrap();
        match parsed.command {
            Command::Commit {
                message,
                amend,
                all,
                on,
                ..
            } => {
                assert_eq!(message, "feat: add source control");
                assert!(amend);
                assert!(all);
                assert_eq!(on.as_ref().map(Destination::as_str), Some("devbox"));
            }
            _ => panic!("expected Commit subcommand"),
        }

        assert!(TestCli::try_parse_from(["lune", "commit", "-m", "x", "--all", "a.txt"]).is_err());

        let parsed =
            TestCli::try_parse_from(["lune", "push", "--force-with-lease", "--on", "devbox"])
                .unwrap();
        match parsed.command {
            Command::Push {
                force_with_lease,
                dir,
                positional_dir,
                on,
            } => {
                assert!(force_with_lease);
                assert_eq!(dir, None);
                assert_eq!(positional_dir, None);
                assert_eq!(on.as_ref().map(Destination::as_str), Some("devbox"));
            }
            _ => panic!("expected Push subcommand"),
        }

        let parsed =
            TestCli::try_parse_from(["lune", "push", "--dir", "/repo", "--on", "devbox"]).unwrap();
        match parsed.command {
            Command::Push {
                force_with_lease,
                dir,
                positional_dir,
                on,
            } => {
                assert!(!force_with_lease);
                assert_eq!(dir.as_deref(), Some(std::path::Path::new("/repo")));
                assert_eq!(positional_dir, None);
                assert_eq!(on.as_ref().map(Destination::as_str), Some("devbox"));
            }
            _ => panic!("expected Push subcommand"),
        }

        let parsed = TestCli::try_parse_from(["lune", "push", "--on", "devbox", "/repo"]).unwrap();
        match parsed.command {
            Command::Push {
                force_with_lease,
                dir,
                positional_dir,
                on,
            } => {
                assert!(!force_with_lease);
                assert_eq!(dir, None);
                assert_eq!(
                    positional_dir.as_deref(),
                    Some(std::path::Path::new("/repo"))
                );
                assert_eq!(on.as_ref().map(Destination::as_str), Some("devbox"));
            }
            _ => panic!("expected Push subcommand"),
        }

        assert!(TestCli::try_parse_from(["lune", "push", "--dir", "/repo", "/other"]).is_err());

        let parsed = TestCli::try_parse_from([
            "lune",
            "create-pr",
            "--title",
            "Add RPCs",
            "--body",
            "Details",
            "--base",
            "main",
            "--draft",
        ])
        .unwrap();
        match parsed.command {
            Command::Pr {
                title,
                body,
                base,
                draft,
                ..
            } => {
                assert_eq!(title, "Add RPCs");
                assert_eq!(body, "Details");
                assert_eq!(base.as_deref(), Some("main"));
                assert!(draft);
            }
            _ => panic!("expected Pr subcommand"),
        }
    }

    #[test]
    fn graphql_usage_lines_formats_last_hour_by_caller() {
        let usage = luned::api::GraphQlUsage {
            window_secs: 3600,
            requests: 42,
            points: 46,
            callers: vec![
                luned::api::GraphQlCallerUsage {
                    caller: "flows::poll_pr".to_owned(),
                    requests: 20,
                    points: 20,
                },
                luned::api::GraphQlCallerUsage {
                    caller: "github::follow_batch".to_owned(),
                    requests: 10,
                    points: 14,
                },
                luned::api::GraphQlCallerUsage {
                    caller: "review_watch::fetch_pull_activity".to_owned(),
                    requests: 1,
                    points: 1,
                },
            ],
        };
        assert_eq!(
            super::graphql_usage_lines(&usage),
            vec![
                "GitHub GraphQL (last hour): 42 requests, 46 points",
                "  flows::poll_pr                     20 requests, 20 points",
                "  github::follow_batch               10 requests, 14 points",
                "  review_watch::fetch_pull_activity  1 request, 1 point",
            ]
        );
    }

    #[test]
    fn parses_ssh_destination_list_and_remove_flags() {
        for host in ["devbox", "ls", "rm", "list", "remove", "me@vps"] {
            let parsed = TestCli::try_parse_from(["lune", "ssh", host]).unwrap();
            match parsed.command {
                Command::Ssh(SshAction::Add(destination)) => {
                    assert_eq!(destination.as_str(), host);
                }
                _ => panic!("expected Ssh(Add) subcommand"),
            }
        }

        let parsed = TestCli::try_parse_from(["lune", "ssh", "--list"]).unwrap();
        assert!(matches!(parsed.command, Command::Ssh(SshAction::List)));

        let parsed = TestCli::try_parse_from(["lune", "ssh", "--remove", "devbox"]).unwrap();
        match parsed.command {
            Command::Ssh(SshAction::Remove(destination)) => {
                assert_eq!(destination.as_str(), "devbox");
            }
            _ => panic!("expected Ssh(Remove) subcommand"),
        }

        for invalid in [
            &["lune", "ssh"][..],
            &["lune", "ssh", "devbox", "--list"],
            &["lune", "ssh", "devbox", "--remove", "other"],
            &["lune", "ssh", "--list", "--remove", "devbox"],
            &["lune", "ssh", "--remove"],
        ] {
            assert!(
                TestCli::try_parse_from(invalid).is_err(),
                "expected {invalid:?} to be rejected"
            );
        }

        let devbox: Destination = "devbox".parse().unwrap();
        for invalid in [
            SshArgs {
                destination: None,
                list: false,
                remove: None,
            },
            SshArgs {
                destination: Some(devbox.clone()),
                list: true,
                remove: None,
            },
            SshArgs {
                destination: Some(devbox.clone()),
                list: false,
                remove: Some(devbox.clone()),
            },
            SshArgs {
                destination: None,
                list: true,
                remove: Some(devbox.clone()),
            },
            SshArgs {
                destination: Some(devbox.clone()),
                list: true,
                remove: Some(devbox),
            },
        ] {
            assert!(SshAction::try_from(invalid).is_err());
        }
    }

    #[test]
    fn write_ssh_list_bounds_saved_hosts_and_unread_lines() {
        let lines = (0..=SSH_LIST_LINES_MAX)
            .map(|index| format!("host-{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let unread = (0..=SSH_LIST_LINES_MAX)
            .map(|index| format!("-bad-{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = luned::hosts_parsed(&format!("{lines}\n{unread}\n"));
        assert_eq!(parsed.lines.len(), SSH_LIST_LINES_MAX + 1);
        assert_eq!(parsed.unread.len(), SSH_LIST_LINES_MAX + 1);

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        write_ssh_list(&parsed, &mut stdout, &mut stderr).unwrap();

        let stdout = String::from_utf8(stdout).unwrap();
        let stderr = String::from_utf8(stderr).unwrap();
        assert_eq!(stdout.lines().count(), SSH_LIST_LINES_MAX);
        assert!(stderr.contains("lune: hosts file: 1 more unread lines omitted"));
        assert!(stderr.contains("lune: hosts file: 1 more saved hosts omitted"));
    }

    #[test]
    fn cli_combined_update_updates_mux_before_stopping_luned_and_captures_snapshots() {
        use std::cell::RefCell;

        use crate::daemon::PreUpdateMux;
        use crate::update::MuxUpdated;

        struct MockDaemon {
            events: Vec<&'static str>,
            live_terminals: Vec<&'static str>,
            snapshots: Vec<&'static str>,
            mux_running: Option<&'static str>,
        }

        let state = RefCell::new(MockDaemon {
            events: Vec::new(),
            live_terminals: vec!["agent-claude", "agent-codex"],
            snapshots: Vec::new(),
            mux_running: Some("0.3.0+1"),
        });

        let tasks = luned::tasks::shared();
        let said = tasks
            .block_on(super::updated_with(
                true,
                || async {
                    let mut state = state.borrow_mut();
                    state.events.push("update_mux(old)");
                    state.snapshots = state.live_terminals.clone();
                    let from = state.mux_running.take().map(str::to_owned);
                    Ok(PreUpdateMux::Updated(MuxUpdated::Stopped {
                        from,
                        to: "0.3.0+2".to_owned(),
                    }))
                },
                || async {
                    let mut state = state.borrow_mut();
                    state.events.push("stop_luned");
                    state.live_terminals.clear();
                    Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
                },
                || async {
                    let mut state = state.borrow_mut();
                    state.events.push("start_luned");
                    state.mux_running = None;
                    Ok(())
                },
                |()| async { unreachable!("must not run fallback when old luned stopped mux") },
            ))
            .unwrap();

        let state = state.into_inner();
        assert_eq!(
            state.events,
            vec!["update_mux(old)", "stop_luned", "start_luned"]
        );
        assert_eq!(state.snapshots, vec!["agent-claude", "agent-codex"]);
        assert_eq!(said.len(), 2);
        assert_eq!(said[0], "luned 0.3.0+1 → 0.3.0+2");
        assert!(said[1].contains("0.3.0+1 → 0.3.0+2"), "{}", said[1]);
        assert!(
            said[1].contains("Terminal service updated"),
            "expected Stopped summary, got: {}",
            said[1]
        );
    }

    #[test]
    fn cli_combined_update_falls_back_after_restart_when_old_luned_absent_unimplemented_or_kept() {
        use std::cell::RefCell;

        use crate::daemon::PreUpdateMux;
        use crate::update::MuxUpdated;

        let tasks = luned::tasks::shared();
        for before in [
            PreUpdateMux::NotRunning,
            PreUpdateMux::Unimplemented,
            PreUpdateMux::Updated(MuxUpdated::Kept {
                to: "0.3.0+1".to_owned(),
            }),
        ] {
            let events = RefCell::new(Vec::new());
            let said = tasks
                .block_on(super::updated_with(
                    true,
                    || async {
                        events.borrow_mut().push("update_mux(old)");
                        Ok(before)
                    },
                    || async {
                        events.borrow_mut().push("stop_luned");
                        Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
                    },
                    || async {
                        events.borrow_mut().push("start_luned");
                        Ok(())
                    },
                    |()| async {
                        events.borrow_mut().push("update_mux(new)");
                        Ok(MuxUpdated::Stopped {
                            from: Some("0.3.0+1".to_owned()),
                            to: "0.3.0+2".to_owned(),
                        })
                    },
                ))
                .unwrap();

            assert_eq!(
                events.into_inner(),
                vec![
                    "update_mux(old)",
                    "stop_luned",
                    "start_luned",
                    "update_mux(new)"
                ]
            );
            assert_eq!(said.len(), 2);
            assert!(said[1].contains("0.3.0+1 → 0.3.0+2"), "{}", said[1]);
        }
    }

    #[test]
    fn cli_combined_update_aborts_before_stopping_luned_when_update_mux_fails() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());
        let tasks = luned::tasks::shared();
        let result = tasks.block_on(super::updated_with(
            true,
            || async {
                events.borrow_mut().push("update_mux(old):err");
                Err("mux update failed".to_owned())
            },
            || async {
                events.borrow_mut().push("stop_luned");
                Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
            },
            || async {
                events.borrow_mut().push("start_luned");
                Ok(())
            },
            |()| async {
                events.borrow_mut().push("update_mux(new)");
                unreachable!("must not run after failure")
            },
        ));

        assert_eq!(result, Err("mux update failed".to_owned()));
        assert_eq!(events.into_inner(), vec!["update_mux(old):err"]);
    }

    #[test]
    fn cli_luned_only_update_skips_mux_update_before_and_after() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());
        let tasks = luned::tasks::shared();
        let said = tasks
            .block_on(super::updated_with(
                false,
                || async { unreachable!("must not call update_mux_before when mux is false") },
                || async {
                    events.borrow_mut().push("stop_luned");
                    Ok("luned 0.3.0+1 → 0.3.0+2".to_owned())
                },
                || async {
                    events.borrow_mut().push("start_luned");
                    Ok(())
                },
                |()| async { unreachable!("must not call update_mux_after when mux is false") },
            ))
            .unwrap();

        assert_eq!(events.into_inner(), vec!["stop_luned", "start_luned"]);
        assert_eq!(said, vec!["luned 0.3.0+1 → 0.3.0+2"]);
    }
}
