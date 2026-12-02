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

const fn same_bytes(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

const fn lists_disjoint(first: &[&str], second: &[&str]) -> bool {
    let mut first_index = 0;
    while first_index < first.len() {
        let mut second_index = 0;
        while second_index < second.len() {
            if same_bytes(first[first_index], second[second_index]) {
                return false;
            }
            second_index += 1;
        }
        first_index += 1;
    }
    true
}

const _: () = {
    assert!(RELAYS_MAX > 0);
    assert!(PROCESSES_MAX > 0);
    assert!(lists_disjoint(&SHELLS, &INTERACTIVE));
    assert!(lists_disjoint(&SHELLS, &RELAYS));
    assert!(lists_disjoint(&INTERACTIVE, &RELAYS));
};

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
    initial_modes: Modes,
    mut device: u64,
    program: ProcessId,
    group: Group,
    walk: &dyn Fn(ProcessId) -> Vec<Process>,
    read_modes: &dyn Fn(u64) -> Option<Modes>,
) -> Front {
    assert_ne!(device, 0);
    let mut processes = walk(program);
    assert!(processes.len() <= PROCESSES_MAX);
    let mut front_group = group;
    let mut modes = Some(initial_modes);
    let mut shell = group.leader() == program;
    for hop in 0..=RELAYS_MAX {
        if hop > 0 {
            assert!(!shell);
        }
        let front = in_front(&processes, front_group);
        let said = match modes {
            Some(current_modes) => match of(current_modes, &front, shell) {
                Front::Interactive => Front::Interactive,
                other => return other,
            },
            None => {
                if takes_over(&front) {
                    Front::Interactive
                } else {
                    Front::Working
                }
            }
        };
        let Some((child, terminal)) = inner_behind(&processes, &front, device) else {
            return said;
        };
        assert_ne!(terminal.device, device);
        if hop == RELAYS_MAX {
            break;
        }
        device = terminal.device;
        modes = read_modes(terminal.device);
        shell = false;
        let Some(inner) = terminal.front else {
            return behind(modes, &[]);
        };
        processes = walk(child.pid);
        assert!(processes.len() <= PROCESSES_MAX);
        front_group = inner;
    }
    Front::Interactive
}

fn inner_behind<'a>(
    processes: &'a [Process],
    front: &[&Process],
    outer: u64,
) -> Option<(&'a Process, Terminal)> {
    assert!(processes.len() <= PROCESSES_MAX);
    assert!(front.len() <= processes.len());
    let mut pending = Vec::with_capacity(front.len());
    for process in front {
        if RELAYS.contains(&process.name.as_str()) && !pending.contains(&process.pid) {
            pending.push(process.pid);
        }
    }
    assert!(pending.len() <= PROCESSES_MAX);
    let mut pending_index = 0;
    while pending_index < pending.len() {
        assert!(pending_index < PROCESSES_MAX);
        let parent = pending[pending_index];
        pending_index += 1;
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
                assert!(pending.len() < PROCESSES_MAX);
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
    assert!(front.len() <= PROCESSES_MAX);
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
    assert!(front.len() <= PROCESSES_MAX);
    if front.is_empty() {
        return false;
    }
    if front
        .iter()
        .any(|process| INTERACTIVE.contains(&process.name.as_str()))
    {
        return true;
    }
    front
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
        assert!(all.len() <= PROCESSES_MAX);
        let Some(first) = all.iter().find(|process| process.pid == root).cloned() else {
            return Vec::new();
        };
        let mut found = vec![first];
        let mut found_index = 0;
        while found_index < found.len() {
            assert!(found_index < PROCESSES_MAX);
            let parent = found[found_index].pid;
            found_index += 1;
            for child in all.iter().filter(|process| process.parent == Some(parent)) {
                if !found.iter().any(|seen| seen.pid == child.pid) {
                    assert!(found.len() < all.len());
                    found.push(child.clone());
                }
            }
        }
        found
    }

    #[test]
    fn behind_sudo_a_shell_script_running_a_command_reads_as_working() {
        let outer = 100;
        let inner = 200;
        let inner_terminal = Some(Terminal {
            device: inner,
            front: Some(group(202)),
        });
        let outer_terminal = Some(Terminal {
            device: outer,
            front: Some(group(200)),
        });
        let working_tree = vec![
            node(100, 1, 100, "fish", outer_terminal),
            node(200, 100, 200, "sudo", outer_terminal),
            node(201, 200, 201, "sudo", inner_terminal),
            node(202, 201, 202, "bash", inner_terminal),
            node(203, 202, 202, "nix", inner_terminal),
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
            node(100, 1, 100, "fish", outer_terminal),
            node(200, 100, 200, "sudo", outer_terminal),
            node(201, 200, 201, "sudo", inner_terminal),
            node(202, 201, 202, "bash", inner_terminal),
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
        let middle = 200;
        let inner = 300;
        let outer_terminal = Some(Terminal {
            device: outer,
            front: Some(group(110)),
        });
        let middle_terminal = Some(Terminal {
            device: middle,
            front: Some(group(130)),
        });
        let inner_terminal = Some(Terminal {
            device: inner,
            front: Some(group(150)),
        });
        let nested_working = vec![
            node(100, 1, 100, "fish", outer_terminal),
            node(110, 100, 110, "script", outer_terminal),
            node(120, 110, 120, "helper", None),
            node(130, 120, 130, "sudo", middle_terminal),
            node(140, 130, 140, "sudo", inner_terminal),
            node(150, 140, 150, "bash", inner_terminal),
            node(160, 150, 150, "nix", inner_terminal),
        ];
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(110),
                &|root| subtree(&nested_working, root),
                &|device| (device == middle).then_some(KEYS),
            ),
            Front::Working
        );

        let nested_interactive = vec![
            node(100, 1, 100, "fish", outer_terminal),
            node(110, 100, 110, "sudo", outer_terminal),
            node(120, 110, 120, "sudo", middle_terminal),
            node(130, 120, 130, "sudo", middle_terminal),
            node(140, 130, 140, "sudo", inner_terminal),
            node(150, 140, 150, "vim", inner_terminal),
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

    #[test]
    fn relay_unwrapping_stops_at_relays_max_without_extra_walks() {
        use std::cell::Cell;

        let terminal_at = |device: u64, front: Option<u32>| {
            Some(Terminal {
                device,
                front: front.map(group),
            })
        };

        let at_limit = vec![
            node(10, 1, 10, "fish", terminal_at(100, Some(11))),
            node(11, 10, 11, "sudo", terminal_at(100, Some(11))),
            node(12, 11, 12, "sudo", terminal_at(200, Some(12))),
            node(13, 12, 13, "sudo", terminal_at(300, Some(13))),
            node(14, 13, 14, "sudo", terminal_at(400, Some(14))),
            node(15, 14, 15, "bash", terminal_at(500, Some(15))),
            node(16, 15, 15, "nix", terminal_at(500, Some(15))),
        ];
        let walks = Cell::new(0usize);
        let mode_reads = Cell::new(0usize);
        assert_eq!(
            of_terminal_with(
                KEYS,
                100,
                pid(10),
                group(11),
                &|root| {
                    walks.set(walks.get() + 1);
                    subtree(&at_limit, root)
                },
                &|_| {
                    mode_reads.set(mode_reads.get() + 1);
                    None
                },
            ),
            Front::Working
        );
        assert_eq!(walks.get(), RELAYS_MAX + 1);
        assert_eq!(mode_reads.get(), RELAYS_MAX);

        for extra_front in [Some(16), None] {
            let over_limit = vec![
                node(10, 1, 10, "fish", terminal_at(100, Some(11))),
                node(11, 10, 11, "sudo", terminal_at(100, Some(11))),
                node(12, 11, 12, "sudo", terminal_at(200, Some(12))),
                node(13, 12, 13, "sudo", terminal_at(300, Some(13))),
                node(14, 13, 14, "sudo", terminal_at(400, Some(14))),
                node(15, 14, 15, "sudo", terminal_at(500, Some(15))),
                node(16, 15, 16, "nix", terminal_at(600, extra_front)),
            ];
            let walks = Cell::new(0usize);
            let mode_reads = Cell::new(0usize);
            assert_eq!(
                of_terminal_with(
                    KEYS,
                    100,
                    pid(10),
                    group(11),
                    &|root| {
                        walks.set(walks.get() + 1);
                        subtree(&over_limit, root)
                    },
                    &|_| {
                        mode_reads.set(mode_reads.get() + 1);
                        None
                    },
                ),
                Front::Interactive
            );
            assert_eq!(walks.get(), RELAYS_MAX + 1);
            assert_eq!(mode_reads.get(), RELAYS_MAX);
        }
    }

    #[test]
    fn relay_with_no_inner_front_group_reads_from_modes_alone() {
        let outer = 100;
        let inner = 200;
        let outer_terminal = Some(Terminal {
            device: outer,
            front: Some(group(200)),
        });
        let inner_terminal = Some(Terminal {
            device: inner,
            front: None,
        });
        let tree = vec![
            node(100, 1, 100, "fish", outer_terminal),
            node(200, 100, 200, "sudo", outer_terminal),
            node(201, 200, 201, "sudo", inner_terminal),
        ];
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(200),
                &|root| subtree(&tree, root),
                &|_| None,
            ),
            Front::Working
        );
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(200),
                &|root| subtree(&tree, root),
                &|_| Some(HIDDEN),
            ),
            Front::Asking
        );
    }
}
