#![cfg(target_os = "macos")]

use std::ffi::{OsString, c_void};
use std::fmt;
use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::path::PathBuf;
use std::ptr;

#[derive(Debug)]
pub enum BsdInfoError {
    Io(io::Error),
    ShortRead { expected: usize, actual: usize },
}

impl fmt::Display for BsdInfoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BsdInfoError::Io(error) => write!(f, "proc_pidinfo failed: {error}"),
            BsdInfoError::ShortRead { expected, actual } => write!(
                f,
                "proc_pidinfo returned {actual} bytes, expected {expected}"
            ),
        }
    }
}

impl std::error::Error for BsdInfoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BsdInfoError::Io(error) => Some(error),
            BsdInfoError::ShortRead { .. } => None,
        }
    }
}

pub fn bsd_info(pid: libc::pid_t) -> Result<Option<libc::proc_bsdinfo>, BsdInfoError> {
    assert!(pid >= 0, "bsd_info asked for pid {pid}");
    let expected = size_of::<libc::proc_bsdinfo>();
    let size = libc::c_int::try_from(expected).expect("proc_bsdinfo fits a c_int");
    #[expect(
        unsafe_code,
        reason = "errno is cleared before calling proc_pidinfo, which writes at most `size` bytes \
                  into a proc_bsdinfo of that size"
    )]
    let (read, bsd, error) = unsafe {
        *libc::__error() = 0;
        let mut bsd: libc::proc_bsdinfo = std::mem::zeroed();
        let into = (&raw mut bsd).cast::<c_void>();
        let read = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, into, size);
        let error = (read <= 0).then(io::Error::last_os_error);
        (read, bsd, error)
    };
    if let Some(error) = error {
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        if error.raw_os_error() == Some(0) {
            return Err(BsdInfoError::ShortRead {
                expected,
                actual: 0,
            });
        }
        return Err(BsdInfoError::Io(error));
    }
    let actual = usize::try_from(read).expect("positive proc_pidinfo byte count fits usize");
    if actual != expected {
        return Err(BsdInfoError::ShortRead { expected, actual });
    }
    let expected_pid = u32::try_from(pid).expect("non-negative pid fits u32");
    assert_eq!(
        bsd.pbi_pid, expected_pid,
        "proc_pidinfo said another process"
    );
    Ok(Some(bsd))
}

#[must_use]
pub fn child_pids(pid: libc::pid_t, count_max: usize) -> Vec<libc::pid_t> {
    assert!(pid >= 0, "child_pids asked for pid {pid}");
    assert!(count_max > 0, "child_pids has no room for a child");
    let mut pids: Vec<libc::pid_t> = vec![0; count_max];
    let bytes = count_max
        .checked_mul(size_of::<libc::pid_t>())
        .and_then(|n| libc::c_int::try_from(n).ok())
        .expect("child_pids buffer fits a c_int");
    #[expect(
        unsafe_code,
        reason = "libproc is C, which libc only declares. `pids` has room for the `bytes` it is \
                  given as"
    )]
    let count = unsafe { libc::proc_listchildpids(pid, pids.as_mut_ptr().cast::<c_void>(), bytes) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    assert!(
        count <= count_max,
        "proc_listchildpids returned {count} > {count_max}"
    );
    pids.truncate(count);
    pids
}

#[derive(Debug)]
pub enum ProcargsError {
    Io(io::Error),
    TooLarge { size: usize, limit: usize },
}

impl fmt::Display for ProcargsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcargsError::Io(error) => write!(f, "sysctl KERN_PROCARGS2 failed: {error}"),
            ProcargsError::TooLarge { size, limit } => {
                write!(f, "KERN_PROCARGS2 of {size} bytes exceeds limit {limit}")
            }
        }
    }
}

impl std::error::Error for ProcargsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProcargsError::Io(error) => Some(error),
            ProcargsError::TooLarge { .. } => None,
        }
    }
}

pub fn procargs(pid: libc::pid_t, bytes_max: usize) -> Result<Vec<u8>, ProcargsError> {
    assert!(pid >= 0, "procargs asked for pid {pid}");
    assert!(bytes_max > 0, "procargs has no room for arguments");
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let name_count = libc::c_uint::try_from(name.len()).expect("three names fit a c_uint");
    let mut size: libc::size_t = 0;
    #[expect(
        unsafe_code,
        reason = "sysctl is C, which libc only declares. With no buffer, the call writes only \
                  the size it needs"
    )]
    let sized = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name_count,
            ptr::null_mut(),
            &raw mut size,
            ptr::null_mut(),
            0,
        )
    };
    if sized != 0 {
        return Err(ProcargsError::Io(io::Error::last_os_error()));
    }
    if size > bytes_max {
        return Err(ProcargsError::TooLarge {
            size,
            limit: bytes_max,
        });
    }
    if size == 0 {
        return Ok(Vec::new());
    }
    let mut bytes = vec![0_u8; size];
    #[expect(
        unsafe_code,
        reason = "sysctl writes into the buffer it is handed, and no further than the length it is \
                  told"
    )]
    let read = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name_count,
            bytes.as_mut_ptr().cast::<c_void>(),
            &raw mut size,
            ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return Err(ProcargsError::Io(io::Error::last_os_error()));
    }
    assert!(
        size <= bytes.len(),
        "sysctl wrote {size} bytes into {}",
        bytes.len()
    );
    bytes.truncate(size);
    Ok(bytes)
}

const KINFO_PROC_BYTES: usize = 648;

const KINFO_START_SECONDS_AT: usize = 0;

const KINFO_STAT_AT: usize = 36;

const KINFO_PID_AT: usize = 40;

pub fn kern_proc_start(pid: libc::pid_t) -> io::Result<Option<u64>> {
    assert!(pid >= 0, "kern_proc_start asked for pid {pid}");
    let mut name = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let name_count = libc::c_uint::try_from(name.len()).expect("four names fit a c_uint");
    let mut kinfo = [0_u8; KINFO_PROC_BYTES];
    let mut size: libc::size_t = kinfo.len();
    #[expect(
        unsafe_code,
        reason = "sysctl writes into the buffer it is handed, and no further than the length it is \
                  told"
    )]
    let read = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name_count,
            kinfo.as_mut_ptr().cast::<c_void>(),
            &raw mut size,
            ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return Err(io::Error::last_os_error());
    }
    if size == 0 {
        return Ok(None);
    }
    if size != KINFO_PROC_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "sysctl KERN_PROC_PID wrote {size} bytes, not a {KINFO_PROC_BYTES}-byte kinfo_proc"
            ),
        ));
    }
    let said = i32::from_ne_bytes(
        kinfo[KINFO_PID_AT..KINFO_PID_AT + 4]
            .try_into()
            .expect("p_pid is four bytes"),
    );
    assert_eq!(said, pid, "sysctl KERN_PROC_PID said another process");
    if u32::from(kinfo[KINFO_STAT_AT]) == libc::SZOMB {
        return Ok(None);
    }
    let seconds = i64::from_ne_bytes(
        kinfo[KINFO_START_SECONDS_AT..KINFO_START_SECONDS_AT + 8]
            .try_into()
            .expect("p_starttime.tv_sec is eight bytes"),
    );
    u64::try_from(seconds).map(Some).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("sysctl KERN_PROC_PID says pid {pid} started at {seconds}"),
        )
    })
}

#[must_use]
pub fn pid_exe(pid: u32) -> Option<String> {
    let native = libc::c_int::try_from(pid).ok()?;
    let max = usize::try_from(libc::PROC_PIDPATHINFO_MAXSIZE).expect("max path size fits usize");
    let mut buf = vec![0_u8; max];
    let buf_size = u32::try_from(buf.len()).expect("max path size fits u32");
    #[expect(
        unsafe_code,
        reason = "proc_pidpath writes at most `buf_size` bytes into `buf` and returns byte count"
    )]
    let written =
        unsafe { libc::proc_pidpath(native, buf.as_mut_ptr().cast::<c_void>(), buf_size) };
    let written = usize::try_from(written)
        .ok()
        .filter(|count| *count > 0 && *count <= buf.len())?;
    String::from_utf8(buf[..written].to_vec()).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VnodePaths {
    pub cwd: String,
    pub root: String,
}

fn vnode_info(pid: u32) -> Option<libc::proc_vnodepathinfo> {
    let native = libc::c_int::try_from(pid).ok()?;
    let size = libc::c_int::try_from(size_of::<libc::proc_vnodepathinfo>())
        .expect("vnodepathinfo is small");
    #[expect(
        unsafe_code,
        reason = "proc_pidinfo writes at most `size` bytes into `info`"
    )]
    let (written, info) = unsafe {
        let mut info: libc::proc_vnodepathinfo = std::mem::zeroed();
        let ptr = (&raw mut info).cast::<c_void>();
        let written = libc::proc_pidinfo(native, libc::PROC_PIDVNODEPATHINFO, 0, ptr, size);
        (written, info)
    };
    (written == size).then_some(info)
}

#[must_use]
pub fn cwd(pid: u32) -> Option<PathBuf> {
    let dir = vnode_info(pid)?.pvi_cdir;
    if dir.vip_vi.vi_stat.vst_dev == 0 {
        return None;
    }
    let bytes = c_char_bytes(dir.vip_path.as_flattened());
    let path = PathBuf::from(OsString::from_vec(bytes));
    path.is_absolute().then_some(path)
}

#[must_use]
pub fn vnode_paths(pid: u32) -> Option<VnodePaths> {
    let info = vnode_info(pid)?;
    let cwd = c_char_array_to_string(info.pvi_cdir.vip_path.as_flattened());
    let root = c_char_array_to_string(info.pvi_rdir.vip_path.as_flattened());
    Some(VnodePaths { cwd, root })
}

#[must_use]
pub fn same_root(pid: u32, root_pid: u32) -> bool {
    if pid == root_pid {
        return true;
    }
    let Some(source) = vnode_paths(pid) else {
        return false;
    };
    let Some(target) = vnode_paths(root_pid) else {
        return false;
    };
    source.root == target.root
}

#[must_use]
pub fn c_char_array_to_string(chars: &[libc::c_char]) -> String {
    String::from_utf8_lossy(&c_char_bytes(chars)).into_owned()
}

fn c_char_bytes(chars: &[libc::c_char]) -> Vec<u8> {
    chars
        .iter()
        .map(|ch| ch.cast_unsigned())
        .take_while(|byte| *byte != 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_char_array_stops_at_nul_and_handles_invalid_utf8() {
        let raw: Vec<libc::c_char> = [b'h', b'i', 0, b'x']
            .into_iter()
            .map(u8::cast_signed)
            .collect();
        assert_eq!(c_char_array_to_string(&raw), "hi");

        let invalid: Vec<libc::c_char> = [b'a', 0xff, b'b', 0]
            .into_iter()
            .map(u8::cast_signed)
            .collect();
        assert_eq!(c_char_array_to_string(&invalid), "a\u{fffd}b");
    }

    #[test]
    fn current_process_metadata_reads() {
        let pid = std::process::id();
        let signed = libc::pid_t::try_from(pid).expect("pid fits pid_t");
        let bsd = bsd_info(signed)
            .expect("bsd_info succeeds")
            .expect("current process exists");
        assert_eq!(bsd.pbi_pid, pid);
        assert!(pid_exe(pid).is_some());
        assert!(vnode_paths(pid).is_some());
        assert_eq!(
            cwd(pid),
            Some(std::env::current_dir().unwrap().canonicalize().unwrap())
        );
        assert!(same_root(pid, pid));
        assert!(procargs(signed, 256 * 1024).is_ok());
    }

    #[test]
    fn child_pids_lists_a_spawned_child() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep spawns");
        let parent = libc::pid_t::try_from(std::process::id()).expect("pid fits pid_t");
        let spawned = libc::pid_t::try_from(child.id()).expect("child pid fits pid_t");
        let listed = child_pids(parent, 4096);
        child.kill().expect("sleep is killed");
        child.wait().expect("sleep is reaped");
        assert!(
            listed.contains(&spawned),
            "child_pids({parent}) = {listed:?} leaves out {spawned}"
        );
    }
}
