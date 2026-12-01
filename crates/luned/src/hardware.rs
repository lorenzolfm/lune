use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lune_protocol::telemetry::UsedPermille;
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind, System};

use crate::api;

const SPAN_MAX: Duration = Duration::from_secs(10);

const _: () = assert!(MINIMUM_CPU_UPDATE_INTERVAL.as_millis() < SPAN_MAX.as_millis());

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
            u16::try_from(said)
                .ok()
                .and_then(UsedPermille::try_new)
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
    last: Option<(Instant, Use)>,
}

impl Default for Gauge {
    fn default() -> Gauge {
        Gauge(Mutex::new(Measured {
            system: System::new(),
            last: None,
        }))
    }
}

impl Gauge {
    pub fn read(&self) -> Result<Use, String> {
        let mut measured = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Measured { system, last } = &mut *measured;
        let since = last.map(|(at, _)| at.elapsed());
        match plan(since) {
            Plan::RepeatLast => {
                let (_, used) = last.expect("only a reading made can be repeated");
                return Ok(used);
            }
            Plan::CompareWithLast => {
                assert!(
                    since.is_some_and(|since| since >= MINIMUM_CPU_UPDATE_INTERVAL),
                    "sysinfo compares two cpu reads at least its minimum apart"
                );
            }
            Plan::StartOver => {
                system.refresh_cpu_usage();
                thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
            }
        }
        system.refresh_cpu_usage();
        system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
        let busy = system.global_cpu_usage();
        let cpu = UsedPermille::of_percent(f64::from(busy))
            .ok_or_else(|| format!("the cpu use read, {busy}, is no number"))?;
        let memory = memory_used(system.used_memory(), system.total_memory())
            .ok_or("the machine has no memory to read")?;
        let used = Use { cpu, memory };
        *last = Some((Instant::now(), used));
        Ok(used)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    RepeatLast,
    CompareWithLast,
    StartOver,
}

fn plan(since: Option<Duration>) -> Plan {
    let Some(since) = since else {
        return Plan::StartOver;
    };
    if since < MINIMUM_CPU_UPDATE_INTERVAL {
        Plan::RepeatLast
    } else if since <= SPAN_MAX {
        Plan::CompareWithLast
    } else {
        Plan::StartOver
    }
}

fn memory_used(used: u64, total: u64) -> Option<UsedPermille> {
    if total == 0 {
        return None;
    }
    let total = u128::from(total);
    let used = u128::from(used).min(total);
    let rounded = (used * 1000 + total / 2) / total;
    let permille = u16::try_from(rounded).expect("a share of the total is at most 1000‰");
    let used = UsedPermille::try_new(permille).expect("a share of the total is at most 1000‰");
    Some(used)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permille(value: u16) -> UsedPermille {
        UsedPermille::try_new(value).unwrap()
    }

    #[test]
    fn memory_in_use_is_a_share_of_the_total_to_the_nearest_permille_and_none_when_there_is_none() {
        assert_eq!(memory_used(0, 0), None);
        assert_eq!(memory_used(0, 16), Some(permille(0)));
        assert_eq!(memory_used(4, 16), Some(permille(250)));
        assert_eq!(memory_used(1, 1999), Some(permille(1)));
        assert_eq!(memory_used(1, 2001), Some(permille(0)));
        assert_eq!(memory_used(u64::MAX, u64::MAX), Some(permille(1000)));
        assert_eq!(memory_used(17, 16), Some(permille(1000)));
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
    fn a_reading_waits_only_when_there_is_no_recent_one_to_compare_with() {
        let minimum = MINIMUM_CPU_UPDATE_INTERVAL;
        let nanosecond = Duration::from_nanos(1);
        assert_eq!(plan(None), Plan::StartOver);
        assert_eq!(plan(Some(Duration::ZERO)), Plan::RepeatLast);
        assert_eq!(plan(minimum.checked_sub(nanosecond)), Plan::RepeatLast);
        assert_eq!(plan(Some(minimum)), Plan::CompareWithLast);
        assert_eq!(plan(Some(SPAN_MAX)), Plan::CompareWithLast);
        assert_eq!(plan(Some(SPAN_MAX + nanosecond)), Plan::StartOver);
    }

    #[test]
    fn this_machine_s_use_is_read() {
        let used = Gauge::default().read().unwrap();
        assert_ne!(used.memory, UsedPermille::ZERO);
    }
}
