use lune_protocol::process::{EXEC_STRINGS_BYTES_MAX, laid_in_procargs};

use crate::pty::Device;

use super::{CHILDREN_MAX, Group, OwnerInfo, Process, ProcessId, Terminal};

pub use lune_macos_proc::same_root;

const NO_DEVICE: u32 = u32::MAX;

pub fn process(pid: ProcessId) -> Option<Process> {
    let info = lune_macos_proc::bsd_info(pid.as_signed()).ok()??;
    let read_pid = ProcessId::new(info.pbi_pid)?;
    assert_eq!(read_pid, pid, "proc_pidinfo said another process");
    let group = Group::new(info.pbi_pgid)?;
    let terminal = Device::new(u64::from(info.e_tdev)).map(|device| Terminal {
        device,
        front: Group::new(info.e_tpgid),
    });
    Some(Process {
        pid: read_pid,
        parent: ProcessId::new(info.pbi_ppid),
        group,
        name: lune_macos_proc::c_char_array_to_string(&info.pbi_comm),
        sleeps: String::new(),
        stopped: info.pbi_status == libc::SSTOP,
        terminal,
    })
}

pub fn sleeps(_pid: ProcessId) -> String {
    String::new()
}

pub fn children(pid: ProcessId) -> Vec<ProcessId> {
    lune_macos_proc::child_pids(pid.as_signed(), CHILDREN_MAX)
        .into_iter()
        .filter_map(ProcessId::from_signed)
        .collect()
}

pub fn argv(pid: ProcessId) -> Option<Vec<String>> {
    let bytes = lune_macos_proc::procargs(pid.as_signed(), EXEC_STRINGS_BYTES_MAX).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let argv = laid_in_procargs(&bytes).ok()?.argv;
    (!argv.is_empty()).then(|| {
        argv.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    })
}

pub fn owner_info(pid: u32) -> Option<OwnerInfo> {
    let native = libc::pid_t::try_from(pid).ok()?;
    let info = lune_macos_proc::bsd_info(native).ok()??;
    if info.pbi_status == libc::SZOMB {
        return None;
    }
    let name = lune_macos_proc::c_char_array_to_string(&info.pbi_comm);
    let proc_start = format!("{}:{}", info.pbi_start_tvsec, info.pbi_start_tvusec);
    let terminal_device = (info.e_tdev != NO_DEVICE).then(|| u64::from(info.e_tdev));
    let exe = lune_macos_proc::pid_exe(pid);
    let cwd = lune_macos_proc::vnode_paths(pid)
        .map(|paths| paths.cwd)
        .filter(|cwd| !cwd.is_empty());
    Some(OwnerInfo {
        pid: info.pbi_pid,
        parent: info.pbi_ppid,
        uid: info.pbi_ruid,
        euid: info.pbi_uid,
        proc_start,
        name,
        exe,
        cwd,
        terminal_device,
    })
}
