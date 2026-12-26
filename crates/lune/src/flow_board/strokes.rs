use std::collections::BTreeMap;
use std::ops::Range;

use super::layout::Net;
use crate::flow_pick::Waits;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Weight {
    #[default]
    None,
    Dashed,
    Solid,
}

impl Weight {
    #[must_use]
    pub const fn of(waits: Waits) -> Weight {
        match waits {
            Waits::ToStart => Weight::Solid,
            Waits::ToLand => Weight::Dashed,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Arms {
    pub up: Weight,
    pub right: Weight,
    pub down: Weight,
    pub left: Weight,
}

impl Arms {
    fn and(self, other: Arms) -> Arms {
        Arms {
            up: self.up.max(other.up),
            right: self.right.max(other.right),
            down: self.down.max(other.down),
            left: self.left.max(other.left),
        }
    }

    fn is_upright(self) -> bool {
        self.up != Weight::None || self.down != Weight::None
    }

    #[must_use]
    pub fn glyph(self) -> &'static str {
        let has = |arm: Weight| arm != Weight::None;
        let solid = [self.up, self.right, self.down, self.left].contains(&Weight::Solid);
        if self.down == Weight::Dashed && self.up == Weight::Solid && self.right == Weight::Solid {
            return "┡";
        }
        let (both, dashed) = match (
            has(self.up),
            has(self.right),
            has(self.down),
            has(self.left),
        ) {
            (true, true, true, true) => ("╋", "┼"),
            (true, true, true, false) => ("┣", "├"),
            (true, false, true, true) => ("┫", "┤"),
            (false, true, true, true) => ("┳", "┬"),
            (true, true, false, true) => ("┻", "┴"),
            (true, true, false, false) => ("┗", "└"),
            (true, false, false, true) => ("┛", "┘"),
            (false, true, true, false) => ("┏", "┌"),
            (false, false, true, true) => ("┓", "┐"),
            (true | false, false, true | false, false) => ("┃", "╎"),
            (false, _, false, _) => ("━", "╌"),
        };
        if solid { both } else { dashed }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stroke {
    net: Net,
    arms: Arms,
    lit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drawn {
    pub glyph: &'static str,
    pub lit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pen {
    pub net: Net,
    pub weight: Weight,
    pub lit: bool,
}

pub struct Strokes {
    rows: Range<usize>,
    cells: BTreeMap<(usize, u16), Vec<Stroke>>,
}

impl Strokes {
    #[must_use]
    pub const fn within(rows: Range<usize>) -> Strokes {
        Strokes {
            rows,
            cells: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, row: usize, x: u16, pen: Pen, arms: Arms) {
        if !self.rows.contains(&row) {
            return;
        }
        let strokes = self.cells.entry((row, x)).or_default();
        if let Some(same) = strokes.iter_mut().find(|it| it.net == pen.net) {
            same.arms = same.arms.and(arms);
            same.lit |= pen.lit;
        } else {
            strokes.push(Stroke {
                net: pen.net,
                arms,
                lit: pen.lit,
            });
        }
    }

    pub fn across(&mut self, row: usize, columns: Range<u16>, pen: Pen) {
        let arms = Arms {
            left: pen.weight,
            right: pen.weight,
            ..Arms::default()
        };
        for x in columns {
            self.add(row, x, pen, arms);
        }
    }

    pub fn down(&mut self, rows: Range<usize>, x: u16, pen: Pen) {
        let arms = Arms {
            up: pen.weight,
            down: pen.weight,
            ..Arms::default()
        };
        for row in rows.start.max(self.rows.start)..rows.end.min(self.rows.end) {
            self.add(row, x, pen, arms);
        }
    }

    pub fn drawn(&self) -> impl Iterator<Item = (usize, u16, Drawn)> {
        self.cells.iter().map(|((row, x), strokes)| {
            let first = |it: &&Stroke| (it.lit, it.arms.is_upright(), it.net);
            let on_top = strokes.iter().max_by_key(first);
            let on_top = on_top.expect("a drawn cell has a stroke");
            let drawn = Drawn {
                glyph: on_top.arms.glyph(),
                lit: on_top.lit,
            };
            (*row, *x, drawn)
        })
    }
}
