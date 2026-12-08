use std::env;
use std::ffi::OsString;
use std::fmt;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use lune_protocol::telemetry::{USED_PERMILLE_MAX, UsedPermille};
use rustix::fs::StatVfs;
use rustix::io::Errno;
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind, System};

use crate::api;
use crate::log;
use crate::transcripts::Folder;

const SPAN_MAX: Duration = Duration::from_secs(10);

const _: () = assert!(MINIMUM_CPU_UPDATE_INTERVAL.as_millis() < SPAN_MAX.as_millis());

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    CpuNotANumber(String),
    NoMemory,
}

impl fmt::Display for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unread::CpuNotANumber(busy) => write!(f, "the cpu use read, {busy}, is no number"),
            Unread::NoMemory => f.write_str("the machine has no memory to read"),
        }
    }
}

impl std::error::Error for Unread {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiskUnread {
    Stat(Errno),
    NoSpace,
}

impl fmt::Display for DiskUnread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiskUnread::Stat(error) => write!(f, "{error}"),
            DiskUnread::NoSpace => f.write_str("the machine has no disk space to read"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Use {
    pub cpu: UsedPermille,
    pub memory: UsedPermille,
    pub disk: Option<UsedPermille>,
}

impl Use {
    #[must_use]
    pub fn to_api(self) -> api::HardwareResponse {
        let max = u32::from(USED_PERMILLE_MAX);
        let response = api::HardwareResponse {
            cpu_permille: u32::from(self.cpu.get()),
            memory_permille: u32::from(self.memory.get()),
            disk_permille: self.disk.map(|disk| u32::from(disk.get())),
        };
        assert!(response.cpu_permille <= max);
        assert!(response.memory_permille <= max);
        assert!(response.disk_permille.is_none_or(|disk| disk <= max));
        assert_eq!(response.disk_permille.is_some(), self.disk.is_some());
        response
    }

    pub fn parse_api(said: &api::HardwareResponse) -> Result<Use, String> {
        let permille = |what: &str, said: u32| {
            UsedPermille::of_api(said)
                .ok_or_else(|| format!("its {what} use, {said}‰, is over 1000‰"))
        };
        let parsed = Use {
            cpu: permille("cpu", said.cpu_permille)?,
            memory: permille("memory", said.memory_permille)?,
            disk: said
                .disk_permille
                .map(|disk| permille("disk", disk))
                .transpose()?,
        };
        assert_eq!(parsed.disk.is_some(), said.disk_permille.is_some());
        Ok(parsed)
    }
}

pub struct Gauge {
    system: System,
    refreshed: Option<Refreshed>,
    disk_logged: Option<DiskUnread>,
}

struct Refreshed {
    at: Instant,
    read: Result<Use, Unread>,
}

impl Default for Gauge {
    fn default() -> Gauge {
        Gauge {
            system: System::new(),
            refreshed: None,
            disk_logged: None,
        }
    }
}

impl Gauge {
    pub fn read(&mut self) -> Result<Use, Unread> {
        let last = self
            .refreshed
            .as_ref()
            .map(|last| (last.at.elapsed(), &last.read));
        match plan(last) {
            Plan::RepeatLast(read) => return read.clone(),
            Plan::CompareWithLast => {
                assert!(
                    last.is_some_and(|(since, _)| since >= MINIMUM_CPU_UPDATE_INTERVAL),
                    "sysinfo compares two cpu reads at least its minimum apart"
                );
            }
            Plan::StartOver => {
                self.system.refresh_cpu_usage();
                thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
            }
        }
        let read = measure(&mut self.system, &mut self.disk_logged);
        self.refreshed = Some(Refreshed {
            at: Instant::now(),
            read: read.clone(),
        });
        read
    }
}

fn measure(system: &mut System, disk_logged: &mut Option<DiskUnread>) -> Result<Use, Unread> {
    system.refresh_cpu_usage();
    system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
    let busy = system.global_cpu_usage();
    let cpu = UsedPermille::of_percent(f64::from(busy))
        .ok_or_else(|| Unread::CpuNotANumber(busy.to_string()))?;
    let memory = NonZeroU64::new(system.total_memory())
        .map(|total| UsedPermille::of_ratio(system.used_memory(), total))
        .ok_or(Unread::NoMemory)?;
    let disk = resolve_disk(disk_logged, disk_read());
    Ok(Use { cpu, memory, disk })
}

fn resolve_disk(
    logged: &mut Option<DiskUnread>,
    reading: Result<UsedPermille, DiskUnread>,
) -> Option<UsedPermille> {
    match reading {
        Ok(used) => {
            *logged = None;
            Some(used)
        }
        Err(why) => {
            if *logged != Some(why) {
                log::say(&format!("the disk use is unread: {why}"));
                *logged = Some(why);
            }
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DiskBlocks {
    total: u64,
    free: u64,
    available: u64,
}

impl DiskBlocks {
    const fn from_statvfs(stat: &StatVfs) -> Self {
        Self {
            total: stat.f_blocks,
            free: stat.f_bfree,
            available: stat.f_bavail,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UsableDisk {
    used: u64,
    usable: NonZeroU64,
}

impl UsableDisk {
    fn parse(blocks: DiskBlocks) -> Option<Self> {
        let free = blocks.free.min(blocks.total);
        let available = blocks.available.min(free);
        let used = blocks.total - free;
        let reserved = free - available;
        let usable = NonZeroU64::new(blocks.total - reserved)?;
        Some(Self { used, usable })
    }

    fn used_permille(self) -> UsedPermille {
        UsedPermille::of_ratio(self.used, self.usable)
    }
}

fn disk_read() -> Result<UsedPermille, DiskUnread> {
    disk_read_with(home_directory().as_ref(), stat_blocks)
}

fn stat_blocks(path: &Path) -> Result<DiskBlocks, Errno> {
    rustix::fs::statvfs(path).map(|stat| DiskBlocks::from_statvfs(&stat))
}

fn disk_read_with(
    home: Option<&Folder>,
    mut probe: impl FnMut(&Path) -> Result<DiskBlocks, Errno>,
) -> Result<UsedPermille, DiskUnread> {
    let root = Path::new("/");
    if let Some(home) = home
        && home.as_path() != root
    {
        match probe(home.as_path()) {
            Ok(blocks) => {
                if let Some(usable) = UsableDisk::parse(blocks) {
                    return Ok(usable.used_permille());
                }
            }
            Err(Errno::NOENT | Errno::NOTDIR) => {}
            Err(error) => return Err(DiskUnread::Stat(error)),
        }
    }
    let blocks = probe(root).map_err(DiskUnread::Stat)?;
    UsableDisk::parse(blocks)
        .map(UsableDisk::used_permille)
        .ok_or(DiskUnread::NoSpace)
}

fn home_directory() -> Option<Folder> {
    home_directory_of(env::var_os("HOME"))
}

fn home_directory_of(raw: Option<OsString>) -> Option<Folder> {
    raw.map(PathBuf::from).and_then(Folder::parse)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan<Last> {
    RepeatLast(Last),
    CompareWithLast,
    StartOver,
}

fn plan<Last>(last: Option<(Duration, Last)>) -> Plan<Last> {
    let Some((since, last)) = last else {
        return Plan::StartOver;
    };
    if since < MINIMUM_CPU_UPDATE_INTERVAL {
        Plan::RepeatLast(last)
    } else if since <= SPAN_MAX {
        Plan::CompareWithLast
    } else {
        Plan::StartOver
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permille(value: u16) -> UsedPermille {
        UsedPermille::try_new(value).unwrap()
    }

    fn disk_permille(blocks: DiskBlocks) -> Option<UsedPermille> {
        UsableDisk::parse(blocks).map(UsableDisk::used_permille)
    }

    #[test]
    fn a_use_crosses_the_wire_whole_and_one_over_the_full_share_is_refused() {
        let with_disk = Use {
            cpu: permille(123),
            memory: permille(1000),
            disk: Some(permille(750)),
        };
        assert_eq!(Use::parse_api(&with_disk.to_api()), Ok(with_disk));
        let without_disk = Use {
            cpu: permille(123),
            memory: permille(1000),
            disk: None,
        };
        assert_eq!(Use::parse_api(&without_disk.to_api()), Ok(without_disk));
        let over_cpu = api::HardwareResponse {
            cpu_permille: 1001,
            memory_permille: 0,
            disk_permille: None,
        };
        assert_eq!(
            Use::parse_api(&over_cpu),
            Err("its cpu use, 1001‰, is over 1000‰".to_owned())
        );
        let over_disk = api::HardwareResponse {
            cpu_permille: 0,
            memory_permille: 0,
            disk_permille: Some(1001),
        };
        assert_eq!(
            Use::parse_api(&over_disk),
            Err("its disk use, 1001‰, is over 1000‰".to_owned())
        );
    }

    #[test]
    fn disk_share_counts_only_usable_non_root_space_and_rejects_empty_filesystems() {
        assert_eq!(
            disk_permille(DiskBlocks {
                total: 1000,
                free: 300,
                available: 250,
            }),
            Some(permille(737))
        );
        assert_eq!(
            disk_permille(DiskBlocks {
                total: 1000,
                free: 50,
                available: 0,
            }),
            Some(UsedPermille::FULL)
        );
        assert_eq!(
            disk_permille(DiskBlocks {
                total: 1000,
                free: 1000,
                available: 1000,
            }),
            Some(UsedPermille::ZERO)
        );
        assert_eq!(
            disk_permille(DiskBlocks {
                total: 0,
                free: 0,
                available: 0,
            }),
            None
        );
        assert_eq!(
            disk_permille(DiskBlocks {
                total: 100,
                free: 100,
                available: 0,
            }),
            None
        );
        assert_eq!(
            disk_permille(DiskBlocks {
                total: 100,
                free: 120,
                available: 150,
            }),
            Some(UsedPermille::ZERO)
        );
        assert_eq!(
            disk_permille(DiskBlocks {
                total: 100,
                free: 40,
                available: 80,
            }),
            Some(permille(600))
        );
    }

    #[test]
    fn home_directory_accepts_only_absolute_paths() {
        assert_eq!(home_directory_of(None), None);
        assert_eq!(home_directory_of(Some(OsString::from(""))), None);
        assert_eq!(
            home_directory_of(Some(OsString::from("relative/home"))),
            None
        );
        assert_eq!(
            home_directory_of(Some(OsString::from("/home/lune"))),
            Folder::parse(PathBuf::from("/home/lune"))
        );
    }

    #[test]
    fn disk_read_falls_back_to_root_for_absent_non_dir_or_zero_block_home() {
        assert!(disk_read_with(None, stat_blocks).is_ok());

        let missing = Folder::parse(PathBuf::from("/nonexistent-lune-disk-probe")).unwrap();
        assert!(disk_read_with(Some(&missing), stat_blocks).is_ok());

        let file = tempfile::NamedTempFile::new().unwrap();
        let under_file = Folder::parse(file.path().join("child")).unwrap();
        assert!(disk_read_with(Some(&under_file), stat_blocks).is_ok());

        let dir = tempfile::tempdir().unwrap();
        let loop_path = dir.path().join("cycle");
        std::os::unix::fs::symlink(&loop_path, &loop_path).unwrap();
        let loop_folder = Folder::parse(loop_path).unwrap();
        assert_eq!(
            disk_read_with(Some(&loop_folder), stat_blocks),
            Err(DiskUnread::Stat(Errno::LOOP))
        );

        let home = Folder::parse(PathBuf::from("/home/lune")).unwrap();
        let zero_blocks = DiskBlocks {
            total: 0,
            free: 0,
            available: 0,
        };
        let root_blocks = DiskBlocks {
            total: 1000,
            free: 400,
            available: 400,
        };
        let mut probed = Vec::new();
        let fallback = disk_read_with(Some(&home), |path| {
            probed.push(path.to_path_buf());
            if path == Path::new("/") {
                Ok(root_blocks)
            } else {
                Ok(zero_blocks)
            }
        });
        assert_eq!(fallback, Ok(permille(600)));
        assert_eq!(
            probed,
            vec![PathBuf::from("/home/lune"), PathBuf::from("/")]
        );

        let root_folder = Folder::parse(PathBuf::from("/")).unwrap();
        let mut root_probes = 0usize;
        let empty_root = disk_read_with(Some(&root_folder), |_| {
            root_probes += 1;
            Ok(zero_blocks)
        });
        assert_eq!(empty_root, Err(DiskUnread::NoSpace));
        assert_eq!(root_probes, 1);
    }

    #[test]
    fn resolve_disk_omits_unread_disk_and_deduplicates_log_state() {
        let mut logged = None;
        assert_eq!(
            resolve_disk(&mut logged, Err(DiskUnread::Stat(Errno::ACCESS))),
            None
        );
        assert_eq!(logged, Some(DiskUnread::Stat(Errno::ACCESS)));
        assert_eq!(
            resolve_disk(&mut logged, Err(DiskUnread::Stat(Errno::ACCESS))),
            None
        );
        assert_eq!(logged, Some(DiskUnread::Stat(Errno::ACCESS)));
        assert_eq!(resolve_disk(&mut logged, Err(DiskUnread::NoSpace)), None);
        assert_eq!(logged, Some(DiskUnread::NoSpace));
        assert_eq!(
            resolve_disk(&mut logged, Ok(permille(420))),
            Some(permille(420))
        );
        assert_eq!(logged, None);
    }

    #[test]
    fn a_reading_waits_only_when_no_sample_is_recent_and_a_recent_failure_is_repeated() {
        let minimum = MINIMUM_CPU_UPDATE_INTERVAL;
        let nanosecond = Duration::from_nanos(1);
        let failed = Err::<Use, _>(Unread::CpuNotANumber("NaN".to_owned()));
        let after = |since: Duration| Some((since, &failed));
        assert_eq!(plan::<&Result<Use, Unread>>(None), Plan::StartOver);
        assert_eq!(plan(after(Duration::ZERO)), Plan::RepeatLast(&failed));
        assert_eq!(
            plan(after(minimum.checked_sub(nanosecond).unwrap())),
            Plan::RepeatLast(&failed)
        );
        assert_eq!(plan(after(minimum)), Plan::CompareWithLast);
        assert_eq!(plan(after(SPAN_MAX)), Plan::CompareWithLast);
        assert_eq!(plan(after(SPAN_MAX + nanosecond)), Plan::StartOver);
    }

    #[test]
    fn this_machine_s_use_is_read() {
        let used = Gauge::default().read().unwrap();
        assert_ne!(used.memory, UsedPermille::ZERO);
        assert!(used.disk.is_some());
        assert_eq!(Use::parse_api(&used.to_api()), Ok(used));
    }
}
