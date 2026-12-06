use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;

use lune_domain::mux::TerminalKey;
use lune_protocol::forwards::{LISTENING_PORTS_MAX, clean_process_name};

use crate::api;
use crate::layouts::RunningTerminal;
use crate::process::{self, ListeningSocket};

const PROCESSES_PER_TERMINAL_MAX: usize = 512;

const _: () = assert!(PROCESSES_PER_TERMINAL_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedPort {
    pub port: u16,
    pub bind_address: IpAddr,
    pub pid: u32,
    pub process_name: String,
    pub terminal: TerminalKey,
    pub project_name: Option<String>,
    pub worktree_name: Option<String>,
    pub terminal_name: Option<String>,
}

impl DetectedPort {
    #[must_use]
    pub fn to_api(&self) -> api::ListeningPort {
        api::ListeningPort {
            port: u32::from(self.port),
            bind_address: self.bind_address.to_string(),
            pid: self.pid,
            process_name: self.process_name.clone(),
            terminal: Some(self.terminal.into()),
            project_name: self.project_name.clone(),
            worktree_name: self.worktree_name.clone(),
            terminal_name: self.terminal_name.clone(),
        }
    }
}

#[must_use]
pub fn scan_terminals(terminals: &[RunningTerminal]) -> Vec<DetectedPort> {
    if terminals.is_empty() {
        return Vec::new();
    }
    let mut terminal_pids: Vec<(&RunningTerminal, Vec<u32>)> = Vec::with_capacity(terminals.len());
    let mut all_pids = Vec::new();
    let mut seen_all = HashSet::new();
    for terminal in terminals {
        let pids = descendant_pids(terminal.root_pid);
        for &pid in &pids {
            if seen_all.insert(pid) {
                all_pids.push(pid);
            }
        }
        terminal_pids.push((terminal, pids));
    }
    let by_pid = process::listening_tcp_by_pid(&all_pids);
    collect_ports(&terminal_pids, &by_pid, process::process_comm)
}

fn descendant_pids(root: u32) -> Vec<u32> {
    if root <= 1 {
        return Vec::new();
    }
    let mut pids = vec![root];
    let mut idx = 0;
    while idx < pids.len() {
        let pid = pids[idx];
        idx += 1;
        for child in process::children(pid) {
            if pids.len() == PROCESSES_PER_TERMINAL_MAX {
                return pids;
            }
            if !pids.contains(&child) {
                pids.push(child);
            }
        }
    }
    pids
}

fn collect_ports(
    terminal_pids: &[(&RunningTerminal, Vec<u32>)],
    by_pid: &std::collections::HashMap<u32, Vec<ListeningSocket>>,
    mut comm_of: impl FnMut(u32) -> Option<String>,
) -> Vec<DetectedPort> {
    let mut dedup: BTreeMap<(u16, u32), DetectedPort> = BTreeMap::new();
    for (terminal, pids) in terminal_pids {
        for &pid in pids {
            let Some(sockets) = by_pid.get(&pid) else {
                continue;
            };
            let name = comm_of(pid).map_or_else(String::new, |raw| clean_process_name(&raw));
            for socket in sockets {
                if socket.port == 0 {
                    continue;
                }
                let key = (socket.port, terminal.key.id.get());
                let entry = DetectedPort {
                    port: socket.port,
                    bind_address: socket.addr,
                    pid,
                    process_name: name.clone(),
                    terminal: terminal.key,
                    project_name: terminal.project_name.clone(),
                    worktree_name: terminal.worktree_name.clone(),
                    terminal_name: terminal.terminal_name.clone(),
                };
                match dedup.get(&key) {
                    Some(existing) if prefer_addr(existing.bind_address, entry.bind_address) => {}
                    _ => {
                        dedup.insert(key, entry);
                    }
                }
            }
        }
    }
    let mut out: Vec<DetectedPort> = dedup.into_values().collect();
    out.truncate(LISTENING_PORTS_MAX);
    out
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
        let port = listener.local_addr().expect("local addr").port();
        let key = TerminalKey {
            id: NonZeroU32::new(7).unwrap(),
            made: OwnMade::from_nanos(1),
        };
        let terminal = RunningTerminal {
            key,
            root_pid: std::process::id(),
            project_name: Some("lune".to_owned()),
            worktree_name: Some("main".to_owned()),
            terminal_name: Some("dev".to_owned()),
        };
        let found = scan_terminals(&[terminal]);
        let matched = found.iter().find(|entry| entry.port == port);
        assert!(matched.is_some(), "expected port {port} in {found:?}");
        let matched = matched.unwrap();
        assert_eq!(matched.pid, std::process::id());
        assert_eq!(matched.terminal, key);
        assert_eq!(matched.project_name.as_deref(), Some("lune"));
        drop(listener);
    }
}
