use std::fmt;
use std::num::NonZeroU16;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowShift {
    Up(NonZeroU16),
    Down(NonZeroU16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unshiftable {
    Still,
    Past { by: i32, rows: NonZeroU16 },
    Unsaid { by: i32, said: usize },
}

impl fmt::Display for Unshiftable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unshiftable::Still => f.write_str("a scrolled frame shifts by 0 rows"),
            Unshiftable::Past { by, rows } => {
                write!(f, "a frame of {rows} rows cannot scroll by {by}")
            }
            Unshiftable::Unsaid { by, said } => {
                write!(
                    f,
                    "a frame scrolled by {by} says {said} of the rows it reveals"
                )
            }
        }
    }
}

impl std::error::Error for Unshiftable {}

impl RowShift {
    pub fn within(by: i32, rows: NonZeroU16) -> Result<RowShift, Unshiftable> {
        let count = u16::try_from(by.unsigned_abs())
            .ok()
            .filter(|count| *count < rows.get())
            .ok_or(Unshiftable::Past { by, rows })?;
        let count = NonZeroU16::new(count).ok_or(Unshiftable::Still)?;
        Ok(if by > 0 {
            RowShift::Up(count)
        } else {
            RowShift::Down(count)
        })
    }

    #[must_use]
    pub fn by(self) -> i32 {
        match self {
            RowShift::Up(count) => i32::from(count.get()),
            RowShift::Down(count) => -i32::from(count.get()),
        }
    }

    #[must_use]
    pub fn count(self) -> usize {
        let (RowShift::Up(count) | RowShift::Down(count)) = self;
        usize::from(count.get())
    }

    #[must_use]
    pub fn source(self, row: usize, row_count: usize) -> Option<usize> {
        assert!(row < row_count, "row {row} of {row_count}");
        match self {
            RowShift::Up(_) => Some(row + self.count()).filter(|source| *source < row_count),
            RowShift::Down(_) => row.checked_sub(self.count()),
        }
    }

    fn revealed(self, row_count: usize) -> Range<usize> {
        let kept = row_count
            .checked_sub(self.count())
            .filter(|kept| *kept > 0)
            .expect("a shift keeps at least one row");
        match self {
            RowShift::Up(_) => kept..row_count,
            RowShift::Down(_) => 0..self.count(),
        }
    }

    pub fn said_by(
        self,
        distinct_rows: impl Iterator<Item = usize>,
        row_count: usize,
    ) -> Result<(), Unshiftable> {
        let revealed = self.revealed(row_count);
        let said = distinct_rows.filter(|row| revealed.contains(row)).count();
        if said == revealed.len() {
            Ok(())
        } else {
            Err(Unshiftable::Unsaid {
                by: self.by(),
                said,
            })
        }
    }

    pub fn rotate<T>(self, rows: &mut [T]) {
        assert!(
            self.count() < rows.len(),
            "a shift of {} among {} rows",
            self.by(),
            rows.len()
        );
        match self {
            RowShift::Up(_) => rows.rotate_left(self.count()),
            RowShift::Down(_) => rows.rotate_right(self.count()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(count: u16) -> NonZeroU16 {
        NonZeroU16::new(count).unwrap()
    }

    #[test]
    fn a_shift_moves_some_rows_and_keeps_some() {
        assert_eq!(RowShift::within(1, rows(3)), Ok(RowShift::Up(rows(1))));
        assert_eq!(RowShift::within(-2, rows(3)), Ok(RowShift::Down(rows(2))));
        assert_eq!(RowShift::within(0, rows(3)), Err(Unshiftable::Still));
        assert_eq!(RowShift::within(0, rows(1)), Err(Unshiftable::Still));
        for by in [3, -3, 65_537, i32::MAX, i32::MIN] {
            let past = Unshiftable::Past { by, rows: rows(3) };
            assert_eq!(RowShift::within(by, rows(3)), Err(past));
        }
        for by in [-2, -1, 1, 2] {
            assert_eq!(RowShift::within(by, rows(3)).unwrap().by(), by);
        }
    }

    #[test]
    fn a_shift_is_said_by_every_row_it_reveals() {
        let up = RowShift::Up(rows(2));
        let down = RowShift::Down(rows(2));
        assert_eq!(up.said_by([0, 2, 3].into_iter(), 4), Ok(()));
        assert_eq!(down.said_by([0, 1, 3].into_iter(), 4), Ok(()));
        let unsaid = |by, said| Err(Unshiftable::Unsaid { by, said });
        assert_eq!(up.said_by([0, 1, 3].into_iter(), 4), unsaid(2, 1));
        assert_eq!(down.said_by([2, 3].into_iter(), 4), unsaid(-2, 0));
    }

    #[test]
    fn rotated_rows_come_from_their_source_and_the_rest_are_revealed() {
        let before = ['a', 'b', 'c', 'd'];
        for (by, moved) in [
            (1, ['b', 'c', 'd', 'a']),
            (3, ['d', 'a', 'b', 'c']),
            (-1, ['d', 'a', 'b', 'c']),
            (-3, ['b', 'c', 'd', 'a']),
        ] {
            let shift = RowShift::within(by, rows(4)).unwrap();
            let mut after = before;
            shift.rotate(&mut after);
            assert_eq!(after, moved, "by {by}");
            for (row, shown) in after.iter().enumerate() {
                let source = shift.source(row, before.len());
                assert_eq!(source.is_none(), shift.revealed(4).contains(&row));
                assert!(source.is_none_or(|source| before[source] == *shown));
            }
            assert_eq!(shift.revealed(4).len(), shift.count());
        }
    }
}
