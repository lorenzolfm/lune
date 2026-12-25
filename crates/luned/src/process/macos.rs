use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use lune_protocol::forwards::Port;

use super::AgentPid;
use std::ptr;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::event::kqueue::{Event, EventFilter, EventFlags, ProcessEvents, kevent, kqueue};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process};
use sysinfo::{Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use lune_protocol::process::{EXEC_STRINGS_BYTES_MAX, laid_in_procargs};
use lune_protocol::program_resume::ProcessArgv;

use super::{
    CpuSpent, Found, Id, Mine, OPEN_FILES_MAX, ProcessMeta, SPURIOUS_WAKES_MAX, Start,
    TREE_PROCESSES_MAX, Unended, Unread, Unreadable, open_files_over, program_named, readable_fd,
};

fn with<T>(pid: u32, refresh: ProcessRefreshKind, read: impl FnOnce(&Process) -> T) -> Option<T> {
    static SELECTED: LazyLock<Mutex<System>> = LazyLock::new(|| Mutex::new(System::new()));

    let mut system = SELECTED.lock().unwrap_or_else(PoisonError::into_inner);
    let pid = sysinfo::Pid::from_u32(pid);
    if system.processes().len() == TREE_PROCESSES_MAX && system.process(pid).is_none() {
        *system = System::new();
    }
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, refresh);
    assert!(system.processes().len() <= TREE_PROCESSES_MAX);
    system.process(pid).map(read)
}

fn start_at(seconds: u64) -> Option<Start> {
    Start::spelled(lstart(i64::try_from(seconds).ok()?))
}

fn start_seconds(pid: u32) -> Option<u64> {
    let native = Pid::from_raw(i32::try_from(pid).ok()?)?;
    match bsd_info_including_zombie(native) {
        Ok(Some(bsd)) if bsd.pbi_status != libc::SZOMB => Some(bsd.pbi_start_tvsec),
        Err(ProcessStateError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied => {
            lune_macos_proc::kern_proc_start(native.as_raw_pid())
                .ok()
                .flatten()
        }
        Ok(_) | Err(_) => None,
    }
}

#[must_use]
pub fn start(pid: u32) -> Option<Start> {
    start_at(start_seconds(pid)?)
}

#[must_use]
pub fn cpu_spent(pid: AgentPid) -> Option<CpuSpent> {
    let millis = with(
        pid.get(),
        ProcessRefreshKind::nothing().with_cpu(),
        Process::accumulated_cpu_time,
    )?;
    Some(CpuSpent {
        own: Duration::from_millis(millis),
        reaped: Duration::ZERO,
    })
}

#[must_use]
pub fn started(pid: u32) -> Option<SystemTime> {
    let secs = start_seconds(pid)?;
    UNIX_EPOCH.checked_add(Duration::from_secs(secs.checked_add(1)?))
}

pub fn cwd(pid: u32) -> Result<PathBuf, Unread> {
    match lune_macos_proc::cwd(pid) {
        Some(cwd) => Ok(cwd),
        None if exiting(pid) => Err(Unread::Gone),
        None => Err(Unread::Failed(format!(
            "macOS does not say where {pid} runs"
        ))),
    }
}

const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;

#[repr(C)]
struct FileInfo {
    open_flags: u32,
    status: u32,
    offset: libc::off_t,
    kind: i32,
    guard_flags: u32,
}

#[repr(C)]
struct VnodeFdInfoWithPath {
    file: FileInfo,
    vnode: libc::vnode_info_path,
}

const _: () = assert!(size_of::<FileInfo>() == 24);
const _: () = assert!(
    size_of::<VnodeFdInfoWithPath>() == size_of::<FileInfo>() + size_of::<libc::vnode_info_path>()
);

const OPEN_FDS_MAX: usize = OPEN_FILES_MAX + 1;

const OPEN_FDS_BYTES_MAX: usize = OPEN_FDS_MAX * size_of::<libc::proc_fdinfo>();

const _: () = assert!(OPEN_FDS_BYTES_MAX <= libc::c_int::MAX.cast_unsigned() as usize);

pub fn open_files(pid: u32, limit: usize) -> Result<Vec<PathBuf>, Unread> {
    assert!(limit <= OPEN_FILES_MAX);
    let Ok(native) = libc::c_int::try_from(pid) else {
        return Err(Unread::Failed(format!("pid {pid} does not fit a c_int")));
    };
    let fds = open_fds(native, limit + 1).map_err(|error| unread(pid, &error))?;
    if fds.len() > limit {
        return Err(open_files_over(limit));
    }
    let mut files = Vec::new();
    for fd in &fds {
        if fd.proc_fdtype == libc::PROX_FDTYPE_VNODE.cast_unsigned() {
            match fd_path(native, fd) {
                Ok(Some(path)) => files.push(path),
                Ok(None) => {}
                Err(error) => return Err(unread(pid, &error)),
            }
        }
    }
    assert!(files.len() <= limit);
    Ok(files)
}

#[expect(
    unsafe_code,
    reason = "errno is cleared before proc_pidinfo, which writes at most the bytes it is told into \
              `fds`, whose length says so"
)]
fn open_fds(native: libc::c_int, most: usize) -> io::Result<Vec<libc::proc_fdinfo>> {
    assert!(most <= OPEN_FDS_MAX);
    let each = size_of::<libc::proc_fdinfo>();
    let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(most);
    let size = libc::c_int::try_from(most * each).expect("the list fits a c_int");
    let (read, error) = unsafe {
        *libc::__error() = 0;
        let into = fds.as_mut_ptr().cast();
        let read = libc::proc_pidinfo(native, libc::PROC_PIDLISTFDS, 0, into, size);
        let error = (read <= 0).then(io::Error::last_os_error);
        (read, error)
    };
    if let Some(error) = error {
        if read == 0 && error.raw_os_error() == Some(0) {
            return Ok(Vec::new());
        }
        return Err(error);
    }
    let read = usize::try_from(read).expect("a positive c_int fits a usize");
    assert_eq!(read % each, 0, "proc_pidinfo lists whole entries");
    let count = read / each;
    assert!(count <= most);
    unsafe { fds.set_len(count) };
    Ok(fds)
}

const FD_CLOSED_SINCE_LISTED: [libc::c_int; 3] = [libc::EBADF, libc::ENOTSUP, libc::ENOENT];

#[expect(
    unsafe_code,
    reason = "proc_pidfdinfo writes at most `size` bytes into `held`, which is that long"
)]
fn fd_path(native: libc::c_int, fd: &libc::proc_fdinfo) -> io::Result<Option<PathBuf>> {
    let size = libc::c_int::try_from(size_of::<VnodeFdInfoWithPath>()).expect("it fits a c_int");
    let (read, held) = unsafe {
        let mut held: VnodeFdInfoWithPath = std::mem::zeroed();
        let into = (&raw mut held).cast();
        let read = libc::proc_pidfdinfo(native, fd.proc_fd, PROC_PIDFDVNODEPATHINFO, into, size);
        (read, held)
    };
    if read <= 0 {
        let error = io::Error::last_os_error();
        let closed = error
            .raw_os_error()
            .is_some_and(|errno| FD_CLOSED_SINCE_LISTED.contains(&errno));
        return if closed { Ok(None) } else { Err(error) };
    }
    if read != size {
        return Err(io::Error::other(format!(
            "proc_pidfdinfo wrote {read} bytes of {size}"
        )));
    }
    let bytes: Vec<u8> = held
        .vnode
        .vip_path
        .as_flattened()
        .iter()
        .map(|ch| ch.cast_unsigned())
        .take_while(|byte| *byte != 0)
        .collect();
    let path = PathBuf::from(OsString::from_vec(bytes));
    Ok(path.is_absolute().then_some(path))
}

pub fn environ(pid: u32) -> Result<Vec<OsString>, Unread> {
    let procargs = procargs(pid)?;
    laid_in_procargs(&procargs)
        .and_then(|laid| laid.environ())
        .map_err(unparsed)
}

#[must_use]
pub fn parent(pid: u32) -> Option<u32> {
    bsd_info(pid).map(|bsd| bsd.pbi_ppid)
}

#[must_use]
pub fn meta(pid: u32) -> Option<ProcessMeta> {
    let bsd = bsd_info(pid)?;
    let name = lune_macos_proc::c_char_array_to_string(&bsd.pbi_comm);
    let exe = lune_macos_proc::pid_exe(pid);
    let argv = procargs(pid).ok().and_then(|raw| {
        let laid = laid_in_procargs(&raw).ok()?;
        (!laid.argv.is_empty()).then(|| {
            let words: Vec<String> = laid
                .argv
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            ProcessArgv::bounded(words)
        })
    });
    Some(ProcessMeta {
        pid: bsd.pbi_pid,
        parent: bsd.pbi_ppid,
        uid: bsd.pbi_ruid,
        euid: bsd.pbi_uid,
        name,
        exe,
        argv,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartTime {
    secs: u64,
    usecs: u64,
}

impl fmt::Display for StartTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:06}", self.secs, self.usecs)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveState {
    Idle,
    Run,
    Sleep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessState {
    Stopped,
    Active(ActiveState),
    Zombie,
}

#[derive(Debug)]
pub enum ProcessStateError {
    Io(io::Error),
    ShortRead { expected: usize, actual: usize },
    UnknownStatus(u32),
}

impl fmt::Display for ProcessStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcessStateError::Io(error) => write!(f, "proc_pidinfo failed: {error}"),
            ProcessStateError::ShortRead { expected, actual } => write!(
                f,
                "proc_pidinfo returned {actual} bytes, expected {expected}"
            ),
            ProcessStateError::UnknownStatus(raw) => {
                write!(f, "proc_pidinfo returned unknown process status {raw}")
            }
        }
    }
}

impl std::error::Error for ProcessStateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProcessStateError::Io(error) => Some(error),
            ProcessStateError::ShortRead { .. } | ProcessStateError::UnknownStatus(_) => None,
        }
    }
}

pub fn state(pid: Pid) -> Result<Option<(StartTime, ProcessState)>, ProcessStateError> {
    let Some(bsd) = bsd_info_including_zombie(pid)? else {
        return Ok(None);
    };
    let start = StartTime {
        secs: bsd.pbi_start_tvsec,
        usecs: bsd.pbi_start_tvusec,
    };
    let state = match bsd.pbi_status {
        libc::SSTOP => ProcessState::Stopped,
        libc::SZOMB => ProcessState::Zombie,
        libc::SIDL => ProcessState::Active(ActiveState::Idle),
        libc::SRUN => ProcessState::Active(ActiveState::Run),
        libc::SSLEEP => ProcessState::Active(ActiveState::Sleep),
        other => return Err(ProcessStateError::UnknownStatus(other)),
    };
    Ok(Some((start, state)))
}

fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    let pid = i32::try_from(pid).ok().and_then(Pid::from_raw)?;
    bsd_info_including_zombie(pid)
        .ok()?
        .filter(|bsd| bsd.pbi_status != libc::SZOMB)
}

fn bsd_info_including_zombie(pid: Pid) -> Result<Option<libc::proc_bsdinfo>, ProcessStateError> {
    lune_macos_proc::bsd_info(pid.as_raw_pid()).map_err(|error| match error {
        lune_macos_proc::BsdInfoError::Io(io) => ProcessStateError::Io(io),
        lune_macos_proc::BsdInfoError::ShortRead { expected, actual } => {
            ProcessStateError::ShortRead { expected, actual }
        }
    })
}

pub use lune_macos_proc::same_root;

fn unparsed(why: &str) -> Unread {
    Unread::Failed(why.to_owned())
}

const REPLACED_WITHIN: Duration = Duration::from_secs(5);

const REPLACED_LOOK: Duration = Duration::from_millis(5);

const _: () = assert!(REPLACED_LOOK.as_millis() < REPLACED_WITHIN.as_millis());

fn procargs(pid: u32) -> Result<Vec<u8>, Unread> {
    let Ok(native) = libc::pid_t::try_from(pid) else {
        return Err(Unread::Failed(format!("pid {pid} does not fit a c_int")));
    };
    let until = Instant::now() + REPLACED_WITHIN;
    loop {
        let error = match lune_macos_proc::procargs(native, EXEC_STRINGS_BYTES_MAX) {
            Ok(bytes) => return Ok(bytes),
            Err(lune_macos_proc::ProcargsError::Io(error)) => error,
            Err(lune_macos_proc::ProcargsError::TooLarge { size, limit }) => {
                return Err(Unread::Failed(format!(
                    "KERN_PROCARGS2 of {size} bytes runs past the {limit} exec lays out"
                )));
            }
        };
        let may_answer_yet = exec_may_replace(pid, &error) && Instant::now() < until;
        let why = unread(pid, &error);
        if !may_answer_yet || matches!(why, Unread::Gone) {
            return Err(why);
        }
        thread::sleep(REPLACED_LOOK);
    }
}

fn exec_may_replace(pid: u32, error: &io::Error) -> bool {
    let without_memory = matches!(Errno::from_io_error(error), Some(Errno::INVAL | Errno::IO));
    let mine = rustix::process::geteuid().as_raw();
    without_memory && bsd_info(pid).is_some_and(|bsd| bsd.pbi_uid == mine)
}

const PROC_FLAG_INEXIT: u32 = 0x4;

fn exiting(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return false;
    };
    match bsd_info_including_zombie(pid) {
        Ok(None) => true,
        Ok(Some(bsd)) => bsd.pbi_status == libc::SZOMB || bsd.pbi_flags & PROC_FLAG_INEXIT != 0,
        Err(_) => false,
    }
}

fn unread(pid: u32, error: &io::Error) -> Unread {
    let errno = Errno::from_io_error(error);
    let ended = matches!(errno, Some(Errno::INVAL | Errno::IO)) && exiting(pid);
    if ended || errno == Some(Errno::SRCH) {
        Unread::Gone
    } else {
        Unread::Failed(error.to_string())
    }
}

#[must_use]
pub(super) fn listed<P: Copy>(programs: &[(P, &str)]) -> Mine<P> {
    static TABLE: LazyLock<Mutex<System>> = LazyLock::new(|| Mutex::new(System::new()));

    let uid = rustix::process::getuid().as_raw();
    let mut candidates = Vec::new();
    {
        let mut system = TABLE.lock().unwrap_or_else(PoisonError::into_inner);
        refresh_all(&mut system);
        for (pid, process) in system.processes() {
            let name = process
                .exe()
                .and_then(Path::file_name)
                .and_then(OsStr::to_str);
            if let Some(program) = name.and_then(|name| program_named(programs, name)) {
                candidates.push((pid.as_u32(), program, process.start_time()));
            }
        }
        assert!(candidates.len() <= system.processes().len());
    }
    let mut seen = Mine::default();
    for (pid, program, seconds) in candidates {
        let Some(bsd) = bsd_info(pid) else {
            continue;
        };
        if !matches_candidate(&bsd, uid, seconds) {
            continue;
        }
        let Some(start) = start_at(seconds) else {
            continue;
        };
        let id = Id { pid, start };
        let read = procargs(pid).and_then(|procargs| {
            let laid = laid_in_procargs(&procargs).map_err(unparsed)?;
            let environ = laid.environ().map_err(unparsed)?;
            Ok((laid.argv, environ))
        });
        let (argv, environ) = match read {
            Ok(read) => read,
            Err(Unread::Gone) => continue,
            Err(Unread::Failed(why)) => {
                seen.unreadable.push(Unreadable { id, program, why });
                continue;
            }
        };
        seen.found.push(Found {
            id,
            program,
            argv,
            environ,
        });
    }
    seen
}

const LISTINGS_MAX: usize = 100;

const _: () = assert!(LISTINGS_MAX > 1);

fn refresh_all(system: &mut System) {
    let refresh = ProcessRefreshKind::nothing().with_exe(UpdateKind::Always);
    for _ in 0..LISTINGS_MAX {
        if system.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh) > 0 {
            return;
        }
    }
    crate::log::say(&format!(
        "macOS did not list its processes in {LISTINGS_MAX} tries, as new ones kept starting"
    ));
}

const PROC_FLAG_EXEC: u32 = 0x4000;

fn matches_candidate(bsd: &libc::proc_bsdinfo, uid: u32, seconds: u64) -> bool {
    bsd.pbi_ruid == uid
        && bsd.pbi_start_tvsec == seconds
        && bsd.pbi_flags & PROC_FLAG_EXEC != 0
        && bsd.pbi_flags & PROC_FLAG_INEXIT == 0
}

pub(super) fn named(pid: u32) -> Option<String> {
    match procargs(pid) {
        Ok(bytes) if !bytes.is_empty() => {
            let strings = bytes.get(size_of::<i32>()..)?;
            let end = strings.iter().position(|&byte| byte == 0)?;
            let exe = Path::new(OsStr::from_bytes(&strings[..end]));
            exe.file_name()?.to_str().map(str::to_owned)
        }
        Err(Unread::Gone) => None,
        Ok(_) | Err(Unread::Failed(_)) => Path::new(&lune_macos_proc::pid_exe(pid)?)
            .file_name()?
            .to_str()
            .map(str::to_owned),
    }
}

#[expect(
    unsafe_code,
    reason = "rustix's kevent is unsafe for the files an event may name, and these name none"
)]
#[must_use]
pub fn signalled(ids: &[Id], signal: Signal, wait: Duration) -> Vec<(Id, Unended)> {
    let queue = match kqueue() {
        Ok(queue) => queue,
        Err(error) => {
            return ids
                .iter()
                .map(|id| (id.clone(), Unended::Unsignalled(error)))
                .collect();
        }
    };
    let mut left = Vec::new();
    let mut waiting: Vec<(&Id, Pid)> = Vec::new();
    for id in ids {
        let Some(pid) = i32::try_from(id.pid).ok().and_then(Pid::from_raw) else {
            left.push((id.clone(), Unended::Unsignalled(Errno::INVAL)));
            continue;
        };
        let current = bsd_info(id.pid).and_then(|bsd| start_at(bsd.pbi_start_tvsec));
        if current.as_ref() != Some(&id.start) {
            continue;
        }
        match kill_process(pid, signal) {
            Ok(()) => {}
            Err(Errno::SRCH) => continue,
            Err(error) => {
                left.push((id.clone(), Unended::Unsignalled(error)));
                continue;
            }
        }
        let flags = ProcessEvents::EXIT;
        let end = Event::new(
            EventFilter::Proc { pid, flags },
            EventFlags::ADD,
            ptr::null_mut(),
        );
        let mut unheard: [Event; 0] = [];
        match unsafe { kevent(&queue, &[end], &mut unheard[..], Some(Duration::ZERO)) } {
            Ok(_) => waiting.push((id, pid)),
            Err(Errno::SRCH) => {}
            Err(error) => left.push((id.clone(), Unended::Unwatched(error))),
        }
    }
    let deadline = Instant::now() + wait;
    let flags = ProcessEvents::EXIT;
    let blank = EventFilter::Proc {
        pid: Pid::INIT,
        flags,
    };
    let blank = Event::new(blank, EventFlags::empty(), ptr::null_mut());
    while !waiting.is_empty() {
        let Some(until) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let mut heard = vec![blank; waiting.len()];
        let count = match unsafe { kevent(&queue, &[], &mut heard[..], Some(until)) } {
            Ok(0) => break,
            Ok(count) => count,
            Err(Errno::INTR) => continue,
            Err(error) => {
                let unwatched = Unended::Unwatched(error);
                left.extend(waiting.drain(..).map(|(id, _)| (id.clone(), unwatched)));
                break;
            }
        };
        for event in heard.iter().take(count) {
            let EventFilter::Proc { pid, .. } = event.filter() else {
                continue;
            };
            let Some(index) = waiting.iter().position(|(_, waits)| *waits == pid) else {
                continue;
            };
            let (id, _) = waiting.swap_remove(index);
            if !event.flags().contains(EventFlags::ERROR) {
                continue;
            }
            let error = i32::try_from(event.data()).map_or(Errno::INVAL, Errno::from_raw_os_error);
            if error != Errno::SRCH {
                left.push((id.clone(), Unended::Unwatched(error)));
            }
        }
    }
    left.extend(
        waiting
            .into_iter()
            .map(|(id, _)| (id.clone(), Unended::Outlived)),
    );
    left
}

const WATCH_INTR_MAX: usize = 64;

const _: () = assert!(WATCH_INTR_MAX > 0);

enum ExitState {
    Watching(OwnedFd),
    Exited,
}

pub struct Exit {
    state: Mutex<ExitState>,
    pid: Pid,
}

#[expect(
    unsafe_code,
    reason = "rustix's kevent is unsafe for the files an event may name, and this one names none"
)]
fn poll_kqueue_exit(queue: &OwnedFd) -> Result<bool, Errno> {
    let blank = Event::new(
        EventFilter::Proc {
            pid: Pid::INIT,
            flags: ProcessEvents::EXIT,
        },
        EventFlags::empty(),
        ptr::null_mut(),
    );
    let mut heard = [blank];
    for _ in 0..WATCH_INTR_MAX {
        match unsafe { kevent(queue, &[], &mut heard[..], Some(Duration::ZERO)) } {
            Ok(0) => return Ok(false),
            Ok(count) => {
                assert_eq!(count, 1, "kevent filled at most one event slot");
                if !heard[0].flags().contains(EventFlags::ERROR) {
                    return Ok(true);
                }
                let failure =
                    i32::try_from(heard[0].data()).map_or(Errno::INVAL, Errno::from_raw_os_error);
                return if failure == Errno::SRCH {
                    Ok(true)
                } else {
                    Err(failure)
                };
            }
            Err(Errno::INTR) => {}
            Err(Errno::SRCH) => return Ok(true),
            Err(error) => return Err(error),
        }
    }
    Err(Errno::INTR)
}

impl Exit {
    #[expect(
        unsafe_code,
        reason = "rustix's kevent is unsafe for the files an event may name, and this one names none"
    )]
    pub fn watch(pid: Pid) -> io::Result<Option<Exit>> {
        let queue = kqueue()?;
        let flags = ProcessEvents::EXIT;
        let end = Event::new(
            EventFilter::Proc { pid, flags },
            EventFlags::ADD,
            ptr::null_mut(),
        );
        let mut unheard: [Event; 0] = [];
        for _ in 0..WATCH_INTR_MAX {
            match unsafe { kevent(&queue, &[end], &mut unheard[..], Some(Duration::ZERO)) } {
                Ok(_) => {
                    return Ok(Some(Exit {
                        state: Mutex::new(ExitState::Watching(queue)),
                        pid,
                    }));
                }
                Err(Errno::INTR) => {}
                Err(Errno::SRCH) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        }
        Err(Errno::INTR.into())
    }

    fn poll_exited(&self) -> Result<bool, Errno> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            ExitState::Exited => Ok(true),
            ExitState::Watching(queue) => {
                let exited = poll_kqueue_exit(queue)?;
                if exited {
                    *state = ExitState::Exited;
                }
                Ok(exited)
            }
        }
    }

    pub fn has_exited(&self) -> io::Result<bool> {
        self.poll_exited().map_err(io::Error::from)
    }

    pub fn signal(&self, signal: Signal) -> Result<(), Errno> {
        if self.poll_exited()? {
            return Err(Errno::SRCH);
        }
        kill_process(self.pid, signal)
    }

    pub async fn wait(self) -> io::Result<()> {
        let queue = match self
            .state
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
        {
            ExitState::Exited => return Ok(()),
            ExitState::Watching(queue) => queue,
        };
        let ready = readable_fd(queue)?;
        for _ in 0..SPURIOUS_WAKES_MAX {
            let mut guard = ready.readable().await?;
            if poll_kqueue_exit(ready.get_ref()).map_err(io::Error::from)? {
                return Ok(());
            }
            guard.clear_ready();
        }
        Err(io::Error::other(
            "kqueue woke too many times without an exit event",
        ))
    }
}

#[expect(
    unsafe_code,
    reason = "rustix's kevent is unsafe for the files an event may name, and this one names none"
)]
pub fn ends(pid: Pid) -> io::Result<()> {
    let queue = kqueue()?;
    let flags = ProcessEvents::EXIT;
    let end = Event::new(
        EventFilter::Proc { pid, flags },
        EventFlags::ADD,
        ptr::null_mut(),
    );
    let mut adding: &[Event] = &[end];
    let mut heard = [end];
    loop {
        let failure = match unsafe { kevent(&queue, adding, &mut heard[..], None) } {
            Ok(_) if !heard[0].flags().contains(EventFlags::ERROR) => return Ok(()),
            Ok(_) => i32::try_from(heard[0].data()).map_or(Errno::INVAL, Errno::from_raw_os_error),
            Err(Errno::INTR) => {
                adding = &[];
                continue;
            }
            Err(failure) => failure,
        };
        return if failure == Errno::SRCH {
            Ok(())
        } else {
            Err(failure.into())
        };
    }
}

pub const PROCESS_CHILDREN_MAX: usize = 256;

const SOCKETS_PER_PID_MAX: usize = 128;

const PROC_PIDFDSOCKETINFO: libc::c_int = 3;
const SOCKINFO_TCP: libc::c_int = 2;
const TSI_S_LISTEN: libc::c_int = 1;
const INI_IPV4: u8 = 0x1;
const INI_IPV6: u8 = 0x2;
const SOCKET_PROTO_BYTES: usize = 528;

#[repr(C)]
struct SockbufInfo {
    cc: u32,
    hiwat: u32,
    mbcnt: u32,
    mbmax: u32,
    lowat: u32,
    flags: i16,
    timeo: i16,
}

#[repr(C, align(4))]
#[derive(Clone, Copy)]
struct InAddrUnion([u8; 16]);

impl InAddrUnion {
    fn ipv4(self) -> Ipv4Addr {
        Ipv4Addr::from([self.0[12], self.0[13], self.0[14], self.0[15]])
    }

    fn ipv6(self) -> Ipv6Addr {
        Ipv6Addr::from(self.0)
    }
}

#[repr(C)]
struct InV4Info {
    in4_tos: u8,
}

#[repr(C)]
struct InV6Info {
    hlim: u8,
    cksum: libc::c_int,
    ifindex: u16,
    hops: i16,
}

#[repr(C)]
struct InSockInfo {
    insi_fport: libc::c_int,
    insi_lport: libc::c_int,
    insi_gencnt: u64,
    insi_flags: u32,
    insi_flow: u32,
    insi_vflag: u8,
    insi_ip_ttl: u8,
    rfu_1: u32,
    insi_faddr: InAddrUnion,
    insi_laddr: InAddrUnion,
    insi_v4: InV4Info,
    insi_v6: InV6Info,
}

#[repr(C)]
struct TcpSockInfo {
    tcpsi_ini: InSockInfo,
    tcpsi_state: libc::c_int,
    tcpsi_timer: [libc::c_int; 4],
    tcpsi_mss: libc::c_int,
    tcpsi_flags: u32,
    rfu_1: u32,
    tcpsi_tp: u64,
}

#[repr(C)]
struct SocketProto {
    tcp: TcpSockInfo,
    pad: [u8; SOCKET_PROTO_BYTES - size_of::<TcpSockInfo>()],
}

#[repr(C)]
struct SocketInfo {
    soi_stat: libc::vinfo_stat,
    soi_so: u64,
    soi_pcb: u64,
    soi_type: libc::c_int,
    soi_protocol: libc::c_int,
    soi_family: libc::c_int,
    soi_options: i16,
    soi_linger: i16,
    soi_state: i16,
    soi_qlen: i16,
    soi_incqlen: i16,
    soi_qlimit: i16,
    soi_timeo: i16,
    soi_error: u16,
    soi_oobmark: u32,
    soi_rcv: SockbufInfo,
    soi_snd: SockbufInfo,
    soi_kind: libc::c_int,
    rfu_1: u32,
    soi_proto: SocketProto,
}

#[repr(C)]
struct SocketFdInfo {
    pfi: FileInfo,
    psi: SocketInfo,
}

const _: () = {
    assert!(PROCESS_CHILDREN_MAX > 0);
    assert!(PROCESS_CHILDREN_MAX * size_of::<libc::pid_t>() <= libc::c_int::MAX as usize);
    assert!(SOCKETS_PER_PID_MAX > 0);
    assert!(size_of::<SockbufInfo>() == 24);
    assert!(size_of::<InAddrUnion>() == 16);
    assert!(align_of::<InAddrUnion>() == 4);
    assert!(size_of::<InSockInfo>() == 80);
    assert!(size_of::<TcpSockInfo>() == 120);
    assert!(size_of::<SocketProto>() == SOCKET_PROTO_BYTES);
    assert!(size_of::<SocketInfo>() == 768);
    assert!(size_of::<SocketFdInfo>() == 792);
    assert!(std::mem::offset_of!(SocketInfo, soi_family) == 160);
    assert!(std::mem::offset_of!(SocketInfo, soi_kind) == 232);
    assert!(std::mem::offset_of!(SocketInfo, soi_proto) == 240);
    assert!(std::mem::offset_of!(InSockInfo, insi_lport) == 4);
    assert!(std::mem::offset_of!(InSockInfo, insi_vflag) == 24);
    assert!(std::mem::offset_of!(InSockInfo, insi_laddr) == 48);
    assert!(std::mem::offset_of!(TcpSockInfo, tcpsi_state) == 80);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListeningSocket {
    pub addr: IpAddr,
    pub port: Port,
}

#[must_use]
pub fn children(pid: AgentPid) -> Vec<AgentPid> {
    let Ok(native) = libc::pid_t::try_from(pid.get()) else {
        return Vec::new();
    };
    let found: Vec<AgentPid> = lune_macos_proc::child_pids(native, PROCESS_CHILDREN_MAX)
        .into_iter()
        .filter_map(|child| u32::try_from(child).ok().and_then(AgentPid::new))
        .collect();
    assert!(found.len() <= PROCESS_CHILDREN_MAX);
    found
}

#[must_use]
pub fn process_comm(pid: AgentPid) -> Option<String> {
    let bsd = bsd_info(pid.get())?;
    let name = lune_macos_proc::c_char_array_to_string(&bsd.pbi_comm);
    (!name.is_empty()).then_some(name)
}

#[must_use]
pub fn listening_tcp_by_pid(pids: &[AgentPid]) -> HashMap<AgentPid, Vec<ListeningSocket>> {
    assert!(pids.len() <= crate::ports::SCAN_PIDS_MAX);
    let mut detected = HashMap::new();
    for &pid in pids {
        let Ok(native) = libc::c_int::try_from(pid.get()) else {
            continue;
        };
        let fds = match open_fds(native, OPEN_FILES_MAX) {
            Ok(fds) => fds,
            Err(error) => {
                if !matches!(
                    Errno::from_io_error(&error),
                    Some(Errno::SRCH | Errno::PERM | Errno::ACCESS | Errno::INVAL)
                ) {
                    crate::log::say(&format!(
                        "ports: proc_pidinfo failed for pid {pid}: {error}"
                    ));
                }
                continue;
            }
        };
        let mut sockets = Vec::new();
        for fd in fds.iter().take(OPEN_FILES_MAX) {
            if sockets.len() >= SOCKETS_PER_PID_MAX {
                break;
            }
            if fd.proc_fdtype != libc::PROX_FDTYPE_SOCKET.cast_unsigned() {
                continue;
            }
            if let Some(socket) = fd_listening_socket(native, fd)
                && !sockets.contains(&socket)
            {
                sockets.push(socket);
            }
        }
        assert!(sockets.len() <= SOCKETS_PER_PID_MAX);
        if !sockets.is_empty() {
            detected.insert(pid, sockets);
        }
    }
    detected
}

#[expect(
    unsafe_code,
    reason = "proc_pidfdinfo writes at most `size` bytes into `held`, which is that long"
)]
fn fd_listening_socket(native: libc::c_int, fd: &libc::proc_fdinfo) -> Option<ListeningSocket> {
    let size = libc::c_int::try_from(size_of::<SocketFdInfo>()).expect("it fits a c_int");
    let (read, held) = unsafe {
        let mut held: SocketFdInfo = std::mem::zeroed();
        let into = (&raw mut held).cast();
        let read = libc::proc_pidfdinfo(native, fd.proc_fd, PROC_PIDFDSOCKETINFO, into, size);
        (read, held)
    };
    if read != size {
        return None;
    }
    listening_socket_from_info(&held.psi)
}

fn listening_socket_from_info(psi: &SocketInfo) -> Option<ListeningSocket> {
    if psi.soi_kind != SOCKINFO_TCP {
        return None;
    }
    let tcp = &psi.soi_proto.tcp;
    if tcp.tcpsi_state != TSI_S_LISTEN {
        return None;
    }
    let raw_port = u16::try_from(tcp.tcpsi_ini.insi_lport).ok()?;
    let port = Port::new(u16::from_be(raw_port))?;
    let vflag = tcp.tcpsi_ini.insi_vflag;
    let addr = match psi.soi_family {
        libc::AF_INET6 if (vflag & INI_IPV6) != 0 => IpAddr::V6(tcp.tcpsi_ini.insi_laddr.ipv6()),
        libc::AF_INET | libc::AF_INET6 if (vflag & INI_IPV4) != 0 => {
            IpAddr::V4(tcp.tcpsi_ini.insi_laddr.ipv4())
        }
        _ => return None,
    };
    Some(ListeningSocket { addr, port })
}

pub struct Domain;

impl Domain {
    #[must_use]
    pub fn here() -> Self {
        Domain
    }

    #[must_use]
    #[expect(
        clippy::unused_self,
        reason = "one signature for both backends, and Linux's reads itself"
    )]
    pub fn admits(&self, recorded: &str) -> bool {
        recorded == "darwin"
    }
}

fn lstart(secs: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];

    let days = secs.div_euclid(86_400);
    let clock = secs.rem_euclid(86_400);
    let (year, month, day) = civil(days);
    assert!((1..=12).contains(&month));
    assert!((1..=31).contains(&day));
    let weekday = usize::try_from(days.rem_euclid(7)).expect("a remainder of 7 is in 0..7");
    let month_index = usize::try_from(month - 1).expect("a month is in 1..=12");
    format!(
        "{} {} {day:>2} {:02}:{:02}:{:02} {year}",
        WEEKDAYS[weekday],
        MONTHS[month_index],
        clock / 3600,
        clock % 3600 / 60,
        clock % 60,
    )
}

fn civil(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cached_pid_is_rediscovered_under_its_new_executable() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let mut child = Command::new("sh")
            .args(["-c", "read -r line; exec cat"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let seen = |programs: &[(&str, &str)]| {
            crate::process::mine(programs)
                .found
                .into_iter()
                .find(|found| found.id.pid == pid)
                .map(|found| found.id)
        };
        let shell = lune_waits::eventually("shell is cached", || {
            seen(&[("sh", "sh"), ("bash", "bash")])
        });
        child.stdin.as_mut().unwrap().write_all(b"run\n").unwrap();
        let cat =
            lune_waits::eventually("exec changes the cached name", || seen(&[("cat", "cat")]));
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        assert_eq!(shell, cat);
        assert_eq!(start(pid), None);
    }

    #[test]
    fn a_program_read_while_exec_replaces_it_is_read_or_gone() {
        use std::process::Command;

        const PROGRAMS: usize = 200;
        for _ in 0..PROGRAMS {
            let mut execs = Command::new("/bin/sh");
            execs.args(["-c", "exec /bin/sh -c 'exec /usr/bin/true'"]);
            let mut child = crate::program::spawn(&mut execs).unwrap();
            loop {
                match procargs(child.id()) {
                    Ok(_) => {}
                    Err(Unread::Gone) => break,
                    Err(Unread::Failed(why)) => panic!("{why}"),
                }
            }
            assert!(child.wait().unwrap().success());
        }
    }

    #[test]
    fn launchd_starts_when_ps_says_though_its_bsd_info_is_refused() {
        use std::process::Command;

        let refused = Pid::from_raw(1).map(bsd_info_including_zombie);
        assert!(matches!(
            refused,
            Some(Err(ProcessStateError::Io(error))) if error.kind() == io::ErrorKind::PermissionDenied
        ));
        let ps = Command::new("ps")
            .env("TZ", "UTC")
            .args(["-o", "lstart=", "-p", "1"])
            .output()
            .unwrap();
        assert!(ps.status.success());
        let said = String::from_utf8(ps.stdout).unwrap();
        assert_eq!(start(1).as_ref().map(Start::as_str), Some(said.trim()));
        let since = started(1).unwrap().duration_since(UNIX_EPOCH).unwrap();
        assert_eq!(start_at(since.as_secs() - 1), start(1));
    }

    #[test]
    fn cached_candidates_need_a_current_owner_start_and_exec() {
        let mut bsd = bsd_info(std::process::id()).unwrap();
        let uid = rustix::process::getuid().as_raw();
        let seconds = bsd.pbi_start_tvsec;
        assert!(matches_candidate(&bsd, uid, seconds));
        assert!(!matches_candidate(&bsd, uid.wrapping_add(1), seconds));
        assert!(!matches_candidate(&bsd, uid, seconds + 1));
        bsd.pbi_flags |= PROC_FLAG_INEXIT;
        assert!(!matches_candidate(&bsd, uid, seconds));
        bsd.pbi_flags &= !(PROC_FLAG_INEXIT | PROC_FLAG_EXEC);
        assert!(!matches_candidate(&bsd, uid, seconds));
    }

    #[expect(
        unsafe_code,
        reason = "SocketInfo is a C ABI struct of plain integers and byte arrays valid when zeroed"
    )]
    fn blank_socket_info() -> SocketInfo {
        unsafe { std::mem::zeroed() }
    }

    #[test]
    fn listening_socket_from_info_parses_ipv4_ipv6_and_filters_non_listening() {
        let mut ipv4 = blank_socket_info();
        ipv4.soi_kind = SOCKINFO_TCP;
        ipv4.soi_family = libc::AF_INET;
        ipv4.soi_proto.tcp.tcpsi_state = TSI_S_LISTEN;
        ipv4.soi_proto.tcp.tcpsi_ini.insi_lport = libc::c_int::from(8080_u16.to_be());
        ipv4.soi_proto.tcp.tcpsi_ini.insi_vflag = INI_IPV4;
        ipv4.soi_proto.tcp.tcpsi_ini.insi_laddr.0[12..16].copy_from_slice(&[127, 0, 0, 1]);
        assert_eq!(
            listening_socket_from_info(&ipv4),
            Some(ListeningSocket {
                addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
                port: Port::new(8080).unwrap(),
            })
        );

        let mut dual_stack = blank_socket_info();
        dual_stack.soi_kind = SOCKINFO_TCP;
        dual_stack.soi_family = libc::AF_INET6;
        dual_stack.soi_proto.tcp.tcpsi_state = TSI_S_LISTEN;
        dual_stack.soi_proto.tcp.tcpsi_ini.insi_lport = libc::c_int::from(3000_u16.to_be());
        dual_stack.soi_proto.tcp.tcpsi_ini.insi_vflag = INI_IPV4 | INI_IPV6;
        assert_eq!(
            listening_socket_from_info(&dual_stack),
            Some(ListeningSocket {
                addr: IpAddr::V6(Ipv6Addr::UNSPECIFIED),
                port: Port::new(3000).unwrap(),
            })
        );

        let mut ipv6_loopback = blank_socket_info();
        ipv6_loopback.soi_kind = SOCKINFO_TCP;
        ipv6_loopback.soi_family = libc::AF_INET6;
        ipv6_loopback.soi_proto.tcp.tcpsi_state = TSI_S_LISTEN;
        ipv6_loopback.soi_proto.tcp.tcpsi_ini.insi_lport = libc::c_int::from(5173_u16.to_be());
        ipv6_loopback.soi_proto.tcp.tcpsi_ini.insi_vflag = INI_IPV6;
        ipv6_loopback.soi_proto.tcp.tcpsi_ini.insi_laddr.0 = Ipv6Addr::LOCALHOST.octets();
        assert_eq!(
            listening_socket_from_info(&ipv6_loopback),
            Some(ListeningSocket {
                addr: IpAddr::V6(Ipv6Addr::LOCALHOST),
                port: Port::new(5173).unwrap(),
            })
        );

        ipv4.soi_proto.tcp.tcpsi_state = 4;
        assert_eq!(listening_socket_from_info(&ipv4), None);

        ipv4.soi_proto.tcp.tcpsi_state = TSI_S_LISTEN;
        ipv4.soi_kind = 1;
        assert_eq!(listening_socket_from_info(&ipv4), None);

        ipv4.soi_kind = SOCKINFO_TCP;
        ipv4.soi_proto.tcp.tcpsi_ini.insi_lport = 0;
        assert_eq!(listening_socket_from_info(&ipv4), None);
    }
}
