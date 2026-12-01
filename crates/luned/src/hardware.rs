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
        let since = last.map(|(at, used)| (at.elapsed(), used));
        match since {
            Some((since, used)) if since < MINIMUM_CPU_UPDATE_INTERVAL => return Ok(used),
            Some((since, _)) if since <= SPAN_MAX => {}
            Some(_) | None => {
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

fn memory_used(used: u64, total: u64) -> Option<UsedPermille> {
    if total == 0 {
        return None;
    }
    let permille = u128::from(used.min(total)) * 1000 / u128::from(total);
    let permille = u16::try_from(permille).ok()?;
    let used = UsedPermille::try_new(permille);
    assert!(used.is_some(), "used memory stays within the total");
    used
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permille(value: u16) -> UsedPermille {
        UsedPermille::try_new(value).unwrap()
    }

    #[test]
    fn memory_in_use_is_a_share_of_the_total_and_none_when_there_is_none() {
        assert_eq!(memory_used(0, 0), None);
        assert_eq!(memory_used(0, 16), Some(permille(0)));
        assert_eq!(memory_used(4, 16), Some(permille(250)));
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
    fn this_machine_s_use_is_read_each_time_it_is_asked() {
        let gauge = Gauge::default();
        for _ in 0..2 {
            let used = gauge.read().unwrap();
            assert_ne!(used.memory, UsedPermille::ZERO);
        }
    }
}
