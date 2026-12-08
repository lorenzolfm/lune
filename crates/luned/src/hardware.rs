use std::env;
use std::ffi::OsString;
use std::fmt;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lune_protocol::telemetry::{USED_PERMILLE_MAX, UsedPermille};
use rustix::fs::StatVfs;
use rustix::io::Errno;
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind, System};

use crate::api;

const SPAN_MAX: Duration = Duration::from_secs(10);

const _: () = assert!(MINIMUM_CPU_UPDATE_INTERVAL.as_millis() < SPAN_MAX.as_millis());

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    CpuNotANumber(String),
    NoMemory,
    Disk(String),
    NoDisk,
}

impl fmt::Display for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unread::CpuNotANumber(busy) => write!(f, "the cpu use read, {busy}, is no number"),
            Unread::NoMemory => f.write_str("the machine has no memory to read"),
            Unread::Disk(why) => write!(f, "the disk use was not read: {why}"),
            Unread::NoDisk => f.write_str("the machine has no disk space to read"),
        }
    }
}

impl std::error::Error for Unread {}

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
        if let Some(disk_permille) = response.disk_permille {
            assert!(disk_permille <= max);
        }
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

pub struct Gauge(Mutex<Measured>);

struct Measured {
    system: System,
    refreshed: Option<Refreshed>,
}

struct Refreshed {
    at: Instant,
    read: Result<Use, Unread>,
}

impl Default for Gauge {
    fn default() -> Gauge {
        Gauge(Mutex::new(Measured {
            system: System::new(),
            refreshed: None,
        }))
    }
}

impl Gauge {
    pub fn read(&self) -> Result<Use, Unread> {
        let mut measured = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Measured { system, refreshed } = &mut *measured;
        let last = refreshed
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
                system.refresh_cpu_usage();
                thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
            }
        }
        let read = measure(system);
        *refreshed = Some(Refreshed {
            at: Instant::now(),
            read: read.clone(),
        });
        read
    }
}

fn measure(system: &mut System) -> Result<Use, Unread> {
    system.refresh_cpu_usage();
    system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
    let busy = system.global_cpu_usage();
    let cpu = UsedPermille::of_percent(f64::from(busy))
        .ok_or_else(|| Unread::CpuNotANumber(busy.to_string()))?;
    let memory = NonZeroU64::new(system.total_memory())
        .map(|total| UsedPermille::of_ratio(system.used_memory(), total))
        .ok_or(Unread::NoMemory)?;
    let disk = disk_read()?;
    Ok(Use {
        cpu,
        memory,
        disk: Some(disk),
    })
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

fn disk_read() -> Result<UsedPermille, Unread> {
    let stat =
        disk_stat(home_directory().as_deref()).map_err(|error| Unread::Disk(error.to_string()))?;
    disk_permille(DiskBlocks::from_statvfs(&stat)).ok_or(Unread::NoDisk)
}

fn home_directory() -> Option<PathBuf> {
    home_directory_of(env::var_os("HOME"))
}

fn home_directory_of(raw: Option<OsString>) -> Option<PathBuf> {
    let home = raw.map(PathBuf::from).filter(|path| path.is_absolute());
    if let Some(ref path) = home {
        assert!(path.is_absolute());
    }
    home
}

fn disk_stat(home: Option<&Path>) -> Result<StatVfs, Errno> {
    if let Some(home) = home {
        assert!(
            home.is_absolute(),
            "home directory for disk stat is absolute"
        );
        match rustix::fs::statvfs(home) {
            Ok(stat) => return Ok(stat),
            Err(Errno::NOENT | Errno::NOTDIR) => {}
            Err(error) => return Err(error),
        }
    }
    rustix::fs::statvfs("/")
}

fn disk_permille(blocks: DiskBlocks) -> Option<UsedPermille> {
    let free = blocks.free.min(blocks.total);
    let available = blocks.available.min(free);
    let used = blocks.total - free;
    let usable = used
        .checked_add(available)
        .expect("used plus non-root available blocks stays within total blocks");
    assert!(used <= usable);
    assert!(usable <= blocks.total);
    let usable = NonZeroU64::new(usable)?;
    Some(UsedPermille::of_ratio(used, usable))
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

    #[test]
    fn a_use_crosses_the_wire_whole_and_one_over_the_full_share_is_refused() {
        for disk in [Some(permille(750)), None] {
            let used = Use {
                cpu: permille(123),
                memory: permille(1000),
                disk,
            };
            assert_eq!(Use::parse_api(&used.to_api()), Ok(used));
        }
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
            Some(PathBuf::from("/home/lune"))
        );
    }

    #[test]
    fn disk_stat_falls_back_to_root_only_when_home_is_absent_or_not_a_directory() {
        let root = disk_stat(None).unwrap();
        assert!(disk_permille(DiskBlocks::from_statvfs(&root)).is_some());

        let missing = Path::new("/nonexistent-lune-disk-probe");
        let from_missing = disk_stat(Some(missing)).unwrap();
        assert!(disk_permille(DiskBlocks::from_statvfs(&from_missing)).is_some());

        let file = tempfile::NamedTempFile::new().unwrap();
        let under_file = file.path().join("child");
        let from_not_dir = disk_stat(Some(&under_file)).unwrap();
        assert!(disk_permille(DiskBlocks::from_statvfs(&from_not_dir)).is_some());

        let dir = tempfile::tempdir().unwrap();
        let loop_path = dir.path().join("cycle");
        std::os::unix::fs::symlink(&loop_path, &loop_path).unwrap();
        assert_eq!(disk_stat(Some(&loop_path)).err(), Some(Errno::LOOP));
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
    }
}
