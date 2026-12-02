use std::path::PathBuf;

use rustix::fs::{Mode, OFlags};

use lune_protocol::shell::Front;

use crate::process::{self, Group, Process, ProcessId, Terminal};
use crate::pty::{self, Modes};

const READING: [&str; 2] = ["wait_woken", "n_tty_read"];

const SHELLS: [&str; 8] = ["sh", "bash", "dash", "zsh", "fish", "nu", "ksh", "tcsh"];

const INTERACTIVE: [&str; 14] = [
    "vi", "vim", "nvim", "nano", "emacs", "hx", "less", "more", "man", "top", "htop", "btop",
    "ssh", "mosh",
];

const RELAYS: [&str; 2] = ["sudo", "script"];

const RELAYS_MAX: usize = 4;

const PROCESSES_MAX: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub modes: Modes,
    pub device: pty::Device,
}

#[must_use]
pub fn of_terminal(snapshot: Snapshot, program: ProcessId, group: Group) -> Front {
    of_terminal_with(
        snapshot.modes,
        snapshot.device.raw(),
        program,
        group,
        &tree,
        &modes_at,
    )
}

fn of_terminal_with(
    modes: Modes,
    mut outer: u64,
    program: ProcessId,
    group: Group,
    walk: &dyn Fn(ProcessId) -> Vec<Process>,
    read_modes: &dyn Fn(u64) -> Option<Modes>,
) -> Front {
    let mut processes = walk(program);
    let mut front_group = group;
    let mut modes = Some(modes);
    let mut shell = group.leader() == program;
    for _ in 0..=RELAYS_MAX {
        let front = in_front(&processes, front_group);
        let said = match modes {
            Some(modes) => {
                let said = of(modes, &front, shell);
                if said != Front::Interactive {
                    return said;
                }
                said
            }
            None => behind(None, &front),
        };
        let Some((child, terminal)) = inner_behind(&processes, &front, outer) else {
            return said;
        };
        outer = terminal.device;
        modes = read_modes(terminal.device);
        shell = false;
        let Some(inner) = terminal.front else {
            return behind(modes, &[]);
        };
        processes = walk(child.pid);
        front_group = inner;
    }
    Front::Interactive
}

fn inner_behind<'a>(
    processes: &'a [Process],
    front: &[&Process],
    outer: u64,
) -> Option<(&'a Process, Terminal)> {
    let mut pending: Vec<ProcessId> = front
        .iter()
        .filter(|process| RELAYS.contains(&process.name.as_str()))
        .map(|process| process.pid)
        .collect();
    let mut at = 0;
    while at < pending.len() {
        let parent = pending[at];
        at += 1;
        for child in processes
            .iter()
            .filter(|process| process.parent == Some(parent))
        {
            if let Some(terminal) = child.terminal
                && terminal.device != outer
            {
                return Some((child, terminal));
            }
            if !pending.contains(&child.pid) {
                pending.push(child.pid);
            }
        }
    }
    None
}

fn of(modes: Modes, front: &[&Process], shell: bool) -> Front {
    match by_modes(modes, front) {
        Front::Interactive if shell => Front::Asking,
        front => front,
    }
}

fn by_modes(modes: Modes, front: &[&Process]) -> Front {
    let Modes { lines, echo } = modes;
    let reading = || {
        front
            .iter()
            .any(|process| READING.contains(&process.sleeps.as_str()))
    };
    if !lines {
        Front::Interactive
    } else if !echo || reading() {
        Front::Asking
    } else {
        Front::Working
    }
}

fn behind(modes: Option<Modes>, front: &[&Process]) -> Front {
    if let Some(modes) = modes {
        return by_modes(modes, front);
    }
    if takes_over(front) {
        Front::Interactive
    } else {
        Front::Working
    }
}

fn takes_over(front: &[&Process]) -> bool {
    if front
        .iter()
        .any(|process| INTERACTIVE.contains(&process.name.as_str()))
    {
        return true;
    }
    !front.is_empty()
        && front
            .iter()
            .all(|process| SHELLS.contains(&process.name.as_str()))
}

fn tree(root: ProcessId) -> Vec<Process> {
    let Some(first) = process::process(root) else {
        return Vec::new();
    };
    let mut processes = vec![first];
    let mut next = 0;
    while next < processes.len() {
        let pid = processes[next].pid;
        next += 1;
        for child in process::children(pid) {
            if processes.len() == PROCESSES_MAX {
                return processes;
            }
            if let Some(child) = process::process(child).filter(|child| child.parent == Some(pid)) {
                processes.push(child);
            }
        }
    }
    assert!(processes.len() <= PROCESSES_MAX);
    processes
}

fn in_front(processes: &[Process], group: Group) -> Vec<&Process> {
    processes
        .iter()
        .filter(|process| process.group == group)
        .collect()
}

fn modes_at(device: u64) -> Option<Modes> {
    let path = path_of(device);
    let flags = OFlags::RDONLY | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let terminal = rustix::fs::open(&path, flags, Mode::empty()).ok()?;
    if pty::device_of(&terminal).ok()? != device {
        return None;
    }
    Modes::of(&terminal).ok()
}

#[cfg(target_os = "linux")]
fn path_of(device: u64) -> PathBuf {
    PathBuf::from(format!("/dev/pts/{}", rustix::fs::minor(device)))
}

#[cfg(target_os = "macos")]
fn path_of(device: u64) -> PathBuf {
    let device = u32::try_from(device).expect("macOS device numbers are 32 bits");
    let device = rustix::fs::Dev::from_ne_bytes(device.to_ne_bytes());
    PathBuf::from(format!("/dev/ttys{:03}", rustix::fs::minor(device)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, name: &str, sleeps: &str) -> Process {
        let pid = ProcessId::new(pid).unwrap();
        Process {
            pid,
            parent: ProcessId::new(1),
            group: Group::of_process(pid),
            name: name.to_owned(),
            sleeps: sleeps.to_owned(),
            stopped: false,
            terminal: None,
        }
    }

    const LINES: Modes = Modes {
        lines: true,
        echo: true,
    };
    const KEYS: Modes = Modes {
        lines: false,
        echo: false,
    };
    const HIDDEN: Modes = Modes {
        lines: true,
        echo: false,
    };

    #[test]
    fn the_modes_and_a_read_say_what_the_command_does() {
        let sleeping = process(2, "sleep", "hrtimer_nanosleep");
        let reading = process(3, "python3", "n_tty_read");
        let socket = process(4, "curl", "wait_woken");
        assert_eq!(of(KEYS, &[&sleeping], false), Front::Interactive);
        assert_eq!(of(HIDDEN, &[&sleeping], false), Front::Asking);
        assert_eq!(of(LINES, &[&sleeping], false), Front::Working);
        assert_eq!(of(LINES, &[&sleeping, &reading], false), Front::Asking);
        assert_eq!(of(LINES, &[&socket], false), Front::Asking);
    }

    #[test]
    fn the_shell_in_front_a_key_at_a_time_asks() {
        let fish = process(2, "fish", "");
        assert_eq!(of(KEYS, &[&fish], true), Front::Asking);
        assert_eq!(of(LINES, &[&fish], true), Front::Working);
    }

    #[test]
    fn behind_a_relay_a_root_terminal_goes_by_the_program_s_name() {
        let vim = process(2, "vim", "");
        let make = process(3, "make", "");
        let bash = process(4, "bash", "");
        let zsh = process(5, "zsh", "");
        let nix = process(6, "nix", "");
        let rg = process(7, "rg", "");
        let ssh = process(8, "ssh", "");
        assert_eq!(behind(None, &[]), Front::Working);
        assert_eq!(behind(None, &[&vim]), Front::Interactive);
        assert_eq!(behind(None, &[&vim, &rg]), Front::Interactive);
        assert_eq!(behind(None, &[&make]), Front::Working);
        assert_eq!(behind(None, &[&bash]), Front::Interactive);
        assert_eq!(behind(None, &[&bash, &zsh]), Front::Interactive);
        assert_eq!(behind(None, &[&bash, &nix]), Front::Working);
        assert_eq!(behind(None, &[&bash, &nix, &zsh]), Front::Working);
        assert_eq!(behind(None, &[&bash, &vim]), Front::Interactive);
        assert_eq!(behind(None, &[&bash, &ssh]), Front::Interactive);
        assert_eq!(behind(Some(HIDDEN), &[&make]), Front::Asking);
        assert_eq!(behind(Some(KEYS), &[&make]), Front::Interactive);
    }

    fn pid(raw: u32) -> ProcessId {
        ProcessId::new(raw).unwrap()
    }

    fn group(raw: u32) -> Group {
        Group::new(raw).unwrap()
    }

    fn node(
        raw_pid: u32,
        parent: u32,
        raw_group: u32,
        name: &str,
        terminal: Option<Terminal>,
    ) -> Process {
        Process {
            pid: pid(raw_pid),
            parent: ProcessId::new(parent),
            group: group(raw_group),
            name: name.to_owned(),
            sleeps: String::new(),
            stopped: false,
            terminal,
        }
    }

    fn subtree(all: &[Process], root: ProcessId) -> Vec<Process> {
        let Some(first) = all.iter().find(|process| process.pid == root).cloned() else {
            return Vec::new();
        };
        let mut found = vec![first];
        let mut at = 0;
        while at < found.len() {
            let parent = found[at].pid;
            at += 1;
            for child in all.iter().filter(|process| process.parent == Some(parent)) {
                found.push(child.clone());
            }
        }
        found
    }

    #[test]
    fn behind_sudo_a_shell_script_running_a_command_reads_as_working() {
        let outer = 100;
        let inner = 200;
        let inner_term = Some(Terminal {
            device: inner,
            front: Some(group(202)),
        });
        let outer_term = Some(Terminal {
            device: outer,
            front: Some(group(200)),
        });
        let working_tree = vec![
            node(100, 1, 100, "fish", outer_term),
            node(200, 100, 200, "sudo", outer_term),
            node(201, 200, 201, "sudo", inner_term),
            node(202, 201, 202, "bash", inner_term),
            node(203, 202, 202, "nix", inner_term),
        ];
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(200),
                &|root| subtree(&working_tree, root),
                &|_| None,
            ),
            Front::Working
        );

        let interactive_shell = vec![
            node(100, 1, 100, "fish", outer_term),
            node(200, 100, 200, "sudo", outer_term),
            node(201, 200, 201, "sudo", inner_term),
            node(202, 201, 202, "bash", inner_term),
        ];
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(200),
                &|root| subtree(&interactive_shell, root),
                &|_| None,
            ),
            Front::Interactive
        );
    }

    #[test]
    fn nested_relays_and_indirect_relay_descendants_unwrap_to_the_inner_command() {
        let outer = 100;
        let mid = 200;
        let inner = 300;
        let outer_term = Some(Terminal {
            device: outer,
            front: Some(group(110)),
        });
        let mid_term = Some(Terminal {
            device: mid,
            front: Some(group(130)),
        });
        let inner_term = Some(Terminal {
            device: inner,
            front: Some(group(150)),
        });
        let nested_working = vec![
            node(100, 1, 100, "fish", outer_term),
            node(110, 100, 110, "script", outer_term),
            node(120, 110, 120, "helper", None),
            node(130, 120, 130, "sudo", mid_term),
            node(140, 130, 140, "sudo", inner_term),
            node(150, 140, 150, "bash", inner_term),
            node(160, 150, 150, "nix", inner_term),
        ];
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(110),
                &|root| subtree(&nested_working, root),
                &|device| (device == mid).then_some(KEYS),
            ),
            Front::Working
        );

        let nested_interactive = vec![
            node(100, 1, 100, "fish", outer_term),
            node(110, 100, 110, "sudo", outer_term),
            node(120, 110, 120, "sudo", mid_term),
            node(130, 120, 130, "sudo", mid_term),
            node(140, 130, 140, "sudo", inner_term),
            node(150, 140, 150, "vim", inner_term),
        ];
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(110),
                &|root| subtree(&nested_interactive, root),
                &|_| None,
            ),
            Front::Interactive
        );
    }
}
