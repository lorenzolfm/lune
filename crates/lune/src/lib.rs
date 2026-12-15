mod ack;
mod actions;
mod agents;
mod agreed;
mod alerts;
mod aloud;
mod answers;
mod ask;
mod attached;
mod bridge;
mod brief;
mod browser;
mod cadence;
mod checks;
mod clipboard;
mod clock;
mod close;
mod commands;
mod comments;
mod copied;
mod daemon;
mod dashboard;
mod desktop;
mod dictation;
mod diff_panel;
mod doctor;
mod due;
mod flash;
mod flow;
mod folds;
mod forward_cli;
mod forwards;
mod fuzzy;
mod handoff;
mod hands_free;
mod hardware;
mod home;
mod host;
mod icons;
mod images;
mod indicators;
mod input;
mod issue;
mod jobs;
mod journal_cli;
mod ledger;
mod live;
mod log_window;
mod machines;
mod making;
mod menu;
mod models;
mod moonlight;
mod named;
mod news;
mod notices;
mod orchestrate;
mod peers;
mod picker;
mod printed;
mod projected;
mod prune;
mod pull;
mod reach;
mod rebase;
mod resume;
mod review;
mod review_cli;
mod review_findings;
pub mod review_guard;
mod review_post;
mod review_post_cli;
mod screen;
mod sections;
mod ship;
mod sidebar;
mod skills;
mod speech;
mod spots;
mod start;
mod state;
mod statusbar;
pub mod step;
mod subscriptions;
mod sweep;
mod talk;
mod term_cli;
mod terminal;
mod terminate;
mod told;
mod tray;
mod update;
mod viewed;
pub mod visual;
mod voice;
mod voiced;
mod watch;
mod width;
mod worktrees;

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{CommandFactory as _, Parser, Subcommand};
use luned::{log, release};

pub use host::{App, Inbox, Launch};

#[derive(Parser)]
#[command(
    name = "lune",
    version = release::said(),
    about = "The views of a worktree, terminals of lune's own multiplexer, beside a sidebar \
             of the projects on this machine and the others it watches, and what the agent in \
             each view is doing. With a command, ask luned, the daemon of this machine, \
             instead, or have it start or delete something",
    override_usage = "lune [OPTIONS] [NAME]\n       lune [OPTIONS] <COMMAND>"
)]
struct Cli {
    #[arg(
        short = 'v',
        long,
        help = "Show full diagnostic paths, process IDs, and error details in CLI output"
    )]
    verbose: bool,
    #[arg(
        help = "A project's name, to show it wherever lune starts. In a project of a clone wt \
                made, a name no project has is a branch: lune shows its worktree, made as \
                `w n` makes one if there is none. Outside every project, a project of that name \
                is made of this directory. Without a name, lune shows the worktree of this \
                directory, or else the one you used last"
    )]
    name: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Asked(commands::Command),
    #[command(
        hide = true,
        about = "Tell the lune listening on a socket that its notification of a group was \
                 clicked, as a click on one runs on macOS"
    )]
    Clicked {
        #[arg(long, value_name = "PATH")]
        socket: PathBuf,
        group: String,
    },
    #[command(
        name = "_step",
        hide = true,
        about = "Run one unattended flow stage inside a lune-mux terminal with streaming output \
                 and OSC 7501 status updates"
    )]
    Step(step::StepArgs),
    #[command(
        name = "_ship",
        hide = true,
        about = "Show the log of one ship inside a lune-mux terminal, and run its steps there"
    )]
    Ship(ship::ShipArgs),
    #[command(
        name = "_review-guard",
        hide = true,
        disable_help_flag = true,
        disable_version_flag = true,
        about = "Enforce read-only git and gh access inside a review-only step"
    )]
    ReviewGuard {
        #[arg(long, value_name = "PATH", value_parser = review_guard::GuardDir::parse_str)]
        shim_dir: review_guard::GuardDir,
        #[arg(value_enum)]
        tool: review_guard::GuardedTool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
}

impl Cli {
    fn parsed(args: impl IntoIterator<Item = OsString>) -> Result<Cli, clap::Error> {
        let cli = Cli::try_parse_from(args)?;
        if cli.name.is_some() && cli.command.is_some() {
            let why = "a project's name opens lune, so it cannot be used with a command";
            return Err(Cli::command().error(ErrorKind::ArgumentConflict, why));
        }
        Ok(cli)
    }
}

#[must_use]
pub fn main() -> ExitCode {
    let cli = Cli::parsed(env::args_os()).unwrap_or_else(|error| error.exit());
    daemon::set_verbose(cli.verbose);
    let folder = daemon::folder();
    let Some(command) = cli.command else {
        return host::run(cli.name.as_deref(), folder);
    };
    let command = match command {
        Command::Clicked { socket, group } => {
            return match peers::tell(&socket, &group) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("lune: {}: {error}", socket.display());
                    ExitCode::FAILURE
                }
            };
        }
        Command::Step(args) => return step::run(&args),
        Command::Ship(args) => return ship::run(&args),
        Command::ReviewGuard {
            shim_dir,
            tool,
            args,
        } => return review_guard::run_shim(tool, &args, &shim_dir),
        Command::Asked(command) => command,
    };
    if let Err(why) = log::start(log::Process::Lune)
        && cli.verbose
    {
        eprintln!("lune: diagnostics are not logged: {why}");
    }
    match folder {
        Ok(folder) => commands::run(&command, &folder),
        Err(why) => {
            eprintln!("lune: {why}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use clap::ArgAction;
    use luned::asks::SKILL;

    use super::*;
    use crate::actions::Action;
    use crate::menu::Origin;

    const BY_THE_USER: &str = "## What the user does in lune\n";

    const KEY_WORDS: [&str; 9] = [
        "Ctrl", "Alt", "Shift", "Super", "Tab", "Enter", "Esc", "BS", "Space",
    ];

    struct Read {
        prose: String,
        shown: Vec<String>,
    }

    fn cli() -> clap::Command {
        let mut cli = Cli::command();
        cli.build();
        cli
    }

    fn listed(cli: &clap::Command) -> impl Iterator<Item = &clap::Command> {
        let visible = cli
            .get_subcommands()
            .filter(|command| !command.is_hide_set());
        visible.filter(|command| command.get_name() != "help")
    }

    fn lists(command: &clap::Command, flag: &str) -> bool {
        let spelled = |argument: &clap::Arg| argument.get_long() == Some(flag);
        command
            .get_arguments()
            .any(|argument| spelled(argument) && !argument.is_hide_set())
    }

    fn flags_listed(command: &clap::Command) -> impl Iterator<Item = &str> {
        let builtin = |argument: &&clap::Arg| {
            let helps = matches!(
                argument.get_action(),
                ArgAction::Help | ArgAction::HelpShort
            );
            helps
                || matches!(
                    argument.get_action(),
                    ArgAction::HelpLong | ArgAction::Version
                )
        };
        let shown = command
            .get_arguments()
            .filter(|argument| !argument.is_hide_set());
        shown
            .filter(move |argument| !builtin(argument))
            .filter_map(clap::Arg::get_long)
    }

    fn long(word: &str) -> Option<&str> {
        let (_, flag) = word.split_once("--")?;
        let flag = flag
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .next();
        flag.filter(|flag| !flag.is_empty())
    }

    fn spans(text: &str) -> impl Iterator<Item = String> + '_ {
        text.split('`')
            .skip(1)
            .step_by(2)
            .map(|span| span.replace('\n', " "))
    }

    fn read(skill: &str) -> Read {
        let mut shown = Vec::new();
        let mut prose = String::new();
        let mut fence: Option<&str> = None;
        for line in skill.lines() {
            match (fence, line.trim_start().strip_prefix("```")) {
                (None, Some(info)) => {
                    let info = info.trim();
                    let known = matches!(info, "sh" | "text");
                    assert!(known, "the skill opens a {info:?} block, not sh or text");
                    fence = Some(info);
                }
                (Some(_), Some(_)) => fence = None,
                (Some("sh"), None) => {
                    let (command, comment) = line.split_once(" # ").unwrap_or((line, ""));
                    shown.push(command.to_owned());
                    let paired = comment.matches('`').count().is_multiple_of(2);
                    assert!(
                        paired,
                        "the skill's comment {comment:?} has a backtick unpaired"
                    );
                    shown.extend(spans(comment));
                }
                (Some(_), None) => {}
                (None, None) => {
                    let tilde = line.trim_start().starts_with("~~~");
                    assert!(!tilde, "the skill opens a ~~~ block, not a ``` one");
                    let indented = line.starts_with("    ") || line.starts_with('\t');
                    assert!(
                        !indented,
                        "the skill indents {line:?} as code, in no ``` block"
                    );
                    prose.push_str(line);
                    prose.push('\n');
                }
            }
        }
        assert!(fence.is_none(), "the skill leaves a code block open");
        let ticks = prose.matches('`').count();
        let paired = ticks.is_multiple_of(2);
        assert!(
            paired,
            "the skill's prose has {ticks} backticks, one unpaired"
        );
        shown.extend(spans(&prose));
        let shown = shown
            .into_iter()
            .map(|said| said.trim().to_owned())
            .collect();
        Read { prose, shown }
    }

    fn shown(skill: &str) -> Vec<String> {
        read(skill).shown
    }

    fn commands_named(skill: &str) -> Vec<String> {
        let mut named = Vec::new();
        for said in shown(skill) {
            let words: Vec<&str> = said.split_whitespace().collect();
            let lune = |(_, word): &(usize, &&str)| {
                word.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()) == "lune"
            };
            let joins = |word: &&&str| matches!(**word, "&&" | "||" | "|" | ";");
            for (at, _) in words.iter().enumerate().filter(lune) {
                let rest = words[at + 1..].iter().take_while(|word| !joins(word));
                let rest: Vec<&str> = rest.copied().collect();
                if !rest.is_empty() {
                    named.push(format!("lune {}", rest.join(" ")));
                }
            }
        }
        named
    }

    fn verb_of(said: &str) -> Option<&str> {
        let verb = said.split_whitespace().nth(1)?;
        let verb = verb.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
        verb.starts_with(|c: char| c.is_ascii_lowercase())
            .then_some(verb)
    }

    fn unlisted(skill: &str) -> Vec<String> {
        let cli = cli();
        let mut unlisted = Vec::new();
        for said in commands_named(skill) {
            let Some(verb) = verb_of(&said) else {
                continue;
            };
            let Some(command) = cli
                .find_subcommand(verb)
                .filter(|command| !command.is_hide_set())
            else {
                unlisted.push(format!("lune {verb}"));
                continue;
            };
            let mut path = vec![command];
            let mut current = command;
            for word in said.split_whitespace().skip(2) {
                let Some(sub) = listed(current).find(|sub| sub.get_name() == word) else {
                    break;
                };
                path.push(sub);
                current = sub;
            }
            for flag in said.split_whitespace().skip(2).filter_map(long) {
                let on_command = path.iter().any(|part| lists(part, flag))
                    || (path.len() == 1 && listed(command).any(|sub| lists(sub, flag)));
                if !on_command {
                    unlisted.push(format!("lune {verb} --{flag}"));
                }
            }
        }
        for said in shown(skill).iter().filter(|said| said.starts_with("--")) {
            let Some(flag) = long(said) else {
                continue;
            };
            let mut commands = std::iter::once(&cli).chain(listed(&cli));
            if !commands
                .any(|command| lists(command, flag) || listed(command).any(|sub| lists(sub, flag)))
            {
                unlisted.push(format!("--{flag}"));
            }
        }
        unlisted
    }

    const STARTED_AT_LOGIN_NOT_BY_AGENTS: &[&str] = &["tray"];

    fn unnamed(skill: &str) -> Vec<String> {
        let named = commands_named(skill);
        let cli = cli();
        let mut unnamed = Vec::new();
        let taught = listed(&cli)
            .filter(|command| !STARTED_AT_LOGIN_NOT_BY_AGENTS.contains(&command.get_name()));
        for command in taught {
            let verb = command.get_name();
            let with = named.iter().filter(|said| verb_of(said) == Some(verb));
            let with: Vec<&String> = with.collect();
            if with.is_empty() {
                unnamed.push(format!("lune {verb}"));
                continue;
            }
            let flags = with
                .iter()
                .flat_map(|said| said.split_whitespace().filter_map(long));
            let flags: Vec<&str> = flags.collect();
            let unflagged = flags_listed(command).filter(|flag| !flags.contains(flag));
            unnamed.extend(unflagged.map(|flag| format!("lune {verb} --{flag}")));
        }
        unnamed
    }

    fn unlabelled(skill: &str) -> Vec<String> {
        let section = skill.split_once(BY_THE_USER).map(|(_, section)| section);
        let section = section.expect("the skill says what the user does in lune");
        let section = section
            .split_once("\n## ")
            .map_or(section, |(section, _)| section);
        let marks = section.matches('"').count();
        assert!(marks > 0, "the skill quotes no action of lune's by name");
        let paired = marks.is_multiple_of(2);
        assert!(
            paired,
            "the skill's actions have {marks} quote marks, one unpaired"
        );
        let listed = Action::ALL
            .into_iter()
            .filter(|action| action.domain().is_some());
        let domains = actions::Domain::ALL.into_iter().map(actions::Domain::name);
        let labels: Vec<&str> = listed
            .map(|action| action.spec().name)
            .chain(domains)
            .collect();
        let quoted = section.split('"').skip(1).step_by(2);
        let quoted = quoted.map(|name| name.split_whitespace().collect::<Vec<_>>().join(" "));
        quoted
            .filter(|name| !labels.contains(&name.as_str()))
            .collect()
    }

    fn slug(heading: &str) -> String {
        let kept = heading.trim().to_lowercase();
        let kept = kept
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'));
        kept.map(|c| if c == ' ' { '-' } else { c }).collect()
    }

    fn unanchored(skill: &str) -> Vec<String> {
        let prose = read(skill).prose;
        let headings = prose.lines().filter(|line| line.starts_with('#'));
        let headings = headings.map(|line| slug(line.trim_start_matches('#')));
        let headings: Vec<String> = headings.collect();
        let anchors = prose
            .split("](#")
            .skip(1)
            .filter_map(|rest| rest.split_once(')'));
        let anchors = anchors.map(|(anchor, _)| anchor.to_owned());
        anchors
            .filter(|anchor| !headings.contains(anchor))
            .collect()
    }

    fn keyed(said: &str) -> bool {
        let one = |word: &str| word.len() == 1 && word.chars().all(|c| c.is_ascii_alphanumeric());
        said.split(' ')
            .all(|word| KEY_WORDS.contains(&word) || one(word))
    }

    fn unbound(skill: &str) -> Vec<String> {
        let origins = [Origin::Sidebar, Origin::Views];
        let spelled = |action| origins.map(|origin| menu::spelled(action, origin));
        let spelled = Action::ALL.into_iter().flat_map(spelled);
        let domains = actions::Domain::ALL
            .into_iter()
            .map(|domain| domain.key().to_string());
        let sub_paths = Action::ALL
            .into_iter()
            .filter_map(|action| match action.placement() {
                actions::Placement::Sub { domain, key, .. } => {
                    Some(format!("{} {key}", domain.key()))
                }
                _ => None,
            });
        let moves = menu::MOVES
            .iter()
            .chain(&menu::MENU_MOVES)
            .chain(&menu::SECTION_KEYS)
            .chain(&menu::VISUAL_KEYS)
            .chain(&menu::DASHBOARD_KEYS)
            .map(|(label, _)| label.to_string());
        let bound: Vec<String> = spelled
            .chain(domains)
            .chain(sub_paths)
            .chain(moves)
            .collect();
        shown(skill)
            .into_iter()
            .filter(|said| keyed(said) && !bound.contains(said))
            .collect()
    }

    fn exits(skill: &str) -> BTreeSet<u8> {
        let skill = skill.split_whitespace().collect::<Vec<_>>().join(" ");
        let after = ["exits ", "Exit "]
            .into_iter()
            .flat_map(|word| skill.split(word).skip(1));
        let digits = |rest: &str| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        };
        let codes = after.map(digits);
        codes.filter_map(|code| code.parse().ok()).collect()
    }

    #[test]
    fn verbose_flag_parses_with_subcommands_and_project_name() {
        lune_protocol::stamp!();
        let info = Cli::try_parse_from(["lune", "--verbose", "info"]).unwrap();
        assert!(info.verbose);
        assert!(info.name.is_none());
        assert!(matches!(
            info.command,
            Some(Command::Asked(commands::Command::Info))
        ));

        let short = Cli::try_parse_from(["lune", "-v", "agents"]).unwrap();
        assert!(short.verbose);
        assert!(matches!(
            short.command,
            Some(Command::Asked(commands::Command::Agents))
        ));

        let project = Cli::try_parse_from(["lune", "my-project"]).unwrap();
        assert!(!project.verbose);
        assert_eq!(project.name.as_deref(), Some("my-project"));
        assert!(project.command.is_none());
    }

    #[test]
    fn a_project_s_name_is_refused_beside_a_command_rather_than_dropped() {
        lune_protocol::stamp!();
        let parsed = |args: &[&str]| Cli::parsed(args.iter().map(OsString::from));
        for args in [
            &["lune", "my-project", "info"][..],
            &["lune", "-v", "my-project", "info"],
        ] {
            let refused = parsed(args).err().expect("a name goes with no command");
            assert_eq!(refused.kind(), ErrorKind::ArgumentConflict, "{args:?}");
        }
        assert!(parsed(&["lune", "-v", "info"]).is_ok());
        assert!(parsed(&["lune", "-v", "my-project"]).is_ok());
    }

    #[test]
    fn the_lune_skill_names_each_command_lune_help_lists_and_no_other() {
        lune_protocol::stamp!();
        assert_eq!(unnamed(SKILL), Vec::<String>::new());
        assert_eq!(unlisted(SKILL), Vec::<String>::new());
        let stale = "Run `lune\nhere`, then:\n\n```sh\nlune prune --beside x   # no such \
                     flag, nor `lune go`\nlune terminate --here\n```\n\n```text\nlune go \
                     a\n```\n\nPass `--beside\n<dir>` or `--yes <plan>`, as `cd a && lune \
                     sessions` or `$(lune open)` would.\n";
        let said = [
            "lune prune --beside",
            "lune go",
            "lune terminate --here",
            "lune here",
            "lune sessions",
            "lune open",
            "--beside",
        ];
        let why = "a verb gone, in a comment or past the span's start, a flag it lacks, a hidden \
                   flag, and a flag no command lists";
        assert_eq!(unlisted(stale), said, "{why}");
        assert_eq!(
            unlisted(
                "Run `lune talk queue add --repo /repo 1` or `lune talk queue remove --repo /repo`."
            ),
            ["lune talk --repo"]
        );
        assert!(
            unnamed(stale).contains(&"lune agents".to_owned()),
            "{:?}",
            unnamed(stale)
        );
        let flags = unnamed("Run `lune say <text>`.\n");
        let unflagged = ["lune say --now".to_owned(), "lune say --stop".to_owned()];
        assert!(
            unflagged.iter().all(|flag| flags.contains(flag)),
            "{flags:?}"
        );
        assert!(
            !flags.iter().any(|flag| flag.ends_with("--help")),
            "{flags:?}"
        );
    }

    #[test]
    #[should_panic(expected = "block, not sh or text")]
    fn a_code_block_neither_sh_nor_text_fails_the_lune_skill() {
        shown("```bash\nlune here\n```\n");
    }

    #[test]
    #[should_panic(expected = "a ~~~ block")]
    fn a_tilde_block_fails_the_lune_skill() {
        shown("~~~sh\nlune here\n~~~\n");
    }

    #[test]
    #[should_panic(expected = "as code, in no ``` block")]
    fn a_line_indented_as_code_fails_the_lune_skill() {
        shown("Run:\n\n    lune here\n");
    }

    #[test]
    fn the_lune_skill_names_only_actions_lune_lists() {
        assert_eq!(unlabelled(SKILL), Vec::<String>::new());
        let stale = "## What the user does in lune\n\n- \"Open\" or \"split the\n  \
                     view\", or \"Tackle\".\n\n## Next\n\n\"not an action\"\n";
        let why = "a name the menu lacks, across a line, and one only a pasted link offers";
        assert_eq!(unlabelled(stale), ["split the view", "Tackle"], "{why}");
    }

    #[test]
    fn each_link_of_the_lune_skill_lands_on_a_heading() {
        assert_eq!(unanchored(SKILL), Vec::<String>::new());
        let stale = "See [it](#reset-lune) and [that](#merged-worktrees).\n\n## Merged \
                     worktrees\n\n```text\n## Reset lune\n```\n";
        assert_eq!(
            unanchored(stale),
            ["reset-lune"],
            "a heading in a block is no heading"
        );
    }

    #[test]
    fn each_key_the_lune_skill_names_is_a_key_of_lune() {
        assert_eq!(unbound(SKILL), Vec::<String>::new());
        let stale = "Press `Alt Z`, `q q q`, `Alt a`, `Space`, `Ctrl Space`, `Esc`, `Alt l`, `Ctrl g`, `Ctrl w`, `Tab`, `m a`, or a pasted \
                     link's `w`, past `-` and `~`.\n";
        let why = "a chord and a path lune binds to nothing";
        assert_eq!(
            unbound(stale),
            ["Alt Z", "q q q", "Alt a", "Ctrl Space", "Ctrl g"],
            "{why}"
        );
    }

    #[test]
    fn the_lune_skill_quotes_what_lune_says_and_how_it_exits() {
        let skill = SKILL.split_whitespace().collect::<Vec<_>>().join(" ");
        let says = [rebase::IN_DOUBT, prune::UNTOLD, start::ELSEWHERE];
        let unsaid: Vec<&str> = says
            .into_iter()
            .filter(|said| !skill.contains(said))
            .collect();
        assert_eq!(unsaid, Vec::<&str>::new());
        let codes = [
            0,
            1,
            agreed::PLANNED,
            start::UNFINISHED,
            daemon::NONE_RUNS,
            handoff::Exit::WaitsOnYou.code(),
            handoff::Exit::Failed.code(),
            handoff::Exit::Unanswered.code(),
        ];
        assert_eq!(exits(SKILL), BTreeSet::from(codes));
        let stale = "It exits\n7, and with `--yes` it exits 3. Exit 1 means it failed.\n";
        assert_eq!(
            exits(stale),
            BTreeSet::from([1, 3, 7]),
            "a code across a line"
        );
    }

    #[test]
    fn cli_help_shortcuts_match_live_actions() {
        lune_protocol::stamp!();
        let sub_path = |action: Action| match action.placement() {
            actions::Placement::Sub { domain, key, .. } => format!("{} {key}", domain.key()),
            other => panic!("expected sub-path placement for {action:?}, got {other:?}"),
        };
        let new_worktree = sub_path(Action::NewWorktree);
        let new_machine = sub_path(Action::NewMachine);

        let mut root = cli();
        let root_help = root.render_long_help().to_string();
        assert!(
            root_help.contains(&format!("`{new_worktree}`")),
            "expected root help to contain `{new_worktree}`, got:\n{root_help}"
        );
        assert!(
            !root_help.contains("`n w`"),
            "root help should not advertise obsolete `n w`:\n{root_help}"
        );

        let ssh_help = root
            .find_subcommand_mut("ssh")
            .expect("ssh subcommand")
            .render_long_help()
            .to_string();
        assert!(
            ssh_help.contains(&format!("`{new_machine}`")),
            "expected ssh help to contain `{new_machine}`, got:\n{ssh_help}"
        );
        assert!(
            !ssh_help.contains("`n m`"),
            "ssh help should not advertise obsolete `n m`:\n{ssh_help}"
        );
    }
}
