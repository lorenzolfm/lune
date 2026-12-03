use std::fmt;
use std::num::NonZeroU64;
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lune_protocol::telemetry::UsedPermille;
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind, System};

use crate::api;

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
pub struct Use {
    pub cpu: UsedPermille,
    pub memory: UsedPermille,
}

impl Use {
    #[must_use]
    pub fn to_api(self) -> api::HardwareResponse {
        api::HardwareResponse {
            cpu_permille: u32::from(self.cpu.get()),
            memory_permille: u32::from(self.memory.get()),
        }
    }

    pub fn parse_api(said: &api::HardwareResponse) -> Result<Use, String> {
        let permille = |what: &str, said: u32| {
            UsedPermille::of_api(said)
                .ok_or_else(|| format!("its {what} use, {said}‰, is over 1000‰"))
        };
        Ok(Use {
            cpu: permille("cpu", said.cpu_permille)?,
            memory: permille("memory", said.memory_permille)?,
        })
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
    Ok(Use { cpu, memory })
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
        let used = Use {
            cpu: permille(123),
            memory: permille(1000),
        };
        assert_eq!(Use::parse_api(&used.to_api()), Ok(used));
        let over = api::HardwareResponse {
            cpu_permille: 1001,
            memory_permille: 0,
        };
        assert_eq!(
            Use::parse_api(&over),
            Err("its cpu use, 1001‰, is over 1000‰".to_owned())
        );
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
    }
}
