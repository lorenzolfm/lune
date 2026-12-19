use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

#[derive(Debug)]
pub(crate) struct Ring {
    slots: Box<[AtomicU32]>,
    channels: usize,
    popped: AtomicU64,
    pushed: AtomicU64,
}

impl Ring {
    pub(crate) fn new(samples_min: usize, channels: u16) -> Self {
        let channels = usize::from(channels.max(1));
        let capacity = samples_min.max(channels * 2).next_multiple_of(channels);
        Self {
            slots: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
            channels,
            popped: AtomicU64::new(0),
            pushed: AtomicU64::new(0),
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn len(&self) -> usize {
        let popped = self.popped.load(Ordering::Acquire);
        let pushed = self.pushed.load(Ordering::Acquire);
        pushed.saturating_sub(popped) as usize
    }

    pub(crate) fn push<T: Copy>(&self, samples: &[T], into: impl Fn(T) -> f32) -> usize {
        let pushed = self.pushed.load(Ordering::Relaxed);
        let popped = self.popped.load(Ordering::Acquire);
        let held = pushed.saturating_sub(popped) as usize;
        let room = self.capacity().saturating_sub(held);
        let taken = room.min(samples.len()) / self.channels * self.channels;
        for (slot, &sample) in self.slots_from(pushed).zip(&samples[..taken]) {
            slot.store(into(sample).to_bits(), Ordering::Relaxed);
        }
        self.pushed.store(pushed + taken as u64, Ordering::Release);
        taken
    }

    pub(crate) fn pop<T>(&self, out: &mut [T], mut from: impl FnMut(f32) -> T) -> usize {
        let popped = self.popped.load(Ordering::Relaxed);
        let pushed = self.pushed.load(Ordering::Acquire);
        let held = pushed.saturating_sub(popped) as usize;
        let taken = held.min(out.len());
        for (slot, sample) in self.slots_from(popped).zip(&mut out[..taken]) {
            *sample = from(f32::from_bits(slot.load(Ordering::Relaxed)));
        }
        self.popped.store(popped + taken as u64, Ordering::Release);
        taken
    }

    fn slots_from(&self, at: u64) -> impl Iterator<Item = &AtomicU32> {
        let (before, after) = self.slots.split_at((at % self.slots.len() as u64) as usize);
        after.iter().chain(before)
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    fn same(sample: f32) -> f32 {
        sample
    }

    #[test]
    fn a_full_ring_takes_whole_frames_only() {
        let ring = Ring::new(5, 2);
        assert_eq!(ring.capacity(), 6);
        assert_eq!(ring.push(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], same), 6);
        let mut one = [0.0];
        assert_eq!(ring.pop(&mut one, same), 1);
        assert_eq!(ring.push(&[7.0, 8.0], same), 0);
        assert_eq!(ring.pop(&mut one, same), 1);
        assert_eq!(ring.push(&[7.0, 8.0, 9.0, 10.0], same), 2);
        let mut rest = [0.0; 8];
        assert_eq!(ring.pop(&mut rest, same), 6);
        assert_eq!(rest, [3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 0.0, 0.0]);
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn every_sample_crosses_threads_once_and_in_order() {
        const COUNT: usize = 200_000;
        let ring = Ring::new(64, 2);
        let sent: Vec<f32> = (0..COUNT).map(|at| at as f32).collect();
        let mut got = Vec::with_capacity(COUNT);
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut left = sent.as_slice();
                while !left.is_empty() {
                    let batch = &left[..left.len().min(26)];
                    let taken = ring.push(batch, same);
                    assert!(taken.is_multiple_of(2));
                    left = &left[taken..];
                    if taken == 0 {
                        thread::yield_now();
                    }
                }
            });
            let mut out = [0.0; 14];
            while got.len() < COUNT {
                let taken = ring.pop(&mut out, same);
                assert!(taken.is_multiple_of(2));
                got.extend_from_slice(&out[..taken]);
                if taken == 0 {
                    thread::yield_now();
                }
            }
        });
        assert_eq!(got, sent);
    }
}
