use std::path::Path;
use std::process::{Command as Process, ExitCode, Stdio};
use std::str::FromStr;

use clap::Subcommand;
use lune_protocol::forwards::{
    BindAddress, FORWARDS_MAX, ForwardSpec, ForwardUrl, Port, RemoteHost,
};
use luned::api::remote::Reached;
use luned::api::{ListForwardsRequest, ListListeningPortsRequest, On};
use luned::forwards::{CloseTarget, ForwardEntry, ForwardHealth, OpenSpec, OpenedForward};
use luned::log::causes;
use luned::ports::ListeningPort;
use luned::{Destination, HOSTS_MAX, LocalWatch, Shared};

use crate::daemon;
use crate::desktop;

const OPENER: &str = if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseTargetArg {
    All,
    Port(Port),
}

impl FromStr for CloseTargetArg {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let trimmed = text.trim();
        if trimmed.eq_ignore_ascii_case("all") {
            Ok(Self::All)
        } else {
            trimmed.parse::<Port>().map(Self::Port)
        }
    }
}

#[derive(Subcommand)]
pub enum Action {
    #[command(
        about = "Forward a port from a watched remote machine to this machine, print its local \
                 URL, and open it in the browser. Omit MACHINE when only one remote machine is \
                 watched"
    )]
    Open {
        #[arg(
            value_name = "ARG",
            num_args = 1..=2,
            help = "`<PORT>` (when one remote machine is watched) or `<MACHINE> <PORT>`. PORT \
                    may be `3000`, `8080:3000`, `host:3000`, or `http://localhost:3000`"
        )]
        args: Vec<String>,
        #[arg(
            short = 'p',
            long,
            value_name = "PORT",
            help = "Local port to bind (defaults to the remote port, falling back to a free port)"
        )]
        port: Option<Port>,
        #[arg(
            short = 'b',
            long,
            value_name = "ADDRESS",
            help = "Local address to bind (defaults to 127.0.0.1; `*` binds all interfaces)"
        )]
        bind: Option<BindAddress>,
        #[arg(
            long,
            value_name = "HOST",
            help = "Remote target host to connect to on the remote machine (defaults to 127.0.0.1)"
        )]
        host: Option<RemoteHost>,
        #[arg(long, help = "Print the local URL without opening the browser")]
        url_only: bool,
    },
    #[command(about = "List active port forwards managed by luned")]
    Ls {
        #[arg(
            short = 'm',
            long,
            value_name = "MACHINE",
            help = "Show only forwards for this remote machine"
        )]
        machine: Option<Destination>,
    },
    #[command(about = "List listening TCP ports detected inside remote terminals")]
    Ports {
        #[arg(
            value_name = "MACHINE",
            help = "Remote machine to inspect (defaults to all reached remote machines)"
        )]
        machine: Option<Destination>,
    },
    #[command(about = "Stop one or all active port forwards")]
    Close {
        #[arg(
            value_name = "PORT_OR_ALL",
            help = "A local or remote port number, or `all`"
        )]
        target: CloseTargetArg,
        #[arg(
            short = 'm',
            long,
            value_name = "MACHINE",
            help = "Limit closing to this remote machine"
        )]
        machine: Option<Destination>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OpenTargetArg {
    Single(ForwardSpec),
    OnMachine(Destination, ForwardSpec),
}

impl OpenTargetArg {
    fn parse(args: &[String]) -> Result<Self, String> {
        match args {
            [only] => Ok(Self::Single(ForwardSpec::parse(only)?)),
            [machine, target] => Ok(Self::OnMachine(
                machine.parse()?,
                ForwardSpec::parse(target)?,
            )),
            _ => Err("usage: lune forward open [machine] <port>".to_owned()),
        }
    }
}

enum ParsedAction<'a> {
    Open {
        target: OpenTargetArg,
        port: Option<Port>,
        bind: Option<BindAddress>,
        host: Option<&'a RemoteHost>,
        url_only: bool,
    },
    Ls {
        machine: Option<&'a Destination>,
    },
    Ports {
        machine: Option<&'a Destination>,
    },
    Close {
        target: CloseTargetArg,
        machine: Option<&'a Destination>,
    },
}

impl<'a> ParsedAction<'a> {
    fn parse(action: &'a Action) -> Result<Self, String> {
        match action {
            Action::Open {
                args,
                port,
                bind,
                host,
                url_only,
            } => Ok(Self::Open {
                target: OpenTargetArg::parse(args)?,
                port: *port,
                bind: *bind,
                host: host.as_ref(),
                url_only: *url_only,
            }),
            Action::Ls { machine } => Ok(Self::Ls {
                machine: machine.as_ref(),
            }),
            Action::Ports { machine } => Ok(Self::Ports {
                machine: machine.as_ref(),
            }),
            Action::Close { target, machine } => Ok(Self::Close {
                target: *target,
                machine: machine.as_ref(),
            }),
        }
    }
}

pub fn run(action: &Action, folder: &Path) -> ExitCode {
    let parsed = match ParsedAction::parse(action) {
        Ok(parsed) => parsed,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    let result = match parsed {
        ParsedAction::Open {
            target,
            port,
            bind,
            host,
            url_only,
        } => tasks.block_on(open(daemon, target, port, bind, host, url_only)),
        ParsedAction::Ls { machine } => tasks.block_on(list(daemon, machine)),
        ParsedAction::Ports { machine } => tasks.block_on(ports(daemon, machine)),
        ParsedAction::Close { target, machine } => tasks.block_on(close(daemon, target, machine)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("lune: {why}");
            ExitCode::FAILURE
        }
    }
}

async fn open(
    daemon: Shared,
    target: OpenTargetArg,
    port_override: Option<Port>,
    bind_address: Option<BindAddress>,
    host_override: Option<&RemoteHost>,
    url_only: bool,
) -> Result<(), String> {
    let (destination, spec) = match target {
        OpenTargetArg::Single(spec) => (sole_remote(&daemon).await?, spec),
        OpenTargetArg::OnMachine(destination, spec) => (destination, spec),
    };
    let local_port = port_override.or(spec.local_port);
    let remote_host = host_override
        .cloned()
        .unwrap_or_else(|| spec.remote_host.clone());
    let request = OpenSpec {
        destination: destination.clone(),
        remote_host,
        remote_port: spec.remote_port,
        local_port,
        bind_address: bind_address.unwrap_or_else(BindAddress::localhost),
        process_name: None,
        terminal: None,
    }
    .to_api();
    let response = daemon
        .open_forward(daemon::ASKING, request)
        .await
        .map_err(|error| causes(&error))?;
    let opened = OpenedForward::parse_api(&response)?;
    let forward = &opened.entry;
    let url = spec.format_url(forward.bind_address, forward.local_port);
    println!("{url}");
    if opened.already_open {
        eprintln!(
            "lune: already forwarded {destination}:{} -> {}:{}",
            forward.remote_port, forward.bind_address, forward.local_port
        );
    }
    if !url_only {
        if desktop::elsewhere() {
            eprintln!("lune: running over ssh; open {url} on your local machine");
        } else if let Err(why) = launch_browser(&url) {
            eprintln!("lune: {why}");
        }
    }
    Ok(())
}

async fn list(daemon: Shared, machine: Option<&Destination>) -> Result<(), String> {
    let response = daemon
        .list_forwards(
            daemon::ASKING,
            ListForwardsRequest {
                destination: machine.map(|destination| destination.as_str().to_owned()),
            },
        )
        .await
        .map_err(|error| causes(&error))?;
    if response.forwards.len() > FORWARDS_MAX {
        eprintln!(
            "lune: showing first {FORWARDS_MAX} of {} active forwards",
            response.forwards.len()
        );
    }
    let forwards: Vec<ForwardEntry> = response
        .forwards
        .iter()
        .take(FORWARDS_MAX)
        .map(ForwardEntry::parse_api)
        .collect::<Result<Vec<_>, _>>()?;
    assert!(forwards.len() <= FORWARDS_MAX);
    if forwards.is_empty() {
        println!("no active forwards");
        return Ok(());
    }
    for forward in &forwards {
        println!("{}", format_active_row(forward));
    }
    Ok(())
}

async fn ports(daemon: Shared, machine: Option<&Destination>) -> Result<(), String> {
    let destinations = match machine {
        Some(destination) => vec![destination.clone()],
        None => reached_remotes(&daemon).await?,
    };
    if destinations.is_empty() {
        println!("no reached remote machines");
        return Ok(());
    }
    assert!(destinations.len() <= HOSTS_MAX);
    let active_response = daemon
        .list_forwards(daemon::ASKING, ListForwardsRequest { destination: None })
        .await
        .map_err(|error| causes(&error))?;
    if active_response.forwards.len() > FORWARDS_MAX {
        eprintln!(
            "lune: showing first {FORWARDS_MAX} of {} active forwards",
            active_response.forwards.len()
        );
    }
    let active: Vec<ForwardEntry> = active_response
        .forwards
        .iter()
        .take(FORWARDS_MAX)
        .map(ForwardEntry::parse_api)
        .collect::<Result<Vec<_>, _>>()?;
    assert!(active.len() <= FORWARDS_MAX);
    let mut printed_any = false;
    for destination in destinations {
        let response = daemon
            .list_listening_ports(
                daemon::ASKING,
                ListListeningPortsRequest {
                    on: Some(On {
                        destination: destination.as_str().to_owned(),
                    }),
                },
            )
            .await
            .map_err(|error| format!("{destination}: {}", causes(&error)))?;
        let parsed = ListeningPort::parse_list(&response.ports)
            .map_err(|why| format!("{destination}: {why}"))?;
        for port in &parsed {
            printed_any = true;
            let target_host = port.bind_address.remote_host();
            let forwarded = active.iter().find(|forward| {
                forward.destination == destination
                    && forward.remote_host == target_host
                    && forward.remote_port == port.port
            });
            println!("{}", format_port_row(&destination, port, forwarded));
        }
    }
    if !printed_any {
        println!("no listening ports found");
    }
    Ok(())
}

async fn close(
    daemon: Shared,
    target: CloseTargetArg,
    machine: Option<&Destination>,
) -> Result<(), String> {
    let destination = machine.cloned();
    let close_target = match target {
        CloseTargetArg::All => CloseTarget::All { destination },
        CloseTargetArg::Port(port) => CloseTarget::ByPort { destination, port },
    };
    let response = daemon
        .close_forward(daemon::ASKING, close_target.to_api())
        .await
        .map_err(|error| causes(&error))?;
    match response.closed {
        0 => Err("no matching active forward".to_owned()),
        1 => {
            println!("closed 1 forward");
            Ok(())
        }
        closed => {
            println!("closed {closed} forwards");
            Ok(())
        }
    }
}

async fn sole_remote(daemon: &Shared) -> Result<Destination, String> {
    let remotes = remote_destinations(daemon).await?;
    match remotes.as_slice() {
        [] => Err("no remote machine is watched (run `lune ssh <host>` first)".to_owned()),
        [only] => Ok(only.clone()),
        many => {
            let names: Vec<&str> = many.iter().map(Destination::as_str).collect();
            Err(format!(
                "multiple remote machines are watched ({}); name one: `lune forward open <machine> <port>`",
                names.join(", ")
            ))
        }
    }
}

async fn remote_destinations(daemon: &Shared) -> Result<Vec<Destination>, String> {
    let host = daemon
        .snapshot(daemon::ASKING, LocalWatch::Client)
        .await
        .map_err(|error| causes(&error))?
        .into_host();
    let remotes: Vec<Destination> = host
        .remotes
        .into_iter()
        .filter(|remote| !matches!(remote.reached, Some(Reached::Here(()))))
        .take(HOSTS_MAX)
        .map(|remote| remote.destination.parse::<Destination>())
        .collect::<Result<Vec<_>, _>>()?;
    assert!(remotes.len() <= HOSTS_MAX);
    Ok(remotes)
}

pub(crate) async fn reached_remotes(daemon: &Shared) -> Result<Vec<Destination>, String> {
    let host = daemon
        .snapshot(daemon::ASKING, LocalWatch::Client)
        .await
        .map_err(|error| causes(&error))?
        .into_host();
    let remotes: Vec<Destination> = host
        .remotes
        .into_iter()
        .filter(|remote| matches!(remote.reached, Some(Reached::Host(_))))
        .take(HOSTS_MAX)
        .map(|remote| remote.destination.parse::<Destination>())
        .collect::<Result<Vec<_>, _>>()?;
    assert!(remotes.len() <= HOSTS_MAX);
    Ok(remotes)
}

fn format_active_row(forward: &ForwardEntry) -> String {
    let url = forward.url();
    let target = forward.remote_label();
    let base = match forward.process_name.as_ref() {
        Some(process_name) => {
            format!(
                "{}  {url} -> {target}  ({process_name})",
                forward.destination
            )
        }
        None => format!("{}  {url} -> {target}", forward.destination),
    };
    match &forward.health {
        ForwardHealth::Healthy => base,
        ForwardHealth::Disconnected(reason) => match reason {
            Some(why) => format!("{base}  [disconnected: {why}]"),
            None => format!("{base}  [disconnected]"),
        },
        ForwardHealth::Error(reason) => match reason {
            Some(why) => format!("{base}  [error: {why}]"),
            None => format!("{base}  [error]"),
        },
    }
}

fn format_port_row(
    destination: &Destination,
    port: &ListeningPort,
    forwarded: Option<&ForwardEntry>,
) -> String {
    let where_in = port.location_label().unwrap_or_default();
    let process_name = port
        .process_name
        .as_ref()
        .map_or("-", |label| label.as_str());
    let status = match forwarded {
        Some(forward) => format!("  ⇄ {}", forward.url()),
        None => String::new(),
    };
    if where_in.is_empty() {
        format!("{destination}  :{:<5}  {process_name}{status}", port.port)
    } else {
        format!(
            "{destination}  :{:<5}  {process_name:<12}  {where_in}{status}",
            port.port
        )
    }
}

fn launch_browser(url: &ForwardUrl) -> Result<(), String> {
    let mut opener = Process::new(OPENER);
    opener
        .arg(url.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = luned::program::spawn(&mut opener).map_err(|error| format!("{OPENER}: {error}"))?;
    drop(child);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use lune_domain::mux::{OwnMade, TerminalKey};
    use lune_protocol::forwards::{ForwardId, SafeLabel};
    use luned::ports::AgentPid;

    use super::*;

    #[test]
    fn formats_active_and_listening_rows_and_parses_cli_args() {
        assert_eq!("all".parse::<CloseTargetArg>(), Ok(CloseTargetArg::All));
        assert_eq!("ALL".parse::<CloseTargetArg>(), Ok(CloseTargetArg::All));
        assert_eq!(
            "3000".parse::<CloseTargetArg>(),
            Ok(CloseTargetArg::Port(Port::new(3000).unwrap()))
        );
        assert!("0".parse::<CloseTargetArg>().is_err());
        assert!("bogus".parse::<CloseTargetArg>().is_err());

        assert!(OpenTargetArg::parse(&["3000".to_owned()]).is_ok());
        assert!(OpenTargetArg::parse(&["vps".to_owned(), "8080:3000".to_owned()]).is_ok());
        assert!(OpenTargetArg::parse(&["vps".to_owned(), "bogus".to_owned()]).is_err());
        assert!(OpenTargetArg::parse(&["-bad".to_owned(), "3000".to_owned()]).is_err());

        let destination: Destination = "vps".parse().unwrap();
        let forward = ForwardEntry {
            id: ForwardId::new(1).unwrap(),
            destination: destination.clone(),
            bind_address: BindAddress::localhost(),
            local_port: Port::new(3000).unwrap(),
            remote_host: RemoteHost::localhost(),
            remote_port: Port::new(3000).unwrap(),
            process_name: SafeLabel::clean("node"),
            terminal: None,
            health: ForwardHealth::Healthy,
        };
        assert_eq!(
            format_active_row(&forward),
            "vps  http://localhost:3000 -> :3000  (node)"
        );

        let disconnected = ForwardEntry {
            health: ForwardHealth::Disconnected(luned::forwards::ForwardReason::clean(
                "tunnel stream closed",
            )),
            ..forward.clone()
        };
        assert_eq!(
            format_active_row(&disconnected),
            "vps  http://localhost:3000 -> :3000  (node)  [disconnected: tunnel stream closed]"
        );

        let errored = ForwardEntry {
            health: ForwardHealth::Error(luned::forwards::ForwardReason::clean(
                "connection refused",
            )),
            ..forward.clone()
        };
        assert_eq!(
            format_active_row(&errored),
            "vps  http://localhost:3000 -> :3000  (node)  [error: connection refused]"
        );

        let port = ListeningPort {
            port: Port::new(3000).unwrap(),
            bind_address: BindAddress::localhost(),
            pid: AgentPid::new(42).unwrap(),
            process_name: SafeLabel::clean("node"),
            terminal: TerminalKey {
                id: NonZeroU32::new(7).unwrap(),
                made: OwnMade::from_nanos(1),
            },
            project_name: SafeLabel::clean("app"),
            worktree_name: SafeLabel::clean("main"),
            terminal_name: None,
        };
        let line = format_port_row(&destination, &port, Some(&forward));
        assert!(line.contains("vps"));
        assert!(line.contains(":3000"));
        assert!(line.contains("app/main"));
        assert!(line.contains("http://localhost:3000"));
    }
}
