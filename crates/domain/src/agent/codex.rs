use crate::projects::Dir;

const CODEX_NON_INTERACTIVE_SUBCOMMANDS: [&str; 32] = [
    "exec",
    "e",
    "review",
    "app-server",
    "exec-server",
    "remote-control",
    "mcp",
    "plugin",
    "login",
    "logout",
    "completion",
    "update",
    "doctor",
    "sandbox",
    "debug",
    "queue",
    "archive",
    "delete",
    "unarchive",
    "migrate-rollouts",
    "migrate-nfs-db",
    "features",
    "help",
    "tcp-tunnel",
    "git-credential",
    "app",
    "execpolicy",
    "responses-api-proxy",
    "cloud",
    "cloud-tasks",
    "apply",
    "a",
];

const TRUST_ARG_PREFIX: &str = "-c=projects={";
const TRUST_ARG_SUFFIX: &str = r#"={trust_level="trusted"}}"#;

#[derive(Default)]
pub struct Local<'a> {
    pub cd: Option<&'a str>,
    pub profile: Option<&'a str>,
}

pub enum Invocation<'a> {
    Tool,
    Local(Local<'a>),
    OtherInteractive,
}

#[must_use]
pub fn invocation(args: &[String]) -> Invocation<'_> {
    let mut local = Some(Local::default());
    let mut session_command = false;
    let mut words = args.iter().map(String::as_str).peekable();
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if !word.starts_with('-') {
            if !session_command {
                if CODEX_NON_INTERACTIVE_SUBCOMMANDS.contains(&word) {
                    return Invocation::Tool;
                }
                session_command = matches!(word, "agents" | "resume" | "fork");
                if word == "agents" {
                    local = None;
                }
            }
            continue;
        }
        let (flag, inline) = if word.starts_with("--") {
            word.split_once('=')
                .map_or((word, None), |(flag, value)| (flag, Some(value)))
        } else if let Some(short) = word.get(..2) {
            let rest = &word[2..];
            (
                short,
                (!rest.is_empty()).then(|| rest.strip_prefix('=').unwrap_or(rest)),
            )
        } else {
            (word, None)
        };
        match flag {
            "-V" | "-h" | "--version" | "--help" => return Invocation::Tool,
            "-i" | "--image" => {
                if inline.is_none() {
                    while words.next_if(|value| !value.starts_with('-')).is_some() {}
                }
            }
            "--remote" | "--remote-auth-token-env" | "--env" => {
                local = None;
                if inline.is_none() {
                    words.next();
                }
            }
            "-C" | "--cd" | "-p" | "--profile" | "-c" | "--config" => {
                let Some(value) = inline.or_else(|| words.next()) else {
                    return Invocation::OtherInteractive;
                };
                let Some(options) = &mut local else { continue };
                match flag {
                    "-C" | "--cd" => options.cd = Some(value),
                    "-p" | "--profile"
                        if !value.is_empty()
                            && value
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)) =>
                    {
                        options.profile = Some(value);
                    }
                    "-p" | "--profile" => local = None,
                    _ if value.split_once('=').is_some_and(|(key, _)| {
                        let key = key.trim();
                        key == "projects" || key.starts_with("projects.")
                    }) =>
                    {
                        local = None;
                    }
                    _ => {}
                }
            }
            "--enable" | "--disable" | "-m" | "--model" | "--local-provider" | "-s"
            | "--sandbox" | "--add-dir" | "-a" | "--ask-for-approval" => {
                if inline.is_none() && words.next().is_none() {
                    return Invocation::OtherInteractive;
                }
            }
            "--approve-for-me"
            | "--not-so-yolo"
            | "--dangerously-bypass-approvals-and-sandbox"
            | "--yolo"
            | "--dangerously-bypass-hook-trust"
            | "--strict-config"
            | "--last"
            | "--all"
            | "--include-non-interactive"
            | "--oss"
            | "--search"
            | "--no-daemon"
            | "--no-alt-screen"
            | "--full-auto" => {}
            _ => local = None,
        }
    }
    local.map_or(Invocation::OtherInteractive, Invocation::Local)
}

#[must_use]
pub fn trust_arg(cwd: &Dir) -> String {
    let key = serde_json::to_string(cwd.as_str()).expect("a path string serializes");
    format!("{TRUST_ARG_PREFIX}{key}{TRUST_ARG_SUFFIX}")
}

#[must_use]
pub fn is_worktree_trust_arg(arg: &str) -> bool {
    let Some(key) = arg
        .strip_prefix(TRUST_ARG_PREFIX)
        .and_then(|s| s.strip_suffix(TRUST_ARG_SUFFIX))
    else {
        return false;
    };
    serde_json::from_str::<String>(key)
        .ok()
        .and_then(|path| Dir::parse(&path).ok())
        .is_some_and(|cwd| trust_arg(&cwd) == arg)
}
