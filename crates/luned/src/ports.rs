use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;

use lune_domain::mux::TerminalKey;
use lune_protocol::forwards::{BindAddress, LISTENING_PORTS_MAX, Port, SafeLabel};

use crate::api;
use crate::layouts::RunningTerminal;
use crate::log;
pub use crate::process::AgentPid;
use crate::process::{self, ListeningSocket};

const PROCESSES_PER_TERMINAL_MAX: usize = 512;

pub const TERMINALS_SCAN_MAX: usize = 256;

pub const SCAN_PIDS_MAX: usize = 4096;

const _: () = {
    assert!(PROCESSES_PER_TERMINAL_MAX > 0);
    assert!(TERMINALS_SCAN_MAX > 0);
    assert!(SCAN_PIDS_MAX >= PROCESSES_PER_TERMINAL_MAX);
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListeningPort {
    pub port: Port,
    pub bind_address: BindAddress,
    pub pid: AgentPid,
    pub process_name: Option<SafeLabel>,
    pub terminal: TerminalKey,
    pub project_name: Option<SafeLabel>,
    pub worktree_name: Option<SafeLabel>,
    pub terminal_name: Option<SafeLabel>,
}

impl ListeningPort {
    #[must_use]
    pub fn to_api(&self) -> api::ListeningPort {
        api::ListeningPort {
            port: self.port.to_api(),
            bind_address: self.bind_address.to_string(),
            pid: self.pid.get(),
            process_name: self
                .process_name
                .as_ref()
                .map(|label| label.as_str().to_owned()),
            terminal: Some(self.terminal.into()),
            project_name: self
                .project_name
                .as_ref()
                .map(|label| label.as_str().to_owned()),
            worktree_name: self
                .worktree_name
                .as_ref()
                .map(|label| label.as_str().to_owned()),
            terminal_name: self
                .terminal_name
                .as_ref()
                .map(|label| label.as_str().to_owned()),
        }
    }

    pub fn parse_api(raw: &api::ListeningPort) -> Result<Self, String> {
        let port = Port::of_api(raw.port)?;
        let bind_address = BindAddress::parse(&raw.bind_address)?;
        let pid =
            AgentPid::new(raw.pid).ok_or_else(|| "listening port pid must be > 1".to_owned())?;
        let process_name = raw
            .process_name
            .as_deref()
            .map(SafeLabel::parse)
            .transpose()?;
        let terminal = raw
            .terminal
            .as_ref()
            .ok_or_else(|| "listening port is missing its terminal".to_owned())
            .and_then(TerminalKey::of)?;
        let project_name = raw
            .project_name
            .as_deref()
            .map(SafeLabel::parse)
            .transpose()?;
        let worktree_name = raw
            .worktree_name
            .as_deref()
            .map(SafeLabel::parse)
            .transpose()?;
        let terminal_name = raw
            .terminal_name
            .as_deref()
            .map(SafeLabel::parse)
            .transpose()?;
        Ok(Self {
            port,
            bind_address,
            pid,
            process_name,
            terminal,
            project_name,
            worktree_name,
            terminal_name,
        })
    }

    pub fn parse_list(raw: &[api::ListeningPort]) -> Result<Vec<Self>, String> {
        if raw.len() > LISTENING_PORTS_MAX {
            log::say(&format!(
                "ports: truncated {} listening ports to {LISTENING_PORTS_MAX}",
                raw.len()
            ));
        }
        let parsed: Vec<Self> = raw
            .iter()
            .take(LISTENING_PORTS_MAX)
            .map(Self::parse_api)
            .collect::<Result<Vec<_>, _>>()?;
        assert!(parsed.len() <= LISTENING_PORTS_MAX);
        Ok(parsed)
    }

    #[must_use]
    pub fn location_label(&self) -> Option<String> {
        match (
            self.project_name.as_ref().map(SafeLabel::as_str),
            self.worktree_name.as_ref().map(SafeLabel::as_str),
            self.terminal_name.as_ref().map(SafeLabel::as_str),
        ) {
            (Some(project), Some(worktree), Some(terminal)) => {
                Some(format!("{project}/{worktree} ({terminal})"))
            }
            (Some(project), Some(worktree), None) => Some(format!("{project}/{worktree}")),
            (Some(project), None, Some(terminal)) => Some(format!("{project} ({terminal})")),
            (Some(project), None, None) => Some(project.to_owned()),
            (None, Some(worktree), Some(terminal)) => Some(format!("{worktree} ({terminal})")),
            (None, Some(worktree), None) => Some(worktree.to_owned()),
            (None, None, Some(terminal)) => Some(terminal.to_owned()),
            (None, None, None) => None,
        }
    }
}

#[must_use]
pub fn scan_terminals(terminals: &[RunningTerminal]) -> Vec<ListeningPort> {
    if terminals.is_empty() {
        return Vec::new();
    }
    let scan_count = terminals.len().min(TERMINALS_SCAN_MAX);
    let mut terminal_pids: Vec<(&RunningTerminal, Vec<AgentPid>)> = Vec::with_capacity(scan_count);
    let mut all_pids: Vec<AgentPid> = Vec::new();
    let mut seen_all = HashSet::new();
    for terminal in terminals.iter().take(TERMINALS_SCAN_MAX) {
        let pids = descendant_pids(terminal.root_pid);
        assert!(pids.len() <= PROCESSES_PER_TERMINAL_MAX);
        for &pid in &pids {
            if all_pids.len() >= SCAN_PIDS_MAX {
                break;
            }
            if seen_all.insert(pid) {
                all_pids.push(pid);
            }
        }
        terminal_pids.push((terminal, pids));
        if all_pids.len() >= SCAN_PIDS_MAX {
            break;
        }
    }
    assert!(all_pids.len() <= SCAN_PIDS_MAX);
    let by_pid = process::listening_tcp_by_pid(&all_pids);
    let detected = collect_ports(&terminal_pids, &by_pid, process::process_comm);
    assert!(detected.len() <= LISTENING_PORTS_MAX);
    detected
}

fn descendant_pids(root: AgentPid) -> Vec<AgentPid> {
    let mut pids = vec![root];
    let mut index = 0;
    while index < pids.len() {
        assert!(pids.len() <= PROCESSES_PER_TERMINAL_MAX);
        let pid = pids[index];
        index += 1;
        for child in process::children(pid) {
            if pids.len() == PROCESSES_PER_TERMINAL_MAX {
                return pids;
            }
            if !pids.contains(&child) {
                pids.push(child);
            }
        }
    }
    assert!(pids.len() <= PROCESSES_PER_TERMINAL_MAX);
    pids
}

fn collect_ports(
    terminal_pids: &[(&RunningTerminal, Vec<AgentPid>)],
    by_pid: &std::collections::HashMap<AgentPid, Vec<ListeningSocket>>,
    mut comm_of: impl FnMut(AgentPid) -> Option<String>,
) -> Vec<ListeningPort> {
    assert!(terminal_pids.len() <= TERMINALS_SCAN_MAX);
    let mut dedup: BTreeMap<(Port, TerminalKey), ListeningPort> = BTreeMap::new();
    for (terminal, pids) in terminal_pids {
        assert!(pids.len() <= PROCESSES_PER_TERMINAL_MAX);
        for &pid in pids {
            let Some(sockets) = by_pid.get(&pid) else {
                continue;
            };
            let process_name = comm_of(pid).and_then(|raw| SafeLabel::clean(&raw));
            for socket in sockets {
                let key = (socket.port, terminal.key);
                let entry = ListeningPort {
                    port: socket.port,
                    bind_address: BindAddress::of(socket.addr),
                    pid,
                    process_name: process_name.clone(),
                    terminal: terminal.key,
                    project_name: terminal.project_name.clone(),
                    worktree_name: terminal.worktree_name.clone(),
                    terminal_name: terminal.terminal_name.clone(),
                };
                match dedup.get(&key) {
                    Some(existing)
                        if prefer_addr(existing.bind_address.ip(), entry.bind_address.ip()) => {}
                    _ => {
                        dedup.insert(key, entry);
                        if dedup.len() > LISTENING_PORTS_MAX {
                            dedup.pop_last();
                        }
                    }
                }
                assert!(dedup.len() <= LISTENING_PORTS_MAX);
            }
        }
    }
    let detected: Vec<ListeningPort> = dedup.into_values().collect();
    assert!(detected.len() <= LISTENING_PORTS_MAX);
    detected
}

fn prefer_addr(existing: IpAddr, candidate: IpAddr) -> bool {
    addr_rank(existing) <= addr_rank(candidate)
}

fn addr_rank(addr: IpAddr) -> u8 {
    match addr {
        IpAddr::V4(ip) if ip.is_loopback() => 0,
        IpAddr::V4(ip) if ip.is_unspecified() => 1,
        IpAddr::V6(ip) if ip.is_loopback() => 2,
        IpAddr::V6(ip) if ip.is_unspecified() => 3,
        IpAddr::V4(_) => 4,
        IpAddr::V6(_) => 5,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};
    use std::num::NonZeroU32;

    use lune_domain::mux::OwnMade;

    use super::*;

    #[test]
    fn detects_listening_tcp_socket_owned_by_this_process() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("binds loopback");
        let port = Port::new(listener.local_addr().expect("local addr").port()).unwrap();
        let key = TerminalKey {
            id: NonZeroU32::new(7).unwrap(),
            made: OwnMade::from_nanos(1),
        };
        let terminal = RunningTerminal {
            key,
            root_pid: AgentPid::new(std::process::id()).unwrap(),
            project_name: SafeLabel::clean("lune"),
            worktree_name: SafeLabel::clean("main"),
            terminal_name: SafeLabel::clean("dev"),
        };
        let found = scan_terminals(&[terminal]);
        let matched = found.iter().find(|entry| entry.port == port);
        assert!(matched.is_some(), "expected port {port} in {found:?}");
        let matched = matched.unwrap();
        assert_eq!(matched.pid.get(), std::process::id());
        assert_eq!(matched.terminal, key);
        assert_eq!(
            matched.project_name.as_ref().map(SafeLabel::as_str),
            Some("lune")
        );
        let wire = matched.to_api();
        let parsed = ListeningPort::parse_api(&wire).unwrap();
        assert_eq!(parsed.port, port);
        assert_eq!(parsed.terminal, key);
        drop(listener);
    }

    #[test]
    fn listening_port_rejects_invalid_fields_and_unclean_labels() {
        let key = TerminalKey {
            id: NonZeroU32::new(7).unwrap(),
            made: OwnMade::from_nanos(1),
        };
        let base = api::ListeningPort {
            port: 3000,
            bind_address: "127.0.0.1".to_owned(),
            pid: 42,
            process_name: Some("node".to_owned()),
            terminal: Some(key.into()),
            project_name: Some("app".to_owned()),
            worktree_name: None,
            terminal_name: Some("dev".to_owned()),
        };
        let parsed = ListeningPort::parse_api(&base).unwrap();
        assert_eq!(parsed.pid.get(), 42);
        assert_eq!(
            parsed.process_name.as_ref().map(SafeLabel::as_str),
            Some("node")
        );
        assert_eq!(parsed.location_label().as_deref(), Some("app (dev)"));

        assert!(
            ListeningPort::parse_api(&api::ListeningPort {
                port: 0,
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            ListeningPort::parse_api(&api::ListeningPort {
                pid: 0,
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            ListeningPort::parse_api(&api::ListeningPort {
                pid: 1,
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            ListeningPort::parse_api(&api::ListeningPort {
                process_name: Some(String::new()),
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            ListeningPort::parse_api(&api::ListeningPort {
                project_name: Some("  app\x1b[31m  ".to_owned()),
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            ListeningPort::parse_api(&api::ListeningPort {
                bind_address: "not-an-ip".to_owned(),
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            ListeningPort::parse_api(&api::ListeningPort {
                terminal: None,
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            ListeningPort::parse_api(&api::ListeningPort {
                terminal: Some(api::TerminalKey {
                    id: 0,
                    made_at: None,
                }),
                ..base
            })
            .is_err()
        );
    }
}
