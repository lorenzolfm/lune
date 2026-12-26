use std::collections::BTreeMap;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::ExitCode;

use clap::{Subcommand, ValueEnum};
use lune_domain::agent::Harness;
use luned::mcp::{
    EnvLookup, EnvMap, HarnessSet, ImportDisposition, ImportSource, LaunchInjection,
    McpServerConfig, McpTransport, PreflightIssue, PreflightReport, PreflightSeverity, ProjectName,
    ResolvedServer, ServerCommand, ServerName, ServerUrl, ToggleMode, default_claude_json_path,
    default_codex_config_path, default_config_path, discover_native, import_servers,
    launch_injection, load_from, preflight_registry, preflight_server, read_process_env,
    remove_server, toggle_server, write_server,
};
use serde::Serialize;

use crate::start::StartHarness;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ImportFrom {
    Claude,
    Codex,
    All,
}

impl From<ImportFrom> for ImportSource {
    fn from(value: ImportFrom) -> Self {
        match value {
            ImportFrom::Claude => ImportSource::Claude,
            ImportFrom::Codex => ImportSource::Codex,
            ImportFrom::All => ImportSource::All,
        }
    }
}

#[derive(Subcommand)]
pub enum Action {
    #[command(
        about = "List resolved MCP servers from config.toml with source and per-harness status"
    )]
    List {
        #[arg(
            long,
            value_name = "NAME",
            help = "Resolve per-project overrides for this project name"
        )]
        project: Option<String>,
        #[arg(
            long,
            value_enum,
            help = "Filter to servers enabled for this harness (claude, pi, agy, or codex)"
        )]
        harness: Option<StartHarness>,
        #[arg(long, help = "Print the resolved server list as JSON")]
        json: bool,
    },
    #[command(about = "Add or update an MCP server definition in config.toml")]
    Add {
        #[arg(value_name = "NAME", help = "Server name under [mcp.servers.<name>]")]
        name: String,
        #[arg(
            long,
            value_name = "CMD",
            conflicts_with_all = ["url", "header"],
            help = "Executable command for a stdio MCP server"
        )]
        command: Option<String>,
        #[arg(
            long = "arg",
            value_name = "ARG",
            requires = "command",
            help = "Command argument for a stdio MCP server; repeat for multiple"
        )]
        arg: Vec<String>,
        #[arg(
            long = "env",
            value_name = "KEY=VAL",
            requires = "command",
            help = "Environment variable for a stdio MCP server (supports ${ENV_VAR}); repeat for multiple"
        )]
        env: Vec<String>,
        #[arg(
            long,
            value_name = "URL",
            conflicts_with_all = ["command", "arg", "env"],
            help = "Endpoint URL for a remote HTTP MCP server"
        )]
        url: Option<String>,
        #[arg(
            long = "header",
            value_name = "KEY=VAL",
            requires = "url",
            help = "HTTP header for a remote MCP server (supports ${ENV_VAR}); repeat for multiple"
        )]
        header: Vec<String>,
        #[arg(
            long = "allow",
            value_enum,
            value_name = "HARNESS",
            help = "Restrict server to these harnesses; repeat for multiple"
        )]
        allow: Vec<StartHarness>,
        #[arg(
            long = "deny",
            value_enum,
            value_name = "HARNESS",
            help = "Exclude server from these harnesses; repeat for multiple"
        )]
        deny: Vec<StartHarness>,
        #[arg(long, help = "Add the server in a disabled state")]
        disabled: bool,
    },
    #[command(about = "Remove an MCP server definition from config.toml")]
    Remove {
        #[arg(value_name = "NAME", help = "Server name to remove")]
        name: String,
    },
    #[command(about = "Enable, disable, or toggle an MCP server globally or for a project")]
    Toggle {
        #[arg(value_name = "NAME", help = "Server name to toggle")]
        name: String,
        #[arg(
            long,
            value_name = "NAME",
            help = "Apply the toggle as a per-project override for this project"
        )]
        project: Option<String>,
        #[arg(
            long,
            conflicts_with = "disable",
            help = "Explicitly enable the server"
        )]
        enable: bool,
        #[arg(
            long,
            conflicts_with = "enable",
            help = "Explicitly disable the server"
        )]
        disable: bool,
    },
    #[command(
        about = "Import MCP server definitions from ~/.claude.json and ~/.codex/config.toml into config.toml without modifying either source file"
    )]
    Import {
        #[arg(
            long,
            value_enum,
            default_value_t = ImportFrom::All,
            help = "Native config source to read from (claude, codex, or all)"
        )]
        from: ImportFrom,
        #[arg(long, help = "Preview discovered servers without writing config.toml")]
        dry_run: bool,
        #[arg(
            long,
            help = "Overwrite existing servers in config.toml when names collide"
        )]
        overwrite: bool,
    },
    #[command(
        about = "Validate configured MCP servers against environment variables and harness compatibility rules"
    )]
    Check {
        #[arg(
            long,
            value_name = "NAME",
            help = "Resolve per-project overrides for this project name"
        )]
        project: Option<String>,
        #[arg(long, help = "Print the pre-flight report as JSON")]
        json: bool,
    },
}

impl Action {
    const fn validates_servers(&self) -> bool {
        match self {
            Self::List { .. } | Self::Add { .. } | Self::Import { .. } | Self::Check { .. } => true,
            Self::Remove { .. } | Self::Toggle { .. } => false,
        }
    }
}

#[derive(Serialize)]
struct JsonListOutput<'a> {
    project: Option<&'a ProjectName>,
    harness: Option<&'a str>,
    servers: Vec<ResolvedServer>,
}

#[derive(Serialize)]
struct JsonCheckOutput<'a> {
    project: Option<&'a ProjectName>,
    warnings: &'a [String],
    report: PreflightReport,
}

fn daemon_env_for_folder(folder: &Path) -> Option<EnvMap> {
    let info = luned::tasks::shared()
        .block_on(crate::daemon::info(folder))
        .ok()?;
    luned::PeerPid::new(info.pid)?;
    read_process_env(info.pid)
}

fn write_preflight_warnings(err: &mut impl io::Write, issues: &[PreflightIssue]) {
    for issue in issues {
        let target = issue
            .harness
            .map_or_else(String::new, |harness| format!(" [{}]", harness.program()));
        let _ = writeln!(
            err,
            "warning: {}{target}: {} ({})",
            issue.server, issue.message, issue.hint
        );
    }
}

pub fn run(action: &Action, folder: &Path) -> ExitCode {
    let Some(config_path) = default_config_path() else {
        let _ = writeln!(
            io::stderr(),
            "lune mcp: could not resolve ~/.config/lune/config.toml (HOME/XDG_CONFIG_HOME unset)"
        );
        return ExitCode::FAILURE;
    };
    let claude_json = default_claude_json_path();
    let codex_toml = default_codex_config_path();
    let daemon_env = action
        .validates_servers()
        .then(|| daemon_env_for_folder(folder))
        .flatten();
    let current_env = |name: &str| std::env::var(name).ok();
    let daemon_lookup = daemon_env
        .as_ref()
        .map(|env| move |name: &str| env.lookup(name));
    let mut out = io::stdout();
    let mut err = io::stderr();
    match execute_with_env(
        action,
        &config_path,
        claude_json.as_deref(),
        codex_toml.as_deref(),
        &current_env,
        daemon_lookup
            .as_ref()
            .map(|lookup| lookup as &EnvLookup<'_>),
        &mut out,
        &mut err,
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(err, "lune mcp: {message}");
            ExitCode::FAILURE
        }
    }
}

fn execute_with_env(
    action: &Action,
    config_path: &Path,
    claude_json: Option<&Path>,
    codex_toml: Option<&Path>,
    current_env: &impl Fn(&str) -> Option<String>,
    daemon_env: Option<&EnvLookup<'_>>,
    out: &mut impl io::Write,
    err: &mut impl io::Write,
) -> Result<(), String> {
    match action {
        Action::List {
            project,
            harness,
            json,
        } => {
            let project_name = project.as_deref().map(ProjectName::parse).transpose()?;
            let loaded = load_from(config_path);
            for warning in &loaded.warnings {
                let _ = writeln!(err, "warning: config.toml: {warning}");
            }
            let harness_filter = harness.map(StartHarness::into_harness);
            if let Some(target) = harness_filter {
                if let LaunchInjection::Unsupported { why } = launch_injection(target) {
                    let _ = writeln!(err, "warning: {}: {why}", target.program());
                }
            } else {
                for warning in loaded
                    .registry
                    .unsupported_harness_warnings(project_name.as_ref())
                {
                    let _ = writeln!(err, "warning: {warning}");
                }
            }
            let preflight = preflight_registry(
                &loaded.registry,
                project_name.as_ref(),
                current_env,
                daemon_env,
            );
            let mut servers = loaded.registry.resolve_all(project_name.as_ref());
            if let Some(target) = harness_filter {
                servers.retain(|server| server.harnesses.contains(target));
            }
            let visible_issues: Vec<PreflightIssue> = preflight
                .issues
                .into_iter()
                .filter(|issue| {
                    harness_filter.is_none_or(|target| {
                        servers.iter().any(|server| server.name == issue.server)
                            && issue.harness.is_none_or(|harness| harness == target)
                    })
                })
                .collect();
            write_preflight_warnings(err, &visible_issues);
            if *json {
                let payload = JsonListOutput {
                    project: project_name.as_ref(),
                    harness: harness_filter.map(Harness::program),
                    servers,
                };
                let text = serde_json::to_string_pretty(&payload)
                    .map_err(|error| format!("failed to serialize json: {error}"))?;
                writeln!(out, "{text}").map_err(|error| error.to_string())?;
            } else if servers.is_empty() {
                writeln!(out, "no MCP servers configured").map_err(|error| error.to_string())?;
            } else {
                for server in &servers {
                    let active_harnesses = server.harnesses.to_names();
                    let state = if server.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    };
                    let kind = match &server.transport {
                        McpTransport::Stdio { command, .. } => format!("stdio ({command})"),
                        McpTransport::Http { url, .. } => format!("http ({url})"),
                    };
                    writeln!(
                        out,
                        "{}\t{}\t{}\t{}\t[{}]",
                        server.name,
                        state,
                        server.source,
                        kind,
                        active_harnesses.join(",")
                    )
                    .map_err(|error| error.to_string())?;
                }
            }
            Ok(())
        }
        Action::Add {
            name,
            command,
            arg,
            env,
            url,
            header,
            allow,
            deny,
            disabled,
        } => {
            let server_name = ServerName::parse(name)?;
            let transport = match (command, url) {
                (Some(cmd), None) => {
                    let parsed_command = ServerCommand::parse(cmd)?;
                    let parsed_env = parse_key_values(env, "--env")?;
                    McpTransport::stdio(parsed_command, arg.clone(), parsed_env)?
                }
                (None, Some(endpoint)) => {
                    let parsed_url = ServerUrl::parse(endpoint)?;
                    let parsed_headers = parse_key_values(header, "--header")?;
                    McpTransport::http(parsed_url, parsed_headers)?
                }
                (Some(_), Some(_)) => {
                    return Err("pass either --command or --url, not both".to_owned());
                }
                (None, None) => {
                    return Err("pass either --command <CMD> or --url <URL>".to_owned());
                }
            };
            let allow_set = if allow.is_empty() {
                None
            } else {
                let mut set = HarnessSet::new();
                for &item in allow {
                    set.insert(item.into_harness());
                }
                Some(set)
            };
            let mut deny_set = HarnessSet::new();
            for &item in deny {
                deny_set.insert(item.into_harness());
            }
            let config = McpServerConfig {
                transport,
                enabled: Some(!*disabled),
                allow: allow_set,
                deny: deny_set,
            };
            write_server(config_path, &server_name, &config)?;
            let defaults = load_from(config_path).registry.defaults;
            let report =
                preflight_server(&defaults, &server_name, &config, current_env, daemon_env);
            write_preflight_warnings(err, &report.issues);
            writeln!(
                out,
                "saved MCP server {server_name} to {}",
                config_path.display()
            )
            .map_err(|error| error.to_string())
        }
        Action::Remove { name } => {
            let server_name = ServerName::parse(name)?;
            if remove_server(config_path, &server_name)? {
                writeln!(
                    out,
                    "removed MCP server {server_name} from {}",
                    config_path.display()
                )
                .map_err(|error| error.to_string())
            } else {
                Err(format!(
                    "MCP server {server_name:?} not found in {}",
                    config_path.display()
                ))
            }
        }
        Action::Toggle {
            name,
            project,
            enable,
            disable,
        } => {
            let server_name = ServerName::parse(name)?;
            let project_name = project.as_deref().map(ProjectName::parse).transpose()?;
            let mode = match (*enable, *disable) {
                (true, false) => ToggleMode::Enable,
                (false, true) => ToggleMode::Disable,
                (false, false) => ToggleMode::Flip,
                (true, true) => {
                    return Err("pass either --enable or --disable, not both".to_owned());
                }
            };
            let now_enabled =
                toggle_server(config_path, &server_name, project_name.as_ref(), mode)?;
            let state = if now_enabled { "enabled" } else { "disabled" };
            let scope = project_name.as_ref().map_or_else(
                || "globally".to_owned(),
                |target| format!("for project {target}"),
            );
            writeln!(out, "MCP server {server_name} is now {state} {scope}")
                .map_err(|error| error.to_string())
        }
        Action::Import {
            from,
            dry_run,
            overwrite,
        } => {
            let discovered = discover_native(ImportSource::from(*from), claude_json, codex_toml)?;
            if discovered.is_empty() {
                writeln!(out, "no native MCP servers found").map_err(|error| error.to_string())?;
                return Ok(());
            }
            let summary = import_servers(config_path, &discovered, *overwrite, *dry_run)?;
            assert_eq!(
                summary.imported_count + summary.skipped_count,
                summary.records.len()
            );
            let defaults = load_from(config_path).registry.defaults;
            for record in &summary.records {
                match record.disposition {
                    ImportDisposition::SkippedExisting => {
                        writeln!(
                            out,
                            "skip\t{}\t({})\talready exists in config.toml",
                            record.name, record.origin
                        )
                        .map_err(|error| error.to_string())?;
                    }
                    ImportDisposition::Imported => {
                        let verb = if *dry_run { "would import" } else { "imported" };
                        writeln!(out, "{verb}\t{}\t({})", record.name, record.origin)
                            .map_err(|error| error.to_string())?;
                        if let Some(found) = discovered
                            .iter()
                            .find(|item| item.name == record.name && item.origin == record.origin)
                        {
                            let report = preflight_server(
                                &defaults,
                                &found.name,
                                &found.config,
                                current_env,
                                daemon_env,
                            );
                            write_preflight_warnings(err, &report.issues);
                        }
                    }
                }
            }
            if *dry_run {
                writeln!(
                    out,
                    "dry run: {} would be imported, {} skipped",
                    summary.imported_count, summary.skipped_count
                )
                .map_err(|error| error.to_string())?;
            } else {
                writeln!(
                    out,
                    "imported {} server(s), skipped {}",
                    summary.imported_count, summary.skipped_count
                )
                .map_err(|error| error.to_string())?;
            }
            Ok(())
        }
        Action::Check { project, json } => {
            let project_name = project.as_deref().map(ProjectName::parse).transpose()?;
            let loaded = load_from(config_path);
            let report = preflight_registry(
                &loaded.registry,
                project_name.as_ref(),
                current_env,
                daemon_env,
            );
            let error_count = report.error_count();
            let problem_count = loaded.warnings.len();
            if *json {
                let payload = JsonCheckOutput {
                    project: project_name.as_ref(),
                    warnings: &loaded.warnings,
                    report,
                };
                let text = serde_json::to_string_pretty(&payload)
                    .map_err(|error| format!("failed to serialize json: {error}"))?;
                writeln!(out, "{text}").map_err(|error| error.to_string())?;
            } else {
                for problem in &loaded.warnings {
                    let _ = writeln!(err, "error: config.toml: {problem}");
                }
                if report.server_count == 0 && loaded.warnings.is_empty() {
                    writeln!(out, "no MCP servers configured")
                        .map_err(|error| error.to_string())?;
                } else {
                    for issue in &report.issues {
                        let level = match issue.severity {
                            PreflightSeverity::Error => "error",
                            PreflightSeverity::Warning => "warn",
                        };
                        let target = issue.harness.map_or("all", Harness::program);
                        writeln!(
                            out,
                            "{level}\t{}\t{target}\t{} ({})",
                            issue.server, issue.message, issue.hint
                        )
                        .map_err(|error| error.to_string())?;
                    }
                    let scope = if report.daemon_env_checked {
                        " (including running luned)"
                    } else {
                        ""
                    };
                    writeln!(
                        out,
                        "checked {} enabled MCP server(s){scope}: {} error(s), {} warning(s)",
                        report.enabled_count,
                        report.error_count(),
                        report.warning_count()
                    )
                    .map_err(|error| error.to_string())?;
                }
            }
            match (problem_count, error_count) {
                (0, 0) => Ok(()),
                (0, _) => Err(format!("{error_count} MCP pre-flight error(s) found")),
                (_, _) => Err(format!(
                    "{problem_count} config.toml problem(s) and {error_count} MCP pre-flight error(s) found"
                )),
            }
        }
    }
}

fn parse_key_values(entries: &[String], flag: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for entry in entries {
        let Some((key, value)) = entry.split_once('=') else {
            return Err(format!("{flag} entry {entry:?} must be in KEY=VALUE form"));
        };
        if key.trim().is_empty() || key.trim() != key {
            return Err(format!("{flag} key {key:?} must not be empty or padded"));
        }
        map.insert(key.to_owned(), value.to_owned());
    }
    assert!(map.len() <= entries.len());
    Ok(map)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use serde_json::Value as JsonValue;

    use super::*;

    fn execute(
        action: &Action,
        config_path: &Path,
        claude_json: Option<&Path>,
        codex_toml: Option<&Path>,
        out: &mut impl io::Write,
        err: &mut impl io::Write,
    ) -> Result<(), String> {
        let env = |name: &str| match name {
            "GITHUB_TOKEN" => Some("tok".to_owned()),
            _ => None,
        };
        execute_with_env(
            action,
            config_path,
            claude_json,
            codex_toml,
            &env,
            None,
            out,
            err,
        )
    }

    #[test]
    fn add_list_json_toggle_remove_and_import_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let claude_path = dir.path().join(".claude.json");
        let codex_path = dir.path().join("codex.toml");

        let mut out = Vec::new();
        let mut err = Vec::new();
        execute(
            &Action::Add {
                name: "github".to_owned(),
                command: Some("npx".to_owned()),
                arg: vec!["-y".to_owned(), "gh-mcp".to_owned()],
                env: vec!["GITHUB_TOKEN=${GITHUB_TOKEN}".to_owned()],
                url: None,
                header: Vec::new(),
                allow: vec![StartHarness::Claude, StartHarness::Codex],
                deny: Vec::new(),
                disabled: false,
            },
            &config_path,
            None,
            None,
            &mut out,
            &mut err,
        )
        .unwrap();
        assert_eq!(err, b"");

        out.clear();
        execute(
            &Action::List {
                project: None,
                harness: None,
                json: true,
            },
            &config_path,
            None,
            None,
            &mut out,
            &mut err,
        )
        .unwrap();
        let listed: JsonValue = serde_json::from_slice(&out).unwrap();
        assert_eq!(listed["servers"][0]["name"], "github");
        assert_eq!(listed["servers"][0]["source"], "global");
        assert_eq!(listed["servers"][0]["enabled"], true);
        assert_eq!(listed["servers"][0]["harnesses"]["claude"], true);
        assert_eq!(listed["servers"][0]["harnesses"]["codex"], true);
        assert_eq!(listed["servers"][0]["harnesses"]["pi"], false);
        assert_eq!(listed["servers"][0]["harnesses"]["agy"], false);

        out.clear();
        execute(
            &Action::Toggle {
                name: "github".to_owned(),
                project: Some("lune".to_owned()),
                enable: false,
                disable: true,
            },
            &config_path,
            None,
            None,
            &mut out,
            &mut err,
        )
        .unwrap();

        out.clear();
        execute(
            &Action::List {
                project: Some("lune".to_owned()),
                harness: None,
                json: true,
            },
            &config_path,
            None,
            None,
            &mut out,
            &mut err,
        )
        .unwrap();
        let toggled: JsonValue = serde_json::from_slice(&out).unwrap();
        assert_eq!(toggled["servers"][0]["source"], "project:lune");
        assert_eq!(toggled["servers"][0]["enabled"], false);

        let claude_raw = r#"{"mcpServers":{"linear":{"url":"https://mcp.linear.app/mcp"}}}"#;
        fs::write(&claude_path, claude_raw).unwrap();
        fs::set_permissions(&claude_path, fs::Permissions::from_mode(0o600)).unwrap();
        let codex_raw = "[mcp_servers.pg]\ncommand = \"pg-mcp\"\n";
        fs::write(&codex_path, codex_raw).unwrap();
        fs::set_permissions(&codex_path, fs::Permissions::from_mode(0o600)).unwrap();

        out.clear();
        execute(
            &Action::Import {
                from: ImportFrom::All,
                dry_run: false,
                overwrite: false,
            },
            &config_path,
            Some(&claude_path),
            Some(&codex_path),
            &mut out,
            &mut err,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&claude_path).unwrap(), claude_raw);
        assert_eq!(fs::read_to_string(&codex_path).unwrap(), codex_raw);

        out.clear();
        execute(
            &Action::Remove {
                name: "github".to_owned(),
            },
            &config_path,
            None,
            None,
            &mut out,
            &mut err,
        )
        .unwrap();
        let after = load_from(&config_path);
        assert!(
            !after
                .registry
                .servers
                .contains_key(&ServerName::parse("github").unwrap())
        );
        assert!(
            after
                .registry
                .servers
                .contains_key(&ServerName::parse("linear").unwrap())
        );
        assert!(
            after
                .registry
                .servers
                .contains_key(&ServerName::parse("pg").unwrap())
        );
    }

    #[test]
    fn list_and_add_warn_on_unsupported_harnesses() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");

        let mut out = Vec::new();
        let mut err = Vec::new();
        execute(
            &Action::List {
                project: None,
                harness: Some(StartHarness::Pi),
                json: false,
            },
            &config_path,
            None,
            None,
            &mut out,
            &mut err,
        )
        .unwrap();
        let stderr = String::from_utf8(err).unwrap();
        assert!(stderr.contains("pi has no per-launch MCP flag"), "{stderr}");
    }

    #[test]
    fn check_add_import_and_plain_list_surface_preflight_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let claude_path = dir.path().join(".claude.json");
        let empty_env = |_: &str| None;

        let mut out = Vec::new();
        let mut err = Vec::new();
        execute_with_env(
            &Action::Add {
                name: "my.dotted".to_owned(),
                command: Some("npx".to_owned()),
                arg: Vec::new(),
                env: vec!["API_KEY=${MISSING_API_KEY}".to_owned()],
                url: None,
                header: Vec::new(),
                allow: Vec::new(),
                deny: Vec::new(),
                disabled: false,
            },
            &config_path,
            None,
            None,
            &empty_env,
            None,
            &mut out,
            &mut err,
        )
        .unwrap();
        let add_err = String::from_utf8(err).unwrap();
        assert!(add_err.contains("MISSING_API_KEY"), "{add_err}");
        assert!(add_err.contains("'.'"), "{add_err}");
        assert!(add_err.contains("API_KEY"), "{add_err}");

        out.clear();
        let mut list_err = Vec::new();
        execute_with_env(
            &Action::List {
                project: None,
                harness: None,
                json: false,
            },
            &config_path,
            None,
            None,
            &empty_env,
            None,
            &mut out,
            &mut list_err,
        )
        .unwrap();
        let list_stderr = String::from_utf8(list_err).unwrap();
        assert!(
            list_stderr.contains("pi has no per-launch MCP flag"),
            "{list_stderr}"
        );
        assert!(
            list_stderr.contains("agy has no per-launch MCP flag"),
            "{list_stderr}"
        );
        assert!(list_stderr.contains("MISSING_API_KEY"), "{list_stderr}");

        out.clear();
        let mut check_err = Vec::new();
        let check_res = execute_with_env(
            &Action::Check {
                project: None,
                json: false,
            },
            &config_path,
            None,
            None,
            &empty_env,
            None,
            &mut out,
            &mut check_err,
        );
        assert!(check_res.is_err());
        let check_out = std::str::from_utf8(&out).unwrap();
        assert!(check_out.contains("MISSING_API_KEY"), "{check_out}");
        assert!(check_out.contains("export MISSING_API_KEY"), "{check_out}");
        assert!(
            check_out.contains("rename the server without '.'"),
            "{check_out}"
        );

        let claude_raw =
            r#"{"mcpServers":{"imported_srv":{"command":"npx","env":{"IMP_TOK":"${IMP_TOK}"}}}}"#;
        fs::write(&claude_path, claude_raw).unwrap();
        fs::set_permissions(&claude_path, fs::Permissions::from_mode(0o600)).unwrap();
        out.clear();
        let mut import_err = Vec::new();
        execute_with_env(
            &Action::Import {
                from: ImportFrom::Claude,
                dry_run: false,
                overwrite: false,
            },
            &config_path,
            Some(&claude_path),
            None,
            &empty_env,
            None,
            &mut out,
            &mut import_err,
        )
        .unwrap();
        let import_stderr = String::from_utf8(import_err).unwrap();
        assert!(import_stderr.contains("IMP_TOK"), "{import_stderr}");

        let ok_config = dir.path().join("ok.toml");
        out.clear();
        let mut ok_err = Vec::new();
        execute_with_env(
            &Action::Add {
                name: "clean".to_owned(),
                command: Some("npx".to_owned()),
                arg: Vec::new(),
                env: vec!["OK_TOK=${OK_TOK}".to_owned()],
                url: None,
                header: Vec::new(),
                allow: vec![StartHarness::Claude, StartHarness::Codex],
                deny: Vec::new(),
                disabled: false,
            },
            &ok_config,
            None,
            None,
            &|name| (name == "OK_TOK").then(|| "value".to_owned()),
            None,
            &mut out,
            &mut ok_err,
        )
        .unwrap();
        assert_eq!(ok_err, b"");
        out.clear();
        execute_with_env(
            &Action::Check {
                project: None,
                json: false,
            },
            &ok_config,
            None,
            None,
            &|name| (name == "OK_TOK").then(|| "value".to_owned()),
            None,
            &mut out,
            &mut ok_err,
        )
        .unwrap();
        assert!(String::from_utf8(out).unwrap().contains("0 error(s)"));
    }

    #[test]
    fn check_fails_on_a_config_that_drops_a_server() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        for (config, said) in [
            ("[mcp.servers.github\n", "it did not parse"),
            (
                "[mcp.servers.github]\nargs = [\"-y\"]\n",
                "mcp.servers.github",
            ),
        ] {
            fs::write(&config_path, config).unwrap();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let checked = execute(
                &Action::Check {
                    project: None,
                    json: false,
                },
                &config_path,
                None,
                None,
                &mut out,
                &mut err,
            );
            let why = checked.expect_err("a dropped server fails the check");
            assert!(why.contains("1 config.toml problem(s)"), "{why}");
            let stderr = String::from_utf8(err).unwrap();
            assert!(stderr.contains(said), "{stderr}");
        }
    }

    #[test]
    fn add_warns_only_of_harnesses_the_defaults_allow() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        fs::write(
            &config_path,
            "[mcp.defaults]\ndeny_harnesses = [\"codex\"]\n",
        )
        .unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        execute(
            &Action::Add {
                name: "my.dotted".to_owned(),
                command: Some("npx".to_owned()),
                arg: Vec::new(),
                env: Vec::new(),
                url: None,
                header: Vec::new(),
                allow: Vec::new(),
                deny: Vec::new(),
                disabled: false,
            },
            &config_path,
            None,
            None,
            &mut out,
            &mut err,
        )
        .unwrap();
        assert_eq!(String::from_utf8(err).unwrap(), "");
    }
}
