use std::path::Path;
use std::process::{Command as Process, ExitCode, Stdio};
use std::str::FromStr;

use clap::Subcommand;
use lune_protocol::forwards::{BindAddress, FORWARDS_MAX, ForwardSpec, Port, RemoteHost};
use luned::api::close_forward_request::{All, ByPort, Target};
use luned::api::remote::Reached;
use luned::api::{
    CloseForwardRequest, ListForwardsRequest, ListListeningPortsRequest, On, OpenForwardRequest,
};
use luned::forwards::ForwardEntry;
use luned::log::causes;
use luned::ports::ParsedListeningPort;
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

pub fn run(action: &Action, folder: &Path) -> ExitCode {
    let tasks = luned::tasks::shared();
    let daemon = match tasks.block_on(daemon::running(folder)) {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };
    let result = match action {
        Action::Open {
            args,
            port,
            bind,
            host,
            url_only,
        } => tasks.block_on(open(daemon, args, *port, *bind, host.as_ref(), *url_only)),
        Action::Ls { machine } => tasks.block_on(list(daemon, machine.as_ref())),
        Action::Ports { machine } => tasks.block_on(ports(daemon, machine.as_ref())),
        Action::Close { target, machine } => {
            tasks.block_on(close(daemon, *target, machine.as_ref()))
        }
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
    args: &[String],
    port_override: Option<Port>,
    bind_address: Option<BindAddress>,
    host_override: Option<&RemoteHost>,
    url_only: bool,
) -> Result<(), String> {
    let (destination, raw_target) = match args {
        [only] => (sole_remote(&daemon).await?, only.as_str()),
        [machine, target] => {
            let destination: Destination = machine.parse()?;
            (destination, target.as_str())
        }
        _ => return Err("usage: lune forward open [machine] <port>".to_owned()),
    };
    let spec = ForwardSpec::parse(raw_target)?;
    let local_port = port_override.or(spec.local_port);
    let remote_host = host_override.unwrap_or(&spec.remote_host);
    let request = OpenForwardRequest {
        destination: destination.as_str().to_owned(),
        remote_port: spec.remote_port.to_api(),
        remote_host: Some(remote_host.as_str().to_owned()),
        local_port: local_port.map(Port::to_api),
        bind_address: bind_address.map(|addr| addr.to_string()),
        process_name: None,
        terminal: None,
    };
    let response = daemon
        .open_forward(luned::ANSWER, request)
        .await
        .map_err(|error| causes(&error))?;
    let raw = response
        .forward
        .as_ref()
        .ok_or_else(|| "luned returned no forward details".to_owned())?;
    let forward = ForwardEntry::parse_api(raw)?;
    let url = spec.format_url(forward.bind_address, forward.local_port);
    println!("{url}");
    if response.already_open {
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
            luned::ANSWER,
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
        .list_forwards(luned::ANSWER, ListForwardsRequest { destination: None })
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
                luned::ANSWER,
                ListListeningPortsRequest {
                    on: Some(On {
                        destination: destination.as_str().to_owned(),
                    }),
                },
            )
            .await
            .map_err(|error| format!("{destination}: {}", causes(&error)))?;
        let parsed = ParsedListeningPort::parse_list(&response.ports)
            .map_err(|why| format!("{destination}: {why}"))?;
        for port in &parsed {
            printed_any = true;
            let forwarded = active.iter().find(|forward| {
                forward.destination == destination && forward.remote_port == port.port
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
    let destination = machine.map(|destination| destination.as_str().to_owned());
    let target = match target {
        CloseTargetArg::All => Target::All(All { destination }),
        CloseTargetArg::Port(port) => Target::ByPort(ByPort {
            destination,
            port: port.to_api(),
        }),
    };
    let response = daemon
        .close_forward(
            luned::ANSWER,
            CloseForwardRequest {
                target: Some(target),
            },
        )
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
        .snapshot(luned::ANSWER, LocalWatch::Client)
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

async fn reached_remotes(daemon: &Shared) -> Result<Vec<Destination>, String> {
    let host = daemon
        .snapshot(luned::ANSWER, LocalWatch::Client)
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
    match forward.process_name.as_deref() {
        Some(process_name) if !process_name.is_empty() => {
            format!(
                "{}  {url} -> {target}  ({process_name})",
                forward.destination
            )
        }
        _ => format!("{}  {url} -> {target}", forward.destination),
    }
}

fn format_port_row(
    destination: &Destination,
    port: &ParsedListeningPort,
    forwarded: Option<&ForwardEntry>,
) -> String {
    let where_in = port.location_label().unwrap_or_default();
    let process_name = port.process_name.as_deref().unwrap_or("-");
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

fn launch_browser(url: &str) -> Result<(), String> {
    assert_ne!(url, "");
    let child = Process::new(OPENER)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("{OPENER}: {error}"))?;
    drop(child);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::{NonZeroU32, NonZeroU64};

    use super::*;

    #[test]
    fn formats_active_and_listening_rows_and_parses_close_target_arg() {
        assert_eq!("all".parse::<CloseTargetArg>(), Ok(CloseTargetArg::All));
        assert_eq!("ALL".parse::<CloseTargetArg>(), Ok(CloseTargetArg::All));
        assert_eq!(
            "3000".parse::<CloseTargetArg>(),
            Ok(CloseTargetArg::Port(Port::new(3000).unwrap()))
        );
        assert!("0".parse::<CloseTargetArg>().is_err());
        assert!("bogus".parse::<CloseTargetArg>().is_err());

        let destination: Destination = "vps".parse().unwrap();
        let forward = ForwardEntry {
            id: NonZeroU64::new(1).unwrap(),
            destination: destination.clone(),
            bind_address: BindAddress::localhost(),
            local_port: Port::new(3000).unwrap(),
            remote_host: RemoteHost::localhost(),
            remote_port: Port::new(3000).unwrap(),
            process_name: Some("node".to_owned()),
            terminal: None,
        };
        assert_eq!(
            format_active_row(&forward),
            "vps  http://localhost:3000 -> :3000  (node)"
        );

        let port = ParsedListeningPort {
            port: Port::new(3000).unwrap(),
            bind_address: BindAddress::localhost(),
            pid: NonZeroU32::new(42).unwrap(),
            process_name: Some("node".to_owned()),
            terminal: None,
            project_name: Some("app".to_owned()),
            worktree_name: Some("main".to_owned()),
            terminal_name: None,
        };
        let line = format_port_row(&destination, &port, Some(&forward));
        assert!(line.contains("vps"));
        assert!(line.contains(":3000"));
        assert!(line.contains("app/main"));
        assert!(line.contains("http://localhost:3000"));
    }
}
