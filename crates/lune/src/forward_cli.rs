use std::future::Future;
use std::path::Path;
use std::process::{Command as Process, ExitCode, Stdio};
use std::str::FromStr;

use clap::Subcommand;
use lune_protocol::forwards::{
    BindAddress, FORWARDS_MAX, ForwardSpec, ForwardUrl, Port, RemoteHost,
};
use luned::api::remote::Reached;
use luned::api::{
    ListForwardsRequest, ListForwardsResponse, ListListeningPortsRequest,
    ListListeningPortsResponse, On,
};
use luned::forwards::{CloseTarget, ForwardEntry, ForwardHealth, OpenSpec, OpenedForward};
use luned::log::causes;
use luned::ports::ListeningPort;
use luned::{Destination, HOSTS_MAX, LocalWatch, Shared};
use tokio::task::{JoinError, JoinSet};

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

struct PortsSnapshot {
    active_total: usize,
    active: Vec<ForwardEntry>,
    by_destination: Vec<(Destination, Vec<ListeningPort>)>,
}

enum PortsFetch {
    Forwards(Result<ListForwardsResponse, String>),
    ListeningPorts {
        index: usize,
        destination: Destination,
        result: Result<ListListeningPortsResponse, String>,
    },
}

struct RenderedPorts {
    warning: Option<String>,
    lines: Vec<String>,
}

fn format_join_error(error: &JoinError) -> String {
    if error.is_cancelled() {
        "port query task was cancelled".to_owned()
    } else {
        format!("port query task failed: {error}")
    }
}

async fn fetch_ports<F, FutF, P, FutP>(
    destinations: Vec<Destination>,
    list_forwards: F,
    mut list_listening_ports: P,
) -> Result<PortsSnapshot, String>
where
    F: FnOnce() -> FutF,
    FutF: Future<Output = Result<ListForwardsResponse, String>> + Send + 'static,
    P: FnMut(Destination) -> FutP,
    FutP: Future<Output = Result<ListListeningPortsResponse, String>> + Send + 'static,
{
    assert!(destinations.len() <= HOSTS_MAX);
    let mut tasks = JoinSet::new();
    let forwards_future = list_forwards();
    tasks.spawn(async move { PortsFetch::Forwards(forwards_future.await) });
    for (index, destination) in destinations.iter().cloned().enumerate() {
        let ports_future = list_listening_ports(destination.clone());
        tasks.spawn(async move {
            let result = ports_future.await;
            PortsFetch::ListeningPorts {
                index,
                destination,
                result,
            }
        });
    }

    let mut active = None;
    let mut parsed_ports = vec![None; destinations.len()];

    while let Some(joined) = tasks.join_next().await {
        match joined.map_err(|error| format_join_error(&error))? {
            PortsFetch::Forwards(result) => {
                let response = result?;
                let active_total = response.forwards.len();
                let parsed: Vec<ForwardEntry> = response
                    .forwards
                    .iter()
                    .take(FORWARDS_MAX)
                    .map(ForwardEntry::parse_api)
                    .collect::<Result<Vec<_>, _>>()?;
                assert!(parsed.len() <= FORWARDS_MAX);
                let previous = active.replace((active_total, parsed));
                assert!(previous.is_none(), "list_forwards runs once");
            }
            PortsFetch::ListeningPorts {
                index,
                destination,
                result,
            } => {
                let response = result?;
                let parsed = ListeningPort::parse_list(&response.ports)
                    .map_err(|why| format!("{destination}: {why}"))?;
                let previous = parsed_ports[index].replace(parsed);
                assert!(previous.is_none(), "each destination is queried once");
            }
        }
    }

    let (active_total, active) =
        active.ok_or_else(|| "list_forwards task ended without a response".to_owned())?;
    let by_destination = destinations
        .into_iter()
        .zip(parsed_ports)
        .map(|(destination, ports)| {
            let ports = ports
                .ok_or_else(|| format!("{destination}: port query ended without a response"))?;
            Ok((destination, ports))
        })
        .collect::<Result<Vec<_>, String>>()?;

    Ok(PortsSnapshot {
        active_total,
        active,
        by_destination,
    })
}

fn render_ports(snapshot: &PortsSnapshot) -> RenderedPorts {
    let warning = (snapshot.active_total > FORWARDS_MAX).then(|| {
        format!(
            "lune: showing first {FORWARDS_MAX} of {} active forwards",
            snapshot.active_total
        )
    });
    let mut lines = Vec::new();
    for (destination, ports) in &snapshot.by_destination {
        for port in ports {
            let target_host = port.bind_address.remote_host();
            let forwarded = snapshot.active.iter().find(|forward| {
                forward.destination == *destination
                    && forward.remote_host == target_host
                    && forward.remote_port == port.port
            });
            lines.push(format_port_row(destination, port, forwarded));
        }
    }
    if lines.is_empty() {
        lines.push("no listening ports found".to_owned());
    }
    RenderedPorts { warning, lines }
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
    let forwards_daemon = daemon.clone();
    let snapshot = fetch_ports(
        destinations,
        move || async move {
            forwards_daemon
                .list_forwards(daemon::ASKING, ListForwardsRequest { destination: None })
                .await
                .map_err(|error| causes(&error))
        },
        move |destination| {
            let ports_daemon = daemon.clone();
            async move {
                ports_daemon
                    .list_listening_ports(
                        daemon::ASKING,
                        ListListeningPortsRequest {
                            on: Some(On {
                                destination: destination.as_str().to_owned(),
                            }),
                        },
                    )
                    .await
                    .map_err(|error| format!("{destination}: {}", causes(&error)))
            }
        },
    )
    .await?;
    let rendered = render_ports(&snapshot);
    if let Some(warning) = rendered.warning {
        eprintln!("{warning}");
    }
    for line in rendered.lines {
        println!("{line}");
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use lune_domain::mux::{OwnMade, TerminalKey};
    use lune_protocol::forwards::{ForwardId, SafeLabel};
    use luned::ports::AgentPid;
    use tokio::sync::Notify;

    use super::*;

    fn destination(name: &str) -> Destination {
        name.parse().unwrap()
    }

    fn sample_port(port: u16, process: &str) -> ListeningPort {
        ListeningPort {
            port: Port::new(port).unwrap(),
            bind_address: BindAddress::localhost(),
            pid: AgentPid::new(42).unwrap(),
            process_name: SafeLabel::clean(process),
            terminal: TerminalKey {
                id: NonZeroU32::new(7).unwrap(),
                made: OwnMade::from_nanos(1),
            },
            project_name: SafeLabel::clean("app"),
            worktree_name: SafeLabel::clean("main"),
            terminal_name: None,
        }
    }

    fn sample_forward(id: u64, host: &str, remote_port: u16, local_port: u16) -> ForwardEntry {
        ForwardEntry {
            id: ForwardId::new(id).unwrap(),
            destination: destination(host),
            bind_address: BindAddress::localhost(),
            local_port: Port::new(local_port).unwrap(),
            remote_host: RemoteHost::localhost(),
            remote_port: Port::new(remote_port).unwrap(),
            process_name: SafeLabel::clean("node"),
            terminal: None,
            health: ForwardHealth::Healthy,
        }
    }

    struct CancelGuard {
        dropped: Arc<AtomicBool>,
        notify: Arc<Notify>,
    }

    impl Drop for CancelGuard {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
            self.notify.notify_waiters();
        }
    }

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
        let forward = sample_forward(1, "vps", 3000, 3000);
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

        let port = sample_port(3000, "node");
        let line = format_port_row(&destination, &port, Some(&forward));
        assert!(line.contains("vps"));
        assert!(line.contains(":3000"));
        assert!(line.contains("app/main"));
        assert!(line.contains("http://localhost:3000"));
    }

    #[test]
    fn fetch_ports_runs_concurrently_and_preserves_destination_order() {
        luned::tasks::shared().block_on(async {
            let destinations = vec![
                destination("alpha"),
                destination("beta"),
                destination("gamma"),
                destination("delta"),
            ];
            let active_in_flight = Arc::new(AtomicUsize::new(0));
            let peak_in_flight = Arc::new(AtomicUsize::new(0));
            let forwards_started = Arc::new(Notify::new());
            let ports_started = Arc::new(Notify::new());
            let per_call_delay = Duration::from_millis(80);
            let started_at = Instant::now();

            let active_in_flight_f = Arc::clone(&active_in_flight);
            let peak_in_flight_f = Arc::clone(&peak_in_flight);
            let peak_in_flight_p = Arc::clone(&peak_in_flight);
            let forwards_started_f = Arc::clone(&forwards_started);
            let ports_started_f = Arc::clone(&ports_started);

            let snapshot = lune_waits::awaited(
                "concurrent ports fetch completes in one wave",
                fetch_ports(
                    destinations,
                    move || async move {
                        let current = active_in_flight_f.fetch_add(1, Ordering::SeqCst) + 1;
                        peak_in_flight_f.fetch_max(current, Ordering::SeqCst);
                        forwards_started_f.notify_one();
                        ports_started_f.notified().await;
                        tokio::time::sleep(per_call_delay).await;
                        active_in_flight_f.fetch_sub(1, Ordering::SeqCst);
                        Ok(ListForwardsResponse {
                            forwards: vec![sample_forward(1, "beta", 4000, 14000).to_api()],
                        })
                    },
                    move |host| {
                        let active_in_flight = Arc::clone(&active_in_flight);
                        let peak_in_flight = Arc::clone(&peak_in_flight_p);
                        let forwards_started = Arc::clone(&forwards_started);
                        let ports_started = Arc::clone(&ports_started);
                        async move {
                            let current = active_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                            peak_in_flight.fetch_max(current, Ordering::SeqCst);
                            if host.as_str() == "alpha" {
                                ports_started.notify_one();
                                forwards_started.notified().await;
                            }
                            let delay = match host.as_str() {
                                "alpha" => Duration::from_millis(120),
                                "beta" => Duration::from_millis(90),
                                "gamma" => Duration::from_millis(60),
                                _ => Duration::from_millis(30),
                            };
                            tokio::time::sleep(delay).await;
                            active_in_flight.fetch_sub(1, Ordering::SeqCst);
                            let port_number = match host.as_str() {
                                "alpha" => 3000,
                                "beta" => 4000,
                                "gamma" => 5000,
                                _ => 6000,
                            };
                            Ok(ListListeningPortsResponse {
                                ports: vec![sample_port(port_number, host.as_str()).to_api()],
                            })
                        }
                    },
                ),
            )
            .await
            .unwrap();

            let elapsed = started_at.elapsed();
            assert!(
                elapsed < Duration::from_millis(320),
                "expected parallel wave near one round-trip, got {elapsed:?}"
            );
            assert!(
                peak_in_flight.load(Ordering::SeqCst) >= 2,
                "expected concurrent in-flight RPCs"
            );

            let rendered = render_ports(&snapshot);
            assert!(rendered.warning.is_none());
            assert_eq!(rendered.lines.len(), 4);
            assert!(rendered.lines[0].starts_with("alpha  :3000"));
            assert!(rendered.lines[1].starts_with("beta  :4000"));
            assert!(rendered.lines[1].contains("http://localhost:14000"));
            assert!(rendered.lines[2].starts_with("gamma  :5000"));
            assert!(rendered.lines[3].starts_with("delta  :6000"));
        });
    }

    #[test]
    fn fetch_ports_aborts_pending_tasks_on_host_error() {
        luned::tasks::shared().block_on(async {
            let destinations = vec![destination("fast-err"), destination("stalled")];
            let stalled_started = Arc::new(Notify::new());
            let forwards_started = Arc::new(Notify::new());
            let stalled_dropped = Arc::new(AtomicBool::new(false));
            let stalled_notify = Arc::new(Notify::new());
            let forwards_dropped = Arc::new(AtomicBool::new(false));
            let forwards_notify = Arc::new(Notify::new());
            let started_at = Instant::now();

            let forwards_started_f = Arc::clone(&forwards_started);
            let forwards_dropped_f = Arc::clone(&forwards_dropped);
            let forwards_notify_f = Arc::clone(&forwards_notify);
            let stalled_started_p = Arc::clone(&stalled_started);
            let forwards_started_p = Arc::clone(&forwards_started);
            let stalled_dropped_p = Arc::clone(&stalled_dropped);
            let stalled_notify_p = Arc::clone(&stalled_notify);

            let error = lune_waits::awaited(
                "host error cancels stalled tasks",
                fetch_ports(
                    destinations,
                    move || async move {
                        let _guard = CancelGuard {
                            dropped: forwards_dropped_f,
                            notify: forwards_notify_f,
                        };
                        forwards_started_f.notify_one();
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        Ok(ListForwardsResponse { forwards: vec![] })
                    },
                    move |host| {
                        let stalled_started = Arc::clone(&stalled_started_p);
                        let forwards_started = Arc::clone(&forwards_started_p);
                        let stalled_dropped = Arc::clone(&stalled_dropped_p);
                        let stalled_notify = Arc::clone(&stalled_notify_p);
                        async move {
                            if host.as_str() == "fast-err" {
                                stalled_started.notified().await;
                                forwards_started.notified().await;
                                Err(format!("{host}: connection refused"))
                            } else {
                                let _guard = CancelGuard {
                                    dropped: stalled_dropped,
                                    notify: stalled_notify,
                                };
                                stalled_started.notify_one();
                                tokio::time::sleep(Duration::from_secs(30)).await;
                                Ok(ListListeningPortsResponse { ports: vec![] })
                            }
                        }
                    },
                ),
            )
            .await
            .err()
            .unwrap();

            assert_eq!(error, "fast-err: connection refused");
            assert!(
                started_at.elapsed() < Duration::from_secs(2),
                "expected fail-fast return without waiting for stalled host"
            );

            lune_waits::awaited("stalled host task aborted on JoinSet drop", async {
                while !stalled_dropped.load(Ordering::SeqCst) {
                    stalled_notify.notified().await;
                }
            })
            .await;
            lune_waits::awaited("stalled forwards task aborted on JoinSet drop", async {
                while !forwards_dropped.load(Ordering::SeqCst) {
                    forwards_notify.notified().await;
                }
            })
            .await;
        });
    }

    #[test]
    fn fetch_ports_aborts_pending_hosts_on_forwards_error_and_formats_parse_errors() {
        luned::tasks::shared().block_on(async {
            let stalled_started = Arc::new(Notify::new());
            let stalled_dropped = Arc::new(AtomicBool::new(false));
            let stalled_notify = Arc::new(Notify::new());
            let stalled_started_f = Arc::clone(&stalled_started);
            let stalled_started_p = Arc::clone(&stalled_started);
            let stalled_dropped_p = Arc::clone(&stalled_dropped);
            let stalled_notify_p = Arc::clone(&stalled_notify);

            let error = lune_waits::awaited(
                "list_forwards error cancels stalled host",
                fetch_ports(
                    vec![destination("stalled")],
                    move || async move {
                        stalled_started_f.notified().await;
                        Err("daemon unavailable".to_owned())
                    },
                    move |_| {
                        let stalled_started = Arc::clone(&stalled_started_p);
                        let stalled_dropped = Arc::clone(&stalled_dropped_p);
                        let stalled_notify = Arc::clone(&stalled_notify_p);
                        async move {
                            let _guard = CancelGuard {
                                dropped: stalled_dropped,
                                notify: stalled_notify,
                            };
                            stalled_started.notify_one();
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            Ok(ListListeningPortsResponse { ports: vec![] })
                        }
                    },
                ),
            )
            .await
            .err()
            .unwrap();

            assert_eq!(error, "daemon unavailable");
            lune_waits::awaited("stalled host task aborted after forwards error", async {
                while !stalled_dropped.load(Ordering::SeqCst) {
                    stalled_notify.notified().await;
                }
            })
            .await;

            let parse_error = fetch_ports(
                vec![destination("bad-host")],
                || async { Ok(ListForwardsResponse { forwards: vec![] }) },
                |_| async {
                    Ok(ListListeningPortsResponse {
                        ports: vec![luned::api::ListeningPort {
                            port: 0,
                            bind_address: "127.0.0.1".to_owned(),
                            pid: 42,
                            process_name: None,
                            terminal: None,
                            project_name: None,
                            worktree_name: None,
                            terminal_name: None,
                        }],
                    })
                },
            )
            .await
            .err()
            .unwrap();
            assert!(
                parse_error.starts_with("bad-host: "),
                "expected destination prefix, got {parse_error}"
            );
        });
    }

    #[test]
    fn render_ports_handles_empty_results_and_forwards_max_warning() {
        luned::tasks::shared().block_on(async {
            let forwards = (1..=(FORWARDS_MAX + 2))
                .map(|index| {
                    sample_forward(
                        index as u64,
                        "vps",
                        3000 + index as u16,
                        4000 + index as u16,
                    )
                    .to_api()
                })
                .collect();

            let snapshot = fetch_ports(
                vec![destination("alpha"), destination("beta")],
                move || async move { Ok(ListForwardsResponse { forwards }) },
                |_| async { Ok(ListListeningPortsResponse { ports: vec![] }) },
            )
            .await
            .unwrap();

            let rendered = render_ports(&snapshot);
            assert_eq!(
                rendered.warning.as_deref(),
                Some("lune: showing first 32 of 34 active forwards")
            );
            assert_eq!(rendered.lines, vec!["no listening ports found".to_owned()]);
        });
    }
}
