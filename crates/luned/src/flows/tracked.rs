use std::ops::Deref;

#[derive(Debug, Default)]
pub(super) struct Tracked<T> {
    held: T,
    changes: u64,
}

impl<T> Tracked<T> {
    pub(super) const fn of(held: T) -> Self {
        Self { held, changes: 0 }
    }

    pub(super) const fn changes(&self) -> u64 {
        self.changes
    }

    pub(super) fn change(&mut self) -> &mut T {
        self.count_change();
        &mut self.held
    }

    pub(super) fn change_if<R>(&mut self, change: impl FnOnce(&mut T) -> (bool, R)) -> R {
        let (changed, said) = change(&mut self.held);
        if changed {
            self.count_change();
        }
        said
    }

    fn count_change(&mut self) {
        self.changes = self
            .changes
            .checked_add(1)
            .expect("a u64 of changes is never used up");
    }
}

impl<T> Deref for Tracked<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.held
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_change_counts() {
        let mut tracked = Tracked::of(vec![1]);
        assert_eq!(tracked.len(), 1);
        assert_eq!(tracked.changes(), 0);
        tracked.change().push(2);
        assert_eq!(tracked.changes(), 1);
        assert_eq!(tracked.change_if(|held| (false, held.len())), 2);
        assert_eq!(tracked.changes(), 1);
        assert_eq!(tracked.change_if(|held| (true, held.pop())), Some(2));
        assert_eq!(tracked.changes(), 2);
    }
}
