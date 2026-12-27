use std::collections::HashSet;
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
enum TerminalMode {
    Raw,
    HiddenLine,
    EchoedLine,
}

impl TerminalMode {
    const fn of(modes: Modes) -> TerminalMode {
        match (modes.lines, modes.echo) {
            (false, _) => Self::Raw,
            (true, false) => Self::HiddenLine,
            (true, true) => Self::EchoedLine,
        }
    }
}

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
    #[cfg(target_os = "linux")]
    let read_sleeps: Option<&dyn Fn(ProcessId) -> Option<String>> = Some(&process::sleeps);
    #[cfg(target_os = "macos")]
    let read_sleeps: Option<&dyn Fn(ProcessId) -> Option<String>> = None;
    of_terminal_with(
        snapshot.modes,
        snapshot.device,
        program,
        group,
        &tree,
        &modes_at,
        read_sleeps,
    )
}

fn known_without_walk(modes: Modes, shell: bool, has_sleeps: bool) -> Option<Front> {
    match TerminalMode::of(modes) {
        TerminalMode::Raw if shell => Some(Front::Asking),
        TerminalMode::HiddenLine => Some(Front::Asking),
        TerminalMode::EchoedLine if !has_sleeps => Some(Front::Working),
        TerminalMode::Raw | TerminalMode::EchoedLine => None,
    }
}

fn of_terminal_with(
    initial_modes: Modes,
    initial_device: pty::Device,
    program: ProcessId,
    group: Group,
    walk: &dyn Fn(ProcessId, pty::Device) -> ProcessTree,
    read_modes: &dyn Fn(pty::Device) -> Option<Modes>,
    read_sleeps: Option<&dyn Fn(ProcessId) -> Option<String>>,
) -> Front {
    let shell = group.leader() == program;
    if let Some(known) = known_without_walk(initial_modes, shell, read_sleeps.is_some()) {
        return known;
    }
    let mut processes = walk(program, initial_device);
    let front = processes.in_front(group);
    let said = of(initial_modes, &front, shell, read_sleeps);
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
            return behind(modes, &[], read_sleeps);
        };
        if let Some(current_modes) = modes
            && let Some(known) = known_without_walk(current_modes, false, read_sleeps.is_some())
        {
            return known;
        }
        visited[hop] = terminal.device;
        processes = walk(child_pid, terminal.device);
        let front = processes.in_front(inner);
        let said = match modes {
            Some(current_modes) => match by_modes(current_modes, &front, read_sleeps) {
                Front::Interactive => Front::Interactive,
                other => return other,
            },
            None => behind(None, &front, read_sleeps),
        };
        let Some(next) = processes.inner_behind(inner, &visited[..=hop]) else {
            return said;
        };
        (child_pid, terminal) = next;
    }
    Front::Interactive
}

fn of(
    modes: Modes,
    front: &[&Process],
    shell: bool,
    read_sleeps: Option<&dyn Fn(ProcessId) -> Option<String>>,
) -> Front {
    match by_modes(modes, front, read_sleeps) {
        Front::Interactive if shell => Front::Asking,
        front => front,
    }
}

fn is_reading(
    front: &[&Process],
    read_sleeps: Option<&dyn Fn(ProcessId) -> Option<String>>,
) -> bool {
    let Some(read_sleeps) = read_sleeps else {
        return false;
    };
    front.iter().any(|process| {
        read_sleeps(process.pid)
            .as_deref()
            .is_some_and(|sleeps| READING.contains(&sleeps))
    })
}

fn by_modes(
    modes: Modes,
    front: &[&Process],
    read_sleeps: Option<&dyn Fn(ProcessId) -> Option<String>>,
) -> Front {
    match TerminalMode::of(modes) {
        TerminalMode::Raw => Front::Interactive,
        TerminalMode::HiddenLine => Front::Asking,
        TerminalMode::EchoedLine if is_reading(front, read_sleeps) => Front::Asking,
        TerminalMode::EchoedLine => Front::Working,
    }
}

fn behind(
    modes: Option<Modes>,
    front: &[&Process],
    read_sleeps: Option<&dyn Fn(ProcessId) -> Option<String>>,
) -> Front {
    if let Some(modes) = modes {
        return by_modes(modes, front, read_sleeps);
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

fn tree(root: ProcessId, device: pty::Device) -> ProcessTree {
    tree_with(root, device, &process::process, &process::children)
}

fn tree_with(
    root: ProcessId,
    device: pty::Device,
    read_process: &dyn Fn(ProcessId) -> Option<Process>,
    read_children: &dyn Fn(ProcessId) -> Vec<ProcessId>,
) -> ProcessTree {
    let Some(first) = read_process(root) else {
        return ProcessTree::bounded(Vec::new());
    };
    let mut seen = HashSet::from([first.pid]);
    let mut processes = vec![first];
    let mut next = 0;
    while next < processes.len() && processes.len() < PROCESSES_MAX {
        let pid = processes[next].pid;
        let foreign_terminal = processes[next]
            .terminal
            .is_some_and(|terminal| terminal.device != device);
        next += 1;
        if foreign_terminal {
            continue;
        }
        for child in read_children(pid) {
            if seen.contains(&child) {
                continue;
            }
            if let Some(child) = read_process(child).filter(|child| child.parent == Some(pid)) {
                seen.insert(child.pid);
                processes.push(child);
                if processes.len() == PROCESSES_MAX {
                    return ProcessTree::bounded(processes);
                }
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

    fn process(pid: u32, name: &str) -> Process {
        let pid = ProcessId::new(pid).unwrap();
        Process {
            pid,
            parent: ProcessId::new(1),
            group: Group::of_process(pid),
            name: name.to_owned(),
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

    const NO_SLEEPS: Option<&dyn Fn(ProcessId) -> Option<String>> = None;

    #[test]
    fn the_modes_and_a_read_say_what_the_command_does() {
        let sleeping = process(2, "sleep");
        let reading = process(3, "python3");
        let socket = process(4, "curl");
        let sleeps = |target: ProcessId| match target.get() {
            2 => Some("hrtimer_nanosleep".to_owned()),
            3 => Some("n_tty_read".to_owned()),
            4 => Some("wait_woken".to_owned()),
            _ => None,
        };
        assert_eq!(
            of(KEYS, &[&sleeping], false, Some(&sleeps)),
            Front::Interactive
        );
        assert_eq!(
            of(HIDDEN, &[&sleeping], false, Some(&sleeps)),
            Front::Asking
        );
        assert_eq!(
            of(LINES, &[&sleeping], false, Some(&sleeps)),
            Front::Working
        );
        assert_eq!(
            of(LINES, &[&sleeping, &reading], false, Some(&sleeps)),
            Front::Asking
        );
        assert_eq!(of(LINES, &[&socket], false, Some(&sleeps)), Front::Asking);
    }

    #[test]
    fn the_shell_in_front_a_key_at_a_time_asks() {
        let fish = process(2, "fish");
        assert_eq!(of(KEYS, &[&fish], true, NO_SLEEPS), Front::Asking);
        assert_eq!(of(LINES, &[&fish], true, NO_SLEEPS), Front::Working);
    }

    #[test]
    fn behind_a_relay_a_root_terminal_goes_by_the_program_s_name() {
        let vim = process(2, "vim");
        let make = process(3, "make");
        let bash = process(4, "bash");
        let zsh = process(5, "zsh");
        let nix = process(6, "nix");
        let rg = process(7, "rg");
        let ssh = process(8, "ssh");
        assert_eq!(behind(None, &[], NO_SLEEPS), Front::Working);
        assert_eq!(behind(None, &[&vim], NO_SLEEPS), Front::Interactive);
        assert_eq!(behind(None, &[&vim, &rg], NO_SLEEPS), Front::Interactive);
        assert_eq!(behind(None, &[&make], NO_SLEEPS), Front::Working);
        assert_eq!(behind(None, &[&bash], NO_SLEEPS), Front::Interactive);
        assert_eq!(behind(None, &[&bash, &zsh], NO_SLEEPS), Front::Interactive);
        assert_eq!(behind(None, &[&bash, &nix], NO_SLEEPS), Front::Working);
        assert_eq!(
            behind(None, &[&bash, &nix, &zsh], NO_SLEEPS),
            Front::Working
        );
        assert_eq!(behind(None, &[&bash, &vim], NO_SLEEPS), Front::Interactive);
        assert_eq!(behind(None, &[&bash, &ssh], NO_SLEEPS), Front::Interactive);
        assert_eq!(behind(Some(HIDDEN), &[&make], NO_SLEEPS), Front::Asking);
        assert_eq!(behind(Some(KEYS), &[&make], NO_SLEEPS), Front::Interactive);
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
            stopped: false,
            terminal,
        }
    }

    fn subtree(all: &[Process], root: ProcessId, current_device: pty::Device) -> ProcessTree {
        tree_with(
            root,
            current_device,
            &|target| all.iter().find(|process| process.pid == target).cloned(),
            &|parent| {
                all.iter()
                    .filter(|process| process.parent == Some(parent))
                    .map(|process| process.pid)
                    .collect()
            },
        )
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
                &|root, current| subtree(&working_tree, root, current),
                &|_| None,
                NO_SLEEPS,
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
                &|root, current| subtree(&interactive_shell, root, current),
                &|_| None,
                NO_SLEEPS,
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
                &|root, current| subtree(&nested_working, root, current),
                &|seen| (seen == middle).then_some(KEYS),
                NO_SLEEPS,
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
                &|root, current| subtree(&nested_interactive, root, current),
                &|_| None,
                NO_SLEEPS,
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
                &|root, current| {
                    walks.set(walks.get() + 1);
                    subtree(&at_limit, root, current)
                },
                &|_| {
                    mode_reads.set(mode_reads.get() + 1);
                    None
                },
                NO_SLEEPS,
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
                    &|root, current| {
                        walks.set(walks.get() + 1);
                        subtree(&over_limit, root, current)
                    },
                    &|_| {
                        mode_reads.set(mode_reads.get() + 1);
                        None
                    },
                    NO_SLEEPS,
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
                &|root, current| {
                    walks.set(walks.get() + 1);
                    subtree(&cyclic, root, current)
                },
                &|_| {
                    mode_reads.set(mode_reads.get() + 1);
                    None
                },
                NO_SLEEPS,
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
                &|root, current| subtree(&tree, root, current),
                &|_| None,
                NO_SLEEPS,
            ),
            Front::Working
        );
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(200),
                &|root, current| subtree(&tree, root, current),
                &|_| Some(HIDDEN),
                NO_SLEEPS,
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
                &|root, current| subtree(&editor_with_terminal, root, current),
                &|_| None,
                NO_SLEEPS,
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
                &|root, current| subtree(&shell_with_background_relay, root, current),
                &|_| None,
                NO_SLEEPS,
            ),
            Front::Interactive
        );
    }

    #[test]
    fn raw_shell_and_hidden_echo_prompts_short_circuit_without_walking() {
        use std::cell::Cell;

        let outer = device(100);
        let walks = Cell::new(0usize);
        let sleeps_reads = Cell::new(0usize);
        let count_sleeps = |_: ProcessId| {
            sleeps_reads.set(sleeps_reads.get() + 1);
            None
        };

        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(100),
                &|_, _| {
                    walks.set(walks.get() + 1);
                    ProcessTree::bounded(Vec::new())
                },
                &|_| None,
                Some(&count_sleeps),
            ),
            Front::Asking
        );
        assert_eq!(walks.get(), 0);
        assert_eq!(sleeps_reads.get(), 0);

        assert_eq!(
            of_terminal_with(
                HIDDEN,
                outer,
                pid(100),
                group(200),
                &|_, _| {
                    walks.set(walks.get() + 1);
                    ProcessTree::bounded(Vec::new())
                },
                &|_| None,
                Some(&count_sleeps),
            ),
            Front::Asking
        );
        assert_eq!(walks.get(), 0);
        assert_eq!(sleeps_reads.get(), 0);

        assert_eq!(
            of_terminal_with(
                LINES,
                outer,
                pid(100),
                group(200),
                &|_, _| {
                    walks.set(walks.get() + 1);
                    ProcessTree::bounded(Vec::new())
                },
                &|_| None,
                NO_SLEEPS,
            ),
            Front::Working
        );
        assert_eq!(walks.get(), 0);

        let inner = device(200);
        let outer_terminal = Some(Terminal {
            device: outer,
            front: Some(group(200)),
        });
        let inner_terminal = Some(Terminal {
            device: inner,
            front: Some(group(202)),
        });
        let relayed = vec![
            node(100, 1, 100, "fish", outer_terminal),
            node(200, 100, 200, "sudo", outer_terminal),
            node(201, 200, 201, "sudo", inner_terminal),
        ];
        for (inner_modes, sleeps, expected) in [
            (
                HIDDEN,
                Some(&count_sleeps as &dyn Fn(ProcessId) -> Option<String>),
                Front::Asking,
            ),
            (LINES, NO_SLEEPS, Front::Working),
        ] {
            walks.set(0);
            assert_eq!(
                of_terminal_with(
                    KEYS,
                    outer,
                    pid(100),
                    group(200),
                    &|root, current| {
                        walks.set(walks.get() + 1);
                        subtree(&relayed, root, current)
                    },
                    &|_| Some(inner_modes),
                    sleeps,
                ),
                expected
            );
            assert_eq!(walks.get(), 1);
        }
        assert_eq!(sleeps_reads.get(), 0);
    }

    #[test]
    fn sleeps_is_queried_lazily_only_in_canonical_echo_mode_for_front_group() {
        use std::cell::RefCell;

        let outer = device(100);
        let outer_terminal = Some(Terminal {
            device: outer,
            front: Some(group(200)),
        });
        let processes = vec![
            node(100, 1, 100, "fish", outer_terminal),
            node(150, 100, 150, "bg", outer_terminal),
            node(200, 100, 200, "sh", outer_terminal),
            node(201, 200, 200, "python3", outer_terminal),
            node(202, 201, 200, "helper", outer_terminal),
        ];

        let queried = RefCell::new(Vec::new());
        let always_reading = |target: ProcessId| {
            queried.borrow_mut().push(target);
            Some("n_tty_read".to_owned())
        };
        assert_eq!(
            of_terminal_with(
                KEYS,
                outer,
                pid(100),
                group(200),
                &|root, current| subtree(&processes, root, current),
                &|_| None,
                Some(&always_reading),
            ),
            Front::Interactive
        );
        assert!(queried.borrow().is_empty());

        let python_reading = |target: ProcessId| {
            queried.borrow_mut().push(target);
            if target == pid(201) {
                Some("n_tty_read".to_owned())
            } else {
                Some("hrtimer_nanosleep".to_owned())
            }
        };
        assert_eq!(
            of_terminal_with(
                LINES,
                outer,
                pid(100),
                group(200),
                &|root, current| subtree(&processes, root, current),
                &|_| None,
                Some(&python_reading),
            ),
            Front::Asking
        );
        assert_eq!(*queried.borrow(), vec![pid(200), pid(201)]);

        queried.borrow_mut().clear();
        let all_sleeping = |target: ProcessId| {
            queried.borrow_mut().push(target);
            Some("hrtimer_nanosleep".to_owned())
        };
        assert_eq!(
            of_terminal_with(
                LINES,
                outer,
                pid(100),
                group(200),
                &|root, current| subtree(&processes, root, current),
                &|_| None,
                Some(&all_sleeping),
            ),
            Front::Working
        );
        assert_eq!(*queried.borrow(), vec![pid(200), pid(201), pid(202)]);
    }

    #[test]
    fn tree_stops_querying_children_once_processes_max_is_reached() {
        use std::cell::Cell;
        use std::collections::HashMap;

        let outer = device(100);
        let outer_terminal = Some(Terminal {
            device: outer,
            front: Some(group(100)),
        });
        let total = PROCESSES_MAX + 64;
        let mut by_pid = HashMap::with_capacity(total);
        let mut by_parent: HashMap<ProcessId, Vec<ProcessId>> = HashMap::new();
        by_pid.insert(pid(100), node(100, 1, 100, "fish", outer_terminal));
        for raw in 101..u32::try_from(100 + total).unwrap() {
            let parent_raw = 100 + (raw - 101) / 4;
            let p = node(raw, parent_raw, 200, "worker", outer_terminal);
            by_parent.entry(pid(parent_raw)).or_default().push(p.pid);
            by_pid.insert(p.pid, p);
        }

        let children_calls = Cell::new(0usize);
        let walked = tree_with(
            pid(100),
            outer,
            &|target| by_pid.get(&target).cloned(),
            &|parent| {
                children_calls.set(children_calls.get() + 1);
                by_parent.get(&parent).cloned().unwrap_or_default()
            },
        );
        assert_eq!(walked.0.len(), PROCESSES_MAX);
        assert_eq!(children_calls.get(), (PROCESSES_MAX - 1).div_ceil(4));
    }

    #[test]
    fn tree_prunes_foreign_pty_subtrees_while_keeping_relay_targets_and_deduplicating() {
        use std::cell::RefCell;

        let outer = device(100);
        let foreign = device(200);
        let outer_terminal = Some(Terminal {
            device: outer,
            front: Some(group(200)),
        });
        let foreign_terminal = Some(Terminal {
            device: foreign,
            front: Some(group(300)),
        });
        let all = [
            node(100, 1, 100, "fish", outer_terminal),
            node(200, 100, 200, "sudo", outer_terminal),
            node(210, 200, 210, "helper", None),
            node(300, 210, 300, "sudo", foreign_terminal),
            node(301, 300, 301, "bash", foreign_terminal),
            node(302, 301, 301, "sleep", foreign_terminal),
        ];

        let children_queried = RefCell::new(Vec::new());
        let process_queried = RefCell::new(Vec::new());
        let walked = tree_with(
            pid(100),
            outer,
            &|target| {
                process_queried.borrow_mut().push(target);
                all.iter().find(|process| process.pid == target).cloned()
            },
            &|parent| {
                children_queried.borrow_mut().push(parent);
                let mut kids: Vec<ProcessId> = all
                    .iter()
                    .filter(|process| process.parent == Some(parent))
                    .map(|process| process.pid)
                    .collect();
                if let Some(&first) = kids.first() {
                    kids.push(first);
                }
                kids
            },
        );

        let walked_pids: Vec<ProcessId> = walked.0.iter().map(|process| process.pid).collect();
        assert_eq!(walked_pids, vec![pid(100), pid(200), pid(210), pid(300)]);
        assert_eq!(
            *children_queried.borrow(),
            vec![pid(100), pid(200), pid(210)]
        );
        assert_eq!(
            *process_queried.borrow(),
            vec![pid(100), pid(200), pid(210), pid(300)]
        );
        assert_eq!(
            walked.inner_behind(group(200), &[outer]),
            Some((
                pid(300),
                Terminal {
                    device: foreign,
                    front: Some(group(300)),
                }
            ))
        );
    }

    #[test]
    #[ignore = "benchmark; run with --ignored --nocapture"]
    fn benchmark_front_detection_synthetic_and_live() {
        use std::collections::HashMap;
        use std::process::Child;

        use lune_waits::Began;

        use crate::asked::{AbsoluteCwd, Size, SpawnSpec};
        use crate::pty::Pty;

        struct ChildGroup(Child);

        impl Drop for ChildGroup {
            fn drop(&mut self) {
                let leader = rustix::process::Pid::from_child(&self.0);
                let _ = rustix::process::kill_process_group(leader, rustix::process::Signal::KILL);
                let _ = self.0.wait();
            }
        }

        let outer = device(100);
        let outer_terminal = Some(Terminal {
            device: outer,
            front: Some(group(100)),
        });
        let mut by_pid = HashMap::with_capacity(PROCESSES_MAX);
        let mut by_parent: HashMap<ProcessId, Vec<ProcessId>> = HashMap::new();
        by_pid.insert(pid(100), node(100, 1, 100, "fish", outer_terminal));
        for raw in 101..u32::try_from(100 + PROCESSES_MAX).unwrap() {
            let parent_raw = 100 + (raw - 101) / 4;
            let p = node(raw, parent_raw, 200, "worker", outer_terminal);
            by_parent.entry(pid(parent_raw)).or_default().push(p.pid);
            by_pid.insert(p.pid, p);
        }

        let synthetic_iters = 500usize;
        let t_syn = Began::now();
        let mut total_nodes = 0usize;
        for _ in 0..synthetic_iters {
            let walked = tree_with(
                pid(100),
                outer,
                &|target| by_pid.get(&target).cloned(),
                &|parent| by_parent.get(&parent).cloned().unwrap_or_default(),
            );
            total_nodes += walked.0.len();
        }
        let syn_lasted = t_syn.lasted();
        assert_eq!(total_nodes, synthetic_iters * PROCESSES_MAX);
        eprintln!("synthetic_512: {synthetic_iters} walks in {syn_lasted:?}");

        let pty = Pty::opened(Size::new(80, 24).unwrap()).expect("pty opens");
        let spec = SpawnSpec {
            cwd: AbsoluteCwd::of_path("/".to_owned()).unwrap(),
            program: "/bin/sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                "for i in $(seq 1 30); do sleep 30 & done; wait".to_owned(),
            ],
        };
        let child = ChildGroup(pty.spawned(&spec, &[]).expect("sh starts").child());
        let root = pid(child.0.id());
        let live_device = pty.device();
        lune_waits::eventually("30 children spawn", || {
            (tree(root, live_device).0.len() >= 31).then_some(())
        });

        let shell_group = Group::of_process(root);
        let other_group = group(if root.get() == 1 { 2 } else { 1 });
        let live_iters = 100usize;
        for (label, modes, target_group) in [
            ("raw_shell", KEYS, shell_group),
            ("hidden_echo", HIDDEN, other_group),
            ("raw_tui", KEYS, other_group),
            ("canon_echo", LINES, shell_group),
        ] {
            let snap = Snapshot {
                modes,
                device: live_device,
            };
            let t_live = Began::now();
            let mut last = Front::Working;
            for _ in 0..live_iters {
                last = of_terminal(snap, root, target_group);
            }
            let live_lasted = t_live.lasted();
            eprintln!("live_30_{label}: {live_iters} calls in {live_lasted:?} -> {last:?}");
        }
    }
}
