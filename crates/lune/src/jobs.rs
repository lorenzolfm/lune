use std::fmt;
use std::num::NonZeroUsize;
use std::sync::{Arc, LazyLock};
use std::thread;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};
use tokio::task::JoinHandle;

use crate::due::Due;
use crate::host::{Event, Events};

pub const JOBS_MAX: usize = 32;

const JOBS_MAX_NONZERO: NonZeroUsize = NonZeroUsize::MIN.saturating_add(JOBS_MAX - 1);

const _: () = assert!(
    JOBS_MAX_NONZERO.get() == JOBS_MAX,
    "lune runs at least one background job at once"
);
const _: () = assert!(
    JOBS_MAX >= luned::HELD_MAX + luned::ASKED_MAX,
    "lune can fill its local luned channel before refusing background jobs"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Busy {
    jobs_max: NonZeroUsize,
}

impl fmt::Display for Busy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "lune runs at most {} background jobs at once",
            self.jobs_max
        )
    }
}

impl std::error::Error for Busy {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panicked;

struct Pool {
    slots: Arc<Semaphore>,
    jobs_max: NonZeroUsize,
}

impl Pool {
    fn new(jobs_max: NonZeroUsize) -> Pool {
        let slots = Arc::new(Semaphore::new(jobs_max.get()));
        assert_eq!(
            slots.available_permits(),
            jobs_max.get(),
            "job slots start full"
        );
        Pool { slots, jobs_max }
    }

    fn try_slot(&self) -> Result<Slot, Busy> {
        assert!(!self.slots.is_closed(), "job slots are never closed");
        assert!(
            self.slots.available_permits() <= self.jobs_max.get(),
            "job slots hold at most {} places",
            self.jobs_max
        );
        match Arc::clone(&self.slots).try_acquire_owned() {
            Ok(permit) => {
                assert!(
                    self.slots.available_permits() < self.jobs_max.get(),
                    "an active job occupies a slot"
                );
                Ok(Slot(permit))
            }
            Err(TryAcquireError::NoPermits) => Err(Busy {
                jobs_max: self.jobs_max,
            }),
            Err(TryAcquireError::Closed) => unreachable!("job slots are never closed"),
        }
    }
}

static SHARED: LazyLock<Pool> = LazyLock::new(|| Pool::new(JOBS_MAX_NONZERO));

#[cfg(test)]
thread_local! {
    static TEST_POOL: std::cell::RefCell<Option<Pool>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_full_pool<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(Option<Pool>);

    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_POOL.with(|cell| {
                *cell.borrow_mut() = self.0.take();
            });
        }
    }

    let pool = Pool::new(JOBS_MAX_NONZERO);
    let mut held = Vec::with_capacity(JOBS_MAX);
    while let Ok(slot) = pool.try_slot() {
        held.push(slot);
    }
    assert_eq!(held.len(), JOBS_MAX, "a fresh pool fills to JOBS_MAX");
    let previous = TEST_POOL.with(|cell| cell.borrow_mut().replace(pool));
    let _reset = Reset(previous);
    let result = f();
    drop(held);
    result
}

pub fn try_slot() -> Result<Slot, Busy> {
    #[cfg(test)]
    if let Some(result) = TEST_POOL.with(|cell| cell.borrow().as_ref().map(Pool::try_slot)) {
        return result;
    }
    SHARED.try_slot()
}

pub struct Slot(OwnedSemaphorePermit);

impl Slot {
    pub fn run(self, work: impl FnOnce() + Send + 'static) -> Job {
        let permit = self.0;
        let handle = luned::tasks::shared().spawn_blocking(move || {
            let _held = permit;
            work();
        });
        Job(Running::Pooled(handle))
    }

    pub fn run_due<T: 'static>(
        self,
        events: &Events,
        answer: impl FnOnce(Result<T, String>) -> Event + Send + 'static,
        work: impl FnOnce(Due<T>) + Send + 'static,
    ) -> Job {
        let events = events.to_loop();
        self.run(move || {
            let due = Due::on_worker(events, answer);
            work(due);
        })
    }
}

pub struct Job(Running);

enum Running {
    Pooled(JoinHandle<()>),
    Thread(thread::JoinHandle<()>),
}

impl Job {
    pub fn from_thread(handle: thread::JoinHandle<()>) -> Job {
        Job(Running::Thread(handle))
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        match &self.0 {
            Running::Pooled(handle) => handle.is_finished(),
            Running::Thread(handle) => handle.is_finished(),
        }
    }

    pub fn wait(self) -> Result<(), Panicked> {
        match self.0 {
            Running::Pooled(handle) => {
                assert!(
                    tokio::runtime::Handle::try_current().is_err(),
                    "Job::wait runs outside the tokio runtime"
                );
                match luned::tasks::shared().block_on(handle) {
                    Ok(()) => Ok(()),
                    Err(ended) => {
                        assert!(ended.is_panic(), "a background job is never cancelled");
                        Err(Panicked)
                    }
                }
            }
            Running::Thread(handle) => handle.join().map_err(|_| Panicked),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::{Arc, Barrier};
    use std::thread;

    use super::{Busy, Job, Panicked, Pool};

    fn nonzero(value: usize) -> NonZeroUsize {
        NonZeroUsize::new(value).unwrap()
    }

    #[test]
    fn a_pool_bounds_concurrent_jobs_and_frees_slots_when_they_end() {
        let pool = Pool::new(nonzero(2));
        let release = Arc::new(Barrier::new(3));

        let first = {
            let release = Arc::clone(&release);
            pool.try_slot().unwrap().run(move || {
                release.wait();
            })
        };
        let second = {
            let release = Arc::clone(&release);
            pool.try_slot().unwrap().run(move || {
                release.wait();
            })
        };

        assert_eq!(
            pool.try_slot().err(),
            Some(Busy {
                jobs_max: nonzero(2)
            })
        );

        release.wait();
        assert_eq!(first.wait(), Ok(()));
        assert_eq!(second.wait(), Ok(()));

        let third = pool.try_slot().unwrap().run(|| {});
        assert_eq!(third.wait(), Ok(()));
    }

    #[test]
    fn a_panicking_job_frees_its_slot_and_reports_panic_on_wait() {
        let pool = Pool::new(nonzero(1));
        let panicked = pool.try_slot().unwrap().run(|| {
            panic!("a background job that panicked");
        });
        assert_eq!(panicked.wait(), Err(Panicked));

        let after = pool.try_slot().unwrap().run(|| {});
        assert_eq!(after.wait(), Ok(()));
    }

    #[test]
    fn dropping_an_unused_slot_frees_it_at_once() {
        let pool = Pool::new(nonzero(1));
        let slot = pool.try_slot().unwrap();
        assert_eq!(
            pool.try_slot().err(),
            Some(Busy {
                jobs_max: nonzero(1)
            })
        );
        drop(slot);
        let next = pool.try_slot().unwrap().run(|| {});
        assert_eq!(next.wait(), Ok(()));
    }

    #[test]
    fn from_thread_waits_for_a_dedicated_thread_and_reports_its_panic() {
        let clean = Job::from_thread(thread::spawn(|| {}));
        assert_eq!(clean.wait(), Ok(()));

        let panicked = Job::from_thread(thread::spawn(|| {
            panic!("a dedicated thread that panicked");
        }));
        assert_eq!(panicked.wait(), Err(Panicked));
    }

    #[test]
    fn run_due_reports_unanswered_on_panic_and_frees_slot() {
        let pool = Pool::new(nonzero(1));
        let (events, heard) = crate::host::events();
        let panicked = pool.try_slot().unwrap().run_due::<()>(
            &events,
            |ended| crate::host::Event::Voiced { number: 7, ended },
            |_due| {
                panic!("a due background job that panicked");
            },
        );
        assert_eq!(panicked.wait(), Err(Panicked));
        let event = heard.recv().expect("panic still sends Due unanswered");
        assert!(matches!(
            event,
            crate::host::Event::Voiced {
                number: 7,
                ended: Err(ref why)
            } if why == crate::due::UNANSWERED
        ));

        let next = pool.try_slot().unwrap().run(|| {});
        assert_eq!(next.wait(), Ok(()));
    }
}
