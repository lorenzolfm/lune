use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use luned::LocalWatch;
use luned::tasks::AbortOnDrop;
use tokio::runtime::{Handle, RuntimeFlavor};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::commands::causes;
use crate::daemon::{self, Current};
use crate::host::{Event, ToLoop};

const AGAIN: Duration = Duration::from_secs(1);

const MAKING_WAY: Duration = Duration::from_millis(50);

const _: () = assert!(MAKING_WAY.as_millis() < AGAIN.as_millis());

#[derive(Clone, Debug)]
pub struct Reconnect(Arc<Notify>);

impl Reconnect {
    pub fn now(&self) {
        self.0.notify_one();
    }
}

pub fn start(folder: PathBuf, events: ToLoop, waiter: LocalWatch) -> AbortOnDrop<()> {
    start_with_retry(folder, events, waiter).0
}

pub fn start_with_retry(
    folder: PathBuf,
    events: ToLoop,
    waiter: LocalWatch,
) -> (AbortOnDrop<()>, Reconnect) {
    assert!(
        !folder.as_os_str().is_empty(),
        "watch starts with a daemon folder"
    );
    let notify = Arc::new(Notify::new());
    let handle = AbortOnDrop::new(luned::tasks::shared().spawn(watch(
        folder,
        events,
        waiter,
        Arc::clone(&notify),
    )));
    (handle, Reconnect(notify))
}

async fn pace_or_retry(next_attempt: Instant, retry: &Notify) {
    tokio::select! {
        () = tokio::time::sleep_until(next_attempt) => {}
        () = retry.notified() => {}
    }
}

async fn watch(folder: PathBuf, events: ToLoop, waiter: LocalWatch, retry: Arc<Notify>) {
    assert_eq!(
        Handle::current().runtime_flavor(),
        RuntimeFlavor::MultiThread,
        "watch blocks in place to send events"
    );
    loop {
        let reaching = Instant::now();
        let failure = match daemon::current(&folder).await {
            Ok(Current { daemon, .. }) => match daemon.watching(luned::ANSWER, waiter) {
                Ok(mut watching) => loop {
                    match watching.next().await {
                        Ok(watched) => {
                            let sent = tokio::task::block_in_place(|| {
                                events.send(Event::Daemon(Ok(watched.host)))
                            });
                            if sent.is_err() {
                                return;
                            }
                        }
                        Err(error) => break causes(&error),
                    }
                },
                Err(unsent) => unsent.to_string(),
            },
            Err(why) => why,
        };
        if tokio::task::block_in_place(|| events.send(Event::Daemon(Err(failure)))).is_err() {
            return;
        }
        let next_attempt = (reaching + AGAIN).max(Instant::now() + MAKING_WAY);
        assert!(
            next_attempt >= reaching + AGAIN,
            "watch paces reconnect attempts by at least AGAIN"
        );
        pace_or_retry(next_attempt, &retry).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_now_wakes_pacing_sleep_immediately() {
        luned::tasks::shared().block_on(async {
            let notify = Arc::new(Notify::new());
            let reconnect = Reconnect(Arc::clone(&notify));
            let began = lune_waits::Began::now();
            let far_deadline = Instant::now() + lune_waits::OUTLASTING;
            let pacing = tokio::spawn({
                let notify = Arc::clone(&notify);
                async move {
                    pace_or_retry(far_deadline, &notify).await;
                }
            });
            tokio::task::yield_now().await;
            reconnect.now();
            lune_waits::awaited("reconnect wakes pacing sleep", pacing)
                .await
                .expect("pacing task completes");
            assert!(
                began.lasted().is_under(lune_waits::OUTLASTING),
                "retry should wake before the far deadline"
            );
        });
    }
}
