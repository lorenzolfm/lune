use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use tokio_stream::Stream;

use super::Watchers;

#[derive(Default)]
pub(super) struct Watching {
    waiting: AtomicUsize,
    asked: AtomicBool,
}

impl Watching {
    pub(super) fn looked(&self) -> bool {
        let asked = self.asked.swap(false, Ordering::Relaxed);
        asked || self.waiting.load(Ordering::Relaxed) > 0
    }

    #[cfg(test)]
    pub(super) fn waiting(&self) -> usize {
        self.waiting.load(Ordering::Relaxed)
    }

    fn began(&self) {
        self.asked.store(true, Ordering::Relaxed);
        self.waiting.fetch_add(1, Ordering::Relaxed);
    }

    fn ended(&self) {
        let lessened = self
            .waiting
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |waiting| {
                waiting.checked_sub(1)
            });
        assert!(lessened.is_ok(), "a wait ends only once it began");
    }
}

pub(super) struct Waits<'a>(&'a Watching);

impl<'a> Waits<'a> {
    pub(super) fn on(watching: &'a Watching) -> Self {
        watching.began();
        Waits(watching)
    }
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.0.ended();
    }
}

pub(super) struct Counted<T> {
    stream: Pin<Box<dyn Stream<Item = T> + Send>>,
    watchers: Arc<Watchers>,
}

impl<T> Counted<T> {
    pub(super) fn on<S>(watchers: Arc<Watchers>, stream: S) -> Self
    where
        S: Stream<Item = T> + Send + 'static,
    {
        watchers.streams.began();
        Counted {
            stream: Box::pin(stream),
            watchers,
        }
    }
}

impl<T> Drop for Counted<T> {
    fn drop(&mut self) {
        self.watchers.streams.ended();
    }
}

impl<T> Stream for Counted<T> {
    type Item = T;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<T>> {
        self.stream.as_mut().poll_next(context)
    }
}
