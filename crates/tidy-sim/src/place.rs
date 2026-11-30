//! Cell placement on a page: footprint-aware, order-preserving first fit with pinned cells.

use crate::model::{Footprint, Grid};

/// The result of placing one page.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Fit {
    /// `(cell, input index)` sorted by cell: screen order.
    pub placed: Vec<(u8, usize)>,
    /// Input indexes that did not fit. Order preserved.
    pub overflow: Vec<usize>,
    /// Input indexes whose pin was unusable (outside the grid or overlapping). They were placed as
    /// unpinned icons.
    pub bad_pins: Vec<usize>,
}

struct Occupancy {
    cols: usize,
    rows: usize,
    used: Vec<bool>,
}

impl Occupancy {
    fn new(grid: Grid) -> Self {
        Self {
            cols: usize::from(grid.cols()),
            rows: usize::from(grid.rows()),
            used: vec![false; grid.cells()],
        }
    }

    fn fits(&self, cell: usize, f: Footprint) -> bool {
        let (w, h) = (usize::from(f.w), usize::from(f.h));
        let (col, row) = (cell % self.cols, cell / self.cols);
        if row >= self.rows || col + w > self.cols || row + h > self.rows {
            return false;
        }
        (0..h).all(|dy| (0..w).all(|dx| !self.used[cell + dy * self.cols + dx]))
    }

    fn mark(&mut self, cell: usize, f: Footprint) {
        for dy in 0..usize::from(f.h) {
            for dx in 0..usize::from(f.w) {
                self.used[cell + dy * self.cols + dx] = true;
            }
        }
    }
}

/// Place `items` (footprint, optional pinned cell) on a page of `grid`.
///
/// Pinned items go to their cell first. The others fill the page in list order: each takes the first free
/// spot at or after the previous one. The first item that does not fit sends itself and every later
/// unpinned item to `overflow`, so order is never reshuffled by the spill.
pub fn place(grid: Grid, items: &[(Footprint, Option<u8>)]) -> Fit {
    let mut occ = Occupancy::new(grid);
    let mut cells: Vec<Option<usize>> = vec![None; items.len()];
    let mut fit = Fit::default();
    for (i, (f, pin)) in items.iter().enumerate() {
        if let Some(c) = pin.map(usize::from) {
            if occ.fits(c, *f) {
                occ.mark(c, *f);
                cells[i] = Some(c);
            } else {
                fit.bad_pins.push(i);
            }
        }
    }
    let mut cursor = 0;
    let mut full = false;
    for (i, (f, _)) in items.iter().enumerate() {
        if let Some(c) = cells[i] {
            // A pinned icon moves the cursor, so the unpinned icons after it flow after it. A list that is
            // not in screen order therefore reads back in another order (P19).
            cursor = cursor.max(c);
            continue;
        }
        if full {
            fit.overflow.push(i);
            continue;
        }
        if let Some(c) = (cursor..grid.cells()).find(|c| occ.fits(*c, *f)) {
            occ.mark(c, *f);
            cells[i] = Some(c);
            cursor = c;
        } else {
            full = true;
            fit.overflow.push(i);
        }
    }
    for (i, c) in cells.iter().enumerate() {
        if let Some(c) = c {
            let cell = u8::try_from(*c).expect("a Grid has at most 256 cells");
            fit.placed.push((cell, i));
        }
    }
    fit.placed.sort_unstable();
    fit
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Footprint = Footprint::ONE;
    const MEDIUM: Footprint = Footprint { w: 4, h: 2 };

    #[test]
    fn packs_in_order() {
        let items = vec![(ONE, None); 5];
        let fit = place(Grid::default(), &items);
        assert_eq!(
            fit.placed.iter().map(|p| p.0).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
        assert_eq!(fit.overflow.len(), 0);
    }

    #[test]
    fn pin_keeps_gap() {
        let items = vec![(ONE, None), (ONE, None), (ONE, Some(5))];
        let fit = place(Grid::default(), &items);
        assert_eq!(fit.placed, vec![(0, 0), (1, 1), (5, 2)]);
    }

    #[test]
    fn widget_leaves_gap_and_order_holds() {
        let items = vec![(ONE, None), (MEDIUM, None), (ONE, None)];
        let fit = place(Grid::default(), &items);
        assert_eq!(fit.placed, vec![(0, 0), (4, 1), (12, 2)]);
    }

    #[test]
    fn unpinned_after_a_pin_flow_after_it() {
        let items = vec![(ONE, None), (ONE, None), (ONE, Some(3)), (ONE, None)];
        let fit = place(Grid::default(), &items);
        assert_eq!(fit.placed, vec![(0, 0), (1, 1), (3, 2), (4, 3)]);
    }

    #[test]
    fn list_out_of_screen_order_reads_back_reordered() {
        // The pinned icon is listed last but pinned to cell 1: it reads back second.
        let items = vec![(ONE, None), (ONE, None), (ONE, Some(1))];
        let fit = place(Grid::default(), &items);
        assert_eq!(fit.placed, vec![(0, 0), (1, 2), (2, 1)]);
    }

    #[test]
    fn overflow_is_order_preserving() {
        let items = vec![(ONE, None); 26];
        let fit = place(Grid::default(), &items);
        assert_eq!(fit.overflow, vec![24, 25]);
    }

    #[test]
    fn bad_pin_is_placed_as_unpinned() {
        let items = vec![(MEDIUM, Some(2))];
        let fit = place(Grid::default(), &items);
        assert_eq!(fit.bad_pins, vec![0]);
        assert_eq!(fit.placed, vec![(0, 0)]);
    }
}
