use std::path::PathBuf;

use rustix::fs::{Mode, OFlags};

use lune_protocol::shell::Front;

use crate::process::{self, Group, Process, ProcessId, Terminal};
use crate::pty::{self, Modes};

const READING: [&str; 2] = ["wait_woken", "n_tty_read"];

const RELAYS_MAX: usize = 4;

const PROCESSES_MAX: usize = 512;

const _: () = {
    assert!(RELAYS_MAX > 0);
    assert!(PROCESSES_MAX > 0);
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProgramRole {
    Shell,
    Interactive,
    Relay,
    Other,
}

impl ProgramRole {
    fn of(name: &str) -> ProgramRole {
        match name {
            "sh" | "bash" | "dash" | "zsh" | "fish" | "nu" | "ksh" | "tcsh" => Self::Shell,
            "vi" | "vim" | "nvim" | "nano" | "emacs" | "hx" | "less" | "more" | "man" | "top"
            | "htop" | "btop" | "ssh" | "mosh" => Self::Interactive,
            "sudo" | "script" => Self::Relay,
            _ => Self::Other,
        }
    }
}

struct ProcessTree(Vec<Process>);

impl ProcessTree {
    fn bounded(mut processes: Vec<Process>) -> ProcessTree {
        processes.truncate(PROCESSES_MAX);
        ProcessTree(processes)
    }

    fn in_front(&self, group: Group) -> Vec<&Process> {
        self.0
            .iter()
            .filter(|process| process.group == group)
            .collect()
    }

    fn inner_behind(&self, group: Group, visited: &[pty::Device]) -> Option<(ProcessId, Terminal)> {
        let mut pending = Vec::new();
        for process in &self.0 {
            if process.group == group
                && ProgramRole::of(&process.name) == ProgramRole::Relay
                && !pending.contains(&process.pid)
            {
                pending.push(process.pid);
            }
        }
        let mut pending_index = 0;
        while pending_index < pending.len() {
            let parent = pending[pending_index];
            pending_index += 1;
            for child in self
                .0
                .iter()
                .filter(|process| process.parent == Some(parent))
            {
                if let Some(terminal) = child.terminal
                    && !visited.contains(&terminal.device)
                {
                    return Some((child.pid, terminal));
                }
                if (child.terminal.is_none() || ProgramRole::of(&child.name) == ProgramRole::Relay)
                    && !pending.contains(&child.pid)
                {
                    pending.push(child.pid);
                }
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub modes: Modes,
    pub device: pty::Device,
}

#[must_use]
pub fn of_terminal(snapshot: Snapshot, program: ProcessId, group: Group) -> Front {
    of_terminal_with(
        snapshot.modes,
        snapshot.device,
        program,
        group,
        &tree,
        &modes_at,
    )
}

fn of_terminal_with(
    initial_modes: Modes,
    initial_device: pty::Device,
    program: ProcessId,
    group: Group,
    walk: &dyn Fn(ProcessId) -> ProcessTree,
    read_modes: &dyn Fn(pty::Device) -> Option<Modes>,
) -> Front {
    let mut processes = walk(program);
    let front = processes.in_front(group);
    let said = of(initial_modes, &front, group.leader() == program);
    if said != Front::Interactive {
        return said;
    }
    let mut visited = [initial_device; RELAYS_MAX + 1];
    let Some((mut child_pid, mut terminal)) = processes.inner_behind(group, &visited[..1]) else {
        return Front::Interactive;
    };
    for hop in 1..=RELAYS_MAX {
        let modes = read_modes(terminal.device);
        let Some(inner) = terminal.front else {
            return behind(modes, &[]);
        };
        visited[hop] = terminal.device;
        processes = walk(child_pid);
        let front = processes.in_front(inner);
        let said = match modes {
            Some(current_modes) => match by_modes(current_modes, &front) {
                Front::Interactive => Front::Interactive,
                other => return other,
            },
            None => behind(None, &front),
        };
        let Some(next) = processes.inner_behind(inner, &visited[..=hop]) else {
            return said;
        };
        (child_pid, terminal) = next;
    }
    Front::Interactive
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
    if front.is_empty() {
        return false;
    }
    let mut all_shells = true;
    for process in front {
        match ProgramRole::of(&process.name) {
            ProgramRole::Interactive => return true,
            ProgramRole::Shell => {}
            ProgramRole::Relay | ProgramRole::Other => all_shells = false,
        }
    }
    all_shells
}

fn tree(root: ProcessId) -> ProcessTree {
    let Some(first) = process::process(root) else {
        return ProcessTree::bounded(Vec::new());
    };
    let mut processes = vec![first];
    let mut next = 0;
    while next < processes.len() {
        let pid = processes[next].pid;
        next += 1;
        for child in process::children(pid) {
            if processes.len() == PROCESSES_MAX {
                return ProcessTree::bounded(processes);
            }
            if processes.iter().any(|seen| seen.pid == child) {
                continue;
            }
            if let Some(child) = process::process(child).filter(|child| child.parent == Some(pid)) {
                processes.push(child);
            }
        }
    }
    ProcessTree::bounded(processes)
}

fn modes_at(device: pty::Device) -> Option<Modes> {
    let path = path_of(device);
    let flags = OFlags::RDONLY | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let terminal = rustix::fs::open(&path, flags, Mode::empty()).ok()?;
    if pty::Device::of(&terminal).ok()? != device {
        return None;
    }
    Modes::of(&terminal).ok()
}

#[cfg(target_os = "linux")]
fn path_of(device: pty::Device) -> PathBuf {
    PathBuf::from(format!("/dev/pts/{}", device.minor()))
}

#[cfg(target_os = "macos")]
fn path_of(device: pty::Device) -> PathBuf {
    PathBuf::from(format!("/dev/ttys{:03}", device.minor()))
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

    fn device(raw: u64) -> pty::Device {
        pty::Device::new(raw).unwrap()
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

    fn subtree(all: &[Process], root: ProcessId) -> ProcessTree {
        let Some(first) = all.iter().find(|process| process.pid == root).cloned() else {
            return ProcessTree::bounded(Vec::new());
        };
        let mut found = vec![first];
        let mut found_index = 0;
        while found_index < found.len() {
            let parent = found[found_index].pid;
            found_index += 1;
            for child in all.iter().filter(|process| process.parent == Some(parent)) {
                if !found.iter().any(|seen| seen.pid == child.pid) {
                    found.push(child.clone());
                }
            }
        }
        ProcessTree::bounded(found)
    }

    #[test]
    fn behind_sudo_a_shell_script_running_a_command_reads_as_working() {
        let outer = device(100);
        let inner = device(200);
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
        let outer = device(100);
        let middle = device(200);
        let inner = device(300);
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
                &|seen| (seen == middle).then_some(KEYS),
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

        let terminal_at = |raw: u64, front: Option<u32>| {
            Some(Terminal {
                device: device(raw),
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
                device(100),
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
                    device(100),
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
    fn relay_unwrapping_does_not_revisit_an_earlier_terminal() {
        use std::cell::Cell;

        let outer = device(100);
        let inner = device(200);
        let outer_terminal = Some(Terminal {
            device: outer,
            front: Some(group(200)),
        });
        let inner_terminal = Some(Terminal {
            device: inner,
            front: Some(group(201)),
        });
        let cyclic = vec![
            node(100, 1, 100, "fish", outer_terminal),
            node(200, 100, 200, "sudo", outer_terminal),
            node(201, 200, 201, "sudo", inner_terminal),
            node(202, 201, 202, "sudo", outer_terminal),
        ];
        let walks = Cell::new(0usize);
        let mode_reads = Cell::new(0usize);
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(200),
                &|root| {
                    walks.set(walks.get() + 1);
                    subtree(&cyclic, root)
                },
                &|_| {
                    mode_reads.set(mode_reads.get() + 1);
                    None
                },
            ),
            Front::Working
        );
        assert_eq!(walks.get(), 2);
        assert_eq!(mode_reads.get(), 1);
    }

    #[test]
    fn relay_with_no_inner_front_group_reads_from_modes_alone() {
        let outer = device(100);
        let inner = device(200);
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

    #[test]
    fn relay_on_outer_terminal_does_not_unwrap_a_child_program_s_own_pty() {
        let outer = device(100);
        let sub_pty = device(200);
        let outer_terminal = Some(Terminal {
            device: outer,
            front: Some(group(200)),
        });
        let sub_terminal = Some(Terminal {
            device: sub_pty,
            front: Some(group(203)),
        });
        let editor_with_terminal = vec![
            node(100, 1, 100, "fish", outer_terminal),
            node(200, 100, 200, "sudo", outer_terminal),
            node(201, 200, 200, "nvim", outer_terminal),
            node(202, 201, 202, "bash", sub_terminal),
            node(203, 202, 203, "sleep", sub_terminal),
        ];
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(200),
                &|root| subtree(&editor_with_terminal, root),
                &|_| None,
            ),
            Front::Interactive
        );

        let shell_with_background_relay = vec![
            node(100, 1, 100, "fish", outer_terminal),
            node(200, 100, 200, "sudo", outer_terminal),
            node(201, 200, 200, "bash", outer_terminal),
            node(202, 201, 202, "script", outer_terminal),
            node(203, 202, 203, "sleep", sub_terminal),
        ];
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(200),
                &|root| subtree(&shell_with_background_relay, root),
                &|_| None,
            ),
            Front::Interactive
        );
    }
}
