use std::future::Future;
use std::io::{self, Write as _};
use std::num::NonZeroUsize;
use std::path::Path;
use std::process::{Command as Process, ExitCode, Stdio};
use std::str::FromStr;

use clap::Subcommand;
use lune_protocol::forwards::{BindAddress, ForwardSpec, ForwardUrl, Port, RemoteHost};
use luned::api::remote::Reached;
use luned::api::{ListForwardsRequest, ListListeningPortsRequest, On};
use luned::forwards::{CloseTarget, ForwardEntry, ForwardHealth, OpenSpec, OpenedForward};
use luned::log::causes;
use luned::ports::ListeningPort;
use luned::{ASKED_MAX, Destination, HOSTS_MAX, LocalWatch, Shared};
use tokio::task::JoinSet;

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
        } => tasks
            .block_on(open(daemon, target, port, bind, host, url_only))
            .map(|()| ExitCode::SUCCESS),
        ParsedAction::Ls { machine } => tasks
            .block_on(list(daemon, machine))
            .map(|()| ExitCode::SUCCESS),
        ParsedAction::Ports { machine } => tasks.block_on(ports(daemon, machine)),
        ParsedAction::Close { target, machine } => tasks
            .block_on(close(daemon, target, machine))
            .map(|()| ExitCode::SUCCESS),
    };
    match result {
        Ok(code) => code,
        Err(why) => {
            if let Err(error) = writeln!(io::stderr().lock(), "lune: {why}") {
                luned::log::say(&format!("writing forward error: {error}"));
            }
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
    let forwards = ActiveForwards::parse_api(&response.forwards)?;
    if let Some(warning) = forwards.truncation_warning() {
        eprintln!("{warning}");
    }
    if forwards.entries().is_empty() {
        println!("no active forwards");
        return Ok(());
    }
    for forward in forwards.entries() {
        println!("{}", format_active_row(forward));
    }
    Ok(())
}

const ASKED_LIMIT: NonZeroUsize = NonZeroUsize::new(ASKED_MAX).expect("ASKED_MAX is positive");

mod active_forwards {
    use std::num::NonZeroUsize;

    use lune_protocol::forwards::FORWARDS_MAX;
    use luned::api::ActiveForward;
    use luned::forwards::ForwardEntry;

    pub(super) struct ActiveForwards {
        entries: Vec<ForwardEntry>,
        omitted: Option<NonZeroUsize>,
    }

    impl ActiveForwards {
        pub(super) fn parse_api(raw: &[ActiveForward]) -> Result<Self, String> {
            let entries: Vec<ForwardEntry> = raw
                .iter()
                .take(FORWARDS_MAX)
                .map(ForwardEntry::parse_api)
                .collect::<Result<Vec<_>, _>>()?;
            let omitted = NonZeroUsize::new(raw.len().saturating_sub(FORWARDS_MAX));
            assert!(entries.len() <= FORWARDS_MAX);
            assert!(omitted.is_none() || entries.len() == FORWARDS_MAX);
            Ok(Self { entries, omitted })
        }

        pub(super) fn entries(&self) -> &[ForwardEntry] {
            &self.entries
        }

        pub(super) fn truncation_warning(&self) -> Option<String> {
            self.omitted.map(|extra| {
                let total = self.entries.len() + extra.get();
                format!("lune: showing first {FORWARDS_MAX} of {total} active forwards")
            })
        }
    }
}

mod targets {
    use luned::{Destination, HOSTS_MAX};

    pub(super) struct ReachedHosts(Vec<Destination>);

    pub(super) enum Destinations {
        Explicit(Destination),
        Reached(ReachedHosts),
    }

    impl Destinations {
        pub(super) fn from_reached(destinations: Vec<Destination>) -> Option<Self> {
            assert!(destinations.len() <= HOSTS_MAX);
            (!destinations.is_empty()).then_some(Self::Reached(ReachedHosts(destinations)))
        }

        pub(super) fn len(&self) -> usize {
            self.as_slice().len()
        }

        pub(super) fn as_slice(&self) -> &[Destination] {
            match self {
                Self::Explicit(destination) => std::slice::from_ref(destination),
                Self::Reached(ReachedHosts(destinations)) => destinations,
            }
        }

        pub(super) fn into_vec(self) -> Vec<Destination> {
            match self {
                Self::Explicit(destination) => vec![destination],
                Self::Reached(ReachedHosts(destinations)) => destinations,
            }
        }
    }
}

use active_forwards::ActiveForwards;
use targets::Destinations;

struct PortsSnapshot {
    active: ActiveForwards,
    by_destination: Vec<(Destination, Result<Vec<ListeningPort>, String>)>,
}

enum PortsTask {
    Forwards,
    ListeningPorts(usize),
}

enum PortsFetch {
    Forwards(Result<ActiveForwards, String>),
    ListeningPorts {
        index: usize,
        result: Result<Vec<ListeningPort>, String>,
    },
}

async fn fetch_ports<F, FutF, P, FutP>(
    destinations: Destinations,
    in_flight_max: NonZeroUsize,
    list_forwards: F,
    mut list_listening_ports: P,
) -> Result<PortsSnapshot, String>
where
    F: FnOnce() -> FutF,
    FutF: Future<Output = Result<ActiveForwards, String>> + Send + 'static,
    P: FnMut(Destination) -> FutP,
    FutP: Future<Output = Result<Vec<ListeningPort>, String>> + Send + 'static,
{
    let limit = in_flight_max.get();
    let mut forwards_source = Some(list_forwards);
    let mut pending = std::iter::once(PortsTask::Forwards)
        .chain((0..destinations.len()).map(PortsTask::ListeningPorts));
    let mut in_flight = JoinSet::new();

    let mut spawn_task = |in_flight: &mut JoinSet<PortsFetch>, task: PortsTask| match task {
        PortsTask::Forwards => {
            let future = forwards_source
                .take()
                .expect("list_forwards is spawned once")();
            in_flight.spawn(async move { PortsFetch::Forwards(future.await) });
        }
        PortsTask::ListeningPorts(index) => {
            let destination = destinations.as_slice()[index].clone();
            let future = list_listening_ports(destination);
            in_flight.spawn(async move {
                PortsFetch::ListeningPorts {
                    index,
                    result: future.await,
                }
            });
        }
    };

    for task in pending.by_ref().take(limit) {
        spawn_task(&mut in_flight, task);
    }

    let mut active = None;
    let mut parsed_ports = vec![None; destinations.len()];

    while let Some(joined) = in_flight.join_next().await {
        let fetched = joined.unwrap_or_else(|ended| {
            assert!(ended.is_panic(), "a port query task is never cancelled");
            std::panic::resume_unwind(ended.into_panic())
        });
        match fetched {
            PortsFetch::Forwards(result) => {
                let previous = active.replace(result?);
                assert!(previous.is_none(), "list_forwards runs once");
            }
            PortsFetch::ListeningPorts { index, result } => {
                if let (Destinations::Explicit(destination), Err(why)) = (&destinations, &result) {
                    return Err(format!("{destination}: {why}"));
                }
                let previous = parsed_ports[index].replace(result);
                assert!(previous.is_none(), "each destination is queried once");
            }
        }
        if let Some(next_task) = pending.next() {
            spawn_task(&mut in_flight, next_task);
        }
        assert!(in_flight.len() <= limit);
    }

    let active = active.expect("list_forwards query finished with an answer");
    let by_destination = destinations
        .into_vec()
        .into_iter()
        .zip(parsed_ports)
        .map(|(destination, ports)| {
            (
                destination,
                ports.expect("destination port query finished with an answer"),
            )
        })
        .collect();

    Ok(PortsSnapshot {
        active,
        by_destination,
    })
}

fn write_ports(
    snapshot: &PortsSnapshot,
    stdout: &mut impl io::Write,
    stderr: &mut impl io::Write,
) -> io::Result<ExitCode> {
    assert_ne!(snapshot.by_destination.len(), 0);
    assert!(snapshot.by_destination.len() <= HOSTS_MAX);
    if let Some(warning) = snapshot.active.truncation_warning() {
        writeln!(stderr, "{warning}")?;
    }
    let mut listings = Vec::with_capacity(snapshot.by_destination.len());
    for (destination, outcome) in &snapshot.by_destination {
        match outcome {
            Ok(ports) => listings.push((destination, ports)),
            Err(why) => writeln!(stderr, "lune: {destination}: {why}")?,
        }
    }
    if listings.is_empty() {
        return Ok(ExitCode::FAILURE);
    }
    if listings.iter().all(|(_, ports)| ports.is_empty()) {
        writeln!(stdout, "no listening ports found")?;
        return Ok(ExitCode::SUCCESS);
    }
    for (destination, ports) in listings {
        for port in ports {
            let target_host = port.bind_address.remote_host();
            let forwarded = snapshot.active.entries().iter().find(|forward| {
                forward.destination == *destination
                    && forward.remote_host == target_host
                    && forward.remote_port == port.port
            });
            writeln!(stdout, "{}", format_port_row(destination, port, forwarded))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn ports(daemon: Shared, machine: Option<&Destination>) -> Result<ExitCode, String> {
    let Some(destinations) = (match machine {
        Some(destination) => Some(Destinations::Explicit(destination.clone())),
        None => Destinations::from_reached(reached_remotes(&daemon).await?),
    }) else {
        writeln!(
            io::stdout().lock(),
            "no reached remote machines (run `lune ssh <host>` first)"
        )
        .map_err(|error| format!("writing listening ports: {error}"))?;
        return Ok(ExitCode::SUCCESS);
    };
    let forwards_daemon = daemon.clone();
    let snapshot = fetch_ports(
        destinations,
        ASKED_LIMIT,
        move || async move {
            let response = forwards_daemon
                .list_forwards(daemon::ASKING, ListForwardsRequest { destination: None })
                .await
                .map_err(|error| causes(&error))?;
            ActiveForwards::parse_api(&response.forwards)
        },
        move |destination| {
            let ports_daemon = daemon.clone();
            async move {
                let response = ports_daemon
                    .list_listening_ports(
                        daemon::ASKING,
                        ListListeningPortsRequest {
                            on: Some(On {
                                destination: destination.as_str().to_owned(),
                            }),
                        },
                    )
                    .await
                    .map_err(|error| causes(&error))?;
                ListeningPort::parse_list(&response.ports)
            }
        },
    )
    .await?;
    write_ports(
        &snapshot,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    )
    .map_err(|error| format!("writing listening ports: {error}"))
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

    use lune_domain::mux::{OwnMade, TerminalKey};
    use lune_protocol::forwards::{FORWARDS_MAX, ForwardId, SafeLabel};
    use luned::ports::AgentPid;
    use tokio::sync::Barrier;

    use super::*;

    fn destination(name: &str) -> Destination {
        name.parse().unwrap()
    }

    fn destinations(names: &[&str]) -> Destinations {
        Destinations::from_reached(names.iter().map(|name| destination(name)).collect()).unwrap()
    }

    struct PortsOutput {
        code: ExitCode,
        stdout: String,
        stderr: String,
    }

    fn ports_output(snapshot: &PortsSnapshot) -> PortsOutput {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = write_ports(snapshot, &mut stdout, &mut stderr).unwrap();
        PortsOutput {
            code,
            stdout: String::from_utf8(stdout).unwrap(),
            stderr: String::from_utf8(stderr).unwrap(),
        }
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

    struct DropCount(Arc<AtomicUsize>);

    impl Drop for DropCount {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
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
        assert!(Destinations::from_reached(Vec::new()).is_none());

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
    fn fetch_ports_fans_out_concurrently_up_to_limit_and_preserves_order() {
        luned::tasks::shared().block_on(async {
            let total_hosts = ASKED_MAX * 2;
            let host_names: Vec<Destination> = (1..=total_hosts)
                .map(|index| destination(&format!("host{index}")))
                .collect();
            let active_in_flight = Arc::new(AtomicUsize::new(0));
            let peak_in_flight = Arc::new(AtomicUsize::new(0));
            let first_wave = Arc::new(Barrier::new(ASKED_MAX));

            let snapshot = lune_waits::awaited(
                "bounded ports fan-out runs ASKED_MAX tasks together",
                fetch_ports(
                    Destinations::from_reached(host_names).unwrap(),
                    ASKED_LIMIT,
                    || {
                        let active_in_flight = Arc::clone(&active_in_flight);
                        let peak_in_flight = Arc::clone(&peak_in_flight);
                        let first_wave = Arc::clone(&first_wave);
                        async move {
                            let current = active_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                            assert!(
                                current <= ASKED_MAX,
                                "concurrency {current} exceeded {ASKED_MAX}"
                            );
                            peak_in_flight.fetch_max(current, Ordering::SeqCst);
                            first_wave.wait().await;
                            active_in_flight.fetch_sub(1, Ordering::SeqCst);
                            ActiveForwards::parse_api(&[
                                sample_forward(1, "host2", 3002, 14002).to_api()
                            ])
                        }
                    },
                    |host| {
                        let active_in_flight = Arc::clone(&active_in_flight);
                        let peak_in_flight = Arc::clone(&peak_in_flight);
                        let first_wave = Arc::clone(&first_wave);
                        async move {
                            let current = active_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                            assert!(
                                current <= ASKED_MAX,
                                "concurrency {current} exceeded {ASKED_MAX}"
                            );
                            peak_in_flight.fetch_max(current, Ordering::SeqCst);
                            let index: usize =
                                host.as_str().strip_prefix("host").unwrap().parse().unwrap();
                            if index < ASKED_MAX {
                                first_wave.wait().await;
                            } else {
                                tokio::task::yield_now().await;
                            }
                            active_in_flight.fetch_sub(1, Ordering::SeqCst);
                            Ok(vec![sample_port(3000 + index as u16, host.as_str())])
                        }
                    },
                ),
            )
            .await
            .unwrap();

            assert_eq!(peak_in_flight.load(Ordering::SeqCst), ASKED_MAX);

            let output = ports_output(&snapshot);
            assert_eq!(output.code, ExitCode::SUCCESS);
            assert_eq!(output.stderr, "");
            let lines: Vec<_> = output.stdout.lines().collect();
            assert_eq!(lines.len(), total_hosts);
            for index in 1..=total_hosts {
                let prefix = format!("host{index}  :{}", 3000 + index);
                assert!(
                    lines[index - 1].starts_with(&prefix),
                    "expected {prefix} at index {}, got {}",
                    index - 1,
                    lines[index - 1]
                );
            }
            assert!(lines[1].contains("http://localhost:14002"));
        });
    }

    #[test]
    fn fetch_ports_keeps_healthy_hosts_and_warns_on_multi_host_errors() {
        luned::tasks::shared().block_on(async {
            let limit = NonZeroUsize::new(3).unwrap();
            let healthy = Arc::new(Barrier::new(limit.get()));

            let snapshot = lune_waits::awaited(
                "failed hosts free slots while the forwards and healthy host wait for delta",
                fetch_ports(
                    destinations(&["alpha", "beta", "gamma", "delta"]),
                    limit,
                    || {
                        let healthy = Arc::clone(&healthy);
                        async move {
                            healthy.wait().await;
                            ActiveForwards::parse_api(&[
                                sample_forward(1, "beta", 3002, 14002).to_api()
                            ])
                        }
                    },
                    |host| {
                        let healthy = Arc::clone(&healthy);
                        async move {
                            let port = match host.as_str() {
                                "alpha" => return Err("connection refused".to_owned()),
                                "beta" => 3002,
                                "gamma" => return Err("timed out".to_owned()),
                                "delta" => 3004,
                                _ => panic!("unexpected host {host}"),
                            };
                            healthy.wait().await;
                            Ok(vec![sample_port(port, host.as_str())])
                        }
                    },
                ),
            )
            .await
            .unwrap();

            let output = ports_output(&snapshot);
            assert_eq!(output.code, ExitCode::SUCCESS);
            assert_eq!(
                output.stderr,
                "lune: alpha: connection refused\nlune: gamma: timed out\n"
            );
            let lines: Vec<_> = output.stdout.lines().collect();
            assert_eq!(lines.len(), 2);
            assert!(lines[0].starts_with("beta  :3002"));
            assert!(lines[0].contains("http://localhost:14002"));
            assert!(lines[1].starts_with("delta  :3004"));
        });
    }

    #[test]
    fn write_ports_distinguishes_empty_success_from_all_hosts_failed() {
        luned::tasks::shared().block_on(async {
            let partial_empty = fetch_ports(
                destinations(&["alpha", "beta"]),
                ASKED_LIMIT,
                || async { ActiveForwards::parse_api(&[]) },
                |host| async move {
                    if host.as_str() == "alpha" {
                        Err("connection refused".to_owned())
                    } else {
                        Ok(vec![])
                    }
                },
            )
            .await
            .unwrap();

            let output = ports_output(&partial_empty);
            assert_eq!(output.code, ExitCode::SUCCESS);
            assert_eq!(output.stderr, "lune: alpha: connection refused\n");
            assert_eq!(output.stdout, "no listening ports found\n");

            let all_failed = fetch_ports(
                destinations(&["alpha", "beta"]),
                ASKED_LIMIT,
                || async { ActiveForwards::parse_api(&[]) },
                |host| async move {
                    if host.as_str() == "alpha" {
                        Err("connection refused".to_owned())
                    } else {
                        Err("timed out".to_owned())
                    }
                },
            )
            .await
            .unwrap();

            let output = ports_output(&all_failed);
            assert_eq!(output.code, ExitCode::FAILURE);
            assert_eq!(
                output.stderr,
                "lune: alpha: connection refused\nlune: beta: timed out\n"
            );
            assert_eq!(output.stdout, "");
        });
    }

    #[test]
    fn fetch_ports_aborts_forwards_on_single_machine_error() {
        luned::tasks::shared().block_on(async {
            let both_started = Arc::new(Barrier::new(2));
            let dropped = Arc::new(AtomicUsize::new(0));
            let began = lune_waits::Began::now();

            let error = lune_waits::awaited(
                "single-machine error cancels in-flight forwards query",
                fetch_ports(
                    Destinations::Explicit(destination("host-1")),
                    ASKED_LIMIT,
                    || {
                        let both_started = Arc::clone(&both_started);
                        let dropped = Arc::clone(&dropped);
                        async move {
                            let _guard = DropCount(dropped);
                            both_started.wait().await;
                            std::future::pending::<Result<ActiveForwards, String>>().await
                        }
                    },
                    |_| {
                        let both_started = Arc::clone(&both_started);
                        async move {
                            both_started.wait().await;
                            Err("connection refused".to_owned())
                        }
                    },
                ),
            )
            .await
            .err()
            .unwrap();

            assert_eq!(error, "host-1: connection refused");
            assert!(
                began.lasted().is_under(lune_waits::OUTLASTING),
                "expected fail-fast return without waiting for stalled forwards query"
            );
            lune_waits::eventually_async("in-flight forwards task is dropped", async || {
                (dropped.load(Ordering::SeqCst) == 1).then_some(())
            })
            .await;
        });
    }

    #[test]
    fn fetch_ports_aborts_pending_hosts_on_forwards_error_and_formats_parse_errors() {
        luned::tasks::shared().block_on(async {
            let first_wave_remotes = ASKED_MAX - 1;
            let remotes: Vec<Destination> = (1..=ASKED_MAX)
                .map(|index| destination(&format!("stalled-{index}")))
                .collect();
            let first_wave = Arc::new(Barrier::new(ASKED_MAX));
            let dropped = Arc::new(AtomicUsize::new(0));
            let queued_started = Arc::new(AtomicBool::new(false));
            let queued_name = format!("stalled-{ASKED_MAX}");
            let began = lune_waits::Began::now();

            let error = lune_waits::awaited(
                "list_forwards error cancels in-flight hosts",
                fetch_ports(
                    Destinations::from_reached(remotes).unwrap(),
                    ASKED_LIMIT,
                    || {
                        let first_wave = Arc::clone(&first_wave);
                        async move {
                            first_wave.wait().await;
                            Err("daemon unavailable".to_owned())
                        }
                    },
                    |host| {
                        let first_wave = Arc::clone(&first_wave);
                        let dropped = Arc::clone(&dropped);
                        let queued_started = Arc::clone(&queued_started);
                        let queued_name = queued_name.clone();
                        async move {
                            if host.as_str() == queued_name {
                                queued_started.store(true, Ordering::SeqCst);
                                Ok(vec![])
                            } else {
                                let _guard = DropCount(dropped);
                                first_wave.wait().await;
                                std::future::pending::<Result<Vec<ListeningPort>, String>>().await
                            }
                        }
                    },
                ),
            )
            .await
            .err()
            .unwrap();

            assert_eq!(error, "daemon unavailable");
            assert!(
                began.lasted().is_under(lune_waits::OUTLASTING),
                "expected fail-fast return without waiting for stalled hosts"
            );
            lune_waits::eventually_async("all in-flight host tasks are dropped", async || {
                (dropped.load(Ordering::SeqCst) == first_wave_remotes).then_some(())
            })
            .await;
            assert!(
                !queued_started.load(Ordering::SeqCst),
                "queued hosts beyond the first wave must not start after forwards error"
            );

            let parse_error = fetch_ports(
                Destinations::Explicit(destination("bad-host")),
                ASKED_LIMIT,
                || async { ActiveForwards::parse_api(&[]) },
                |_| async {
                    ListeningPort::parse_list(&[luned::api::ListeningPort {
                        port: 0,
                        bind_address: "127.0.0.1".to_owned(),
                        pid: 42,
                        process_name: None,
                        terminal: None,
                        project_name: None,
                        worktree_name: None,
                        terminal_name: None,
                    }])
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
    fn fetch_ports_propagates_task_panics() {
        let panicked = std::panic::catch_unwind(|| {
            luned::tasks::shared().block_on(async {
                let _ = fetch_ports(
                    Destinations::Explicit(destination("boom")),
                    ASKED_LIMIT,
                    || async { ActiveForwards::parse_api(&[]) },
                    |_| async { panic!("simulated port query panic") },
                )
                .await;
            });
        });
        assert!(
            panicked.is_err(),
            "task panic must propagate, not become Err"
        );
    }

    #[test]
    fn write_ports_propagates_output_errors() {
        let snapshot = PortsSnapshot {
            active: ActiveForwards::parse_api(&[]).unwrap(),
            by_destination: vec![
                (destination("alpha"), Err("timed out".to_owned())),
                (destination("beta"), Ok(vec![sample_port(3000, "node")])),
            ],
        };
        let mut full = &mut [][..];
        let error = write_ports(&snapshot, &mut full, &mut io::sink()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
        let error = write_ports(&snapshot, &mut io::sink(), &mut full).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    }

    #[test]
    fn write_ports_preserves_truncation_warning_on_empty_success_and_host_error() {
        luned::tasks::shared().block_on(async {
            let forwards: Vec<_> = (1..=(FORWARDS_MAX + 2))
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

            let empty = fetch_ports(
                destinations(&["alpha", "beta"]),
                ASKED_LIMIT,
                || std::future::ready(ActiveForwards::parse_api(&forwards)),
                |_| async { Ok(vec![]) },
            )
            .await
            .unwrap();
            let output = ports_output(&empty);
            assert_eq!(output.code, ExitCode::SUCCESS);
            assert_eq!(
                output.stderr,
                "lune: showing first 32 of 34 active forwards\n"
            );
            assert_eq!(output.stdout, "no listening ports found\n");

            let snapshot = fetch_ports(
                destinations(&["alpha"]),
                ASKED_LIMIT,
                move || async move { ActiveForwards::parse_api(&forwards) },
                |_| async { Err("timed out".to_owned()) },
            )
            .await
            .unwrap();

            let output = ports_output(&snapshot);
            assert_eq!(output.code, ExitCode::FAILURE);
            assert_eq!(
                output.stderr,
                "lune: showing first 32 of 34 active forwards\nlune: alpha: timed out\n"
            );
            assert_eq!(output.stdout, "");
        });
    }
}
