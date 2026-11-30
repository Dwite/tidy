//! Footprint tables and 2-D page placement (O§12, spec §4, P16).
//!
//! A page is a `cols x rows` grid with at most 32 cells, so one page is one `u32` mask. A tile at
//! an anchor cell covers the cells of its [`Shape`]. [`place_page`] puts pinned tiles first, then
//! every other tile at the first cell where it fits, in reading order.
//!
//! First-fit means a later small icon can fill a hole an earlier widget skipped. That is how
//! the phone lays out a page `[inf]`. Nothing in this crate checks it against a real device yet.

use std::borrow::Cow;

use plist::Value;

use crate::id::{Cell, ItemId};
use crate::item::{Shape, Tile, raw_footing};
use crate::layout::{Grid, Pins};

/// Most cells one page can have. A page fits in a `u32` mask.
pub const MAX_PAGE_CELLS: u8 = 32;

/// `table[shape][cell]` is the occupancy mask of `shape` anchored at `cell` (its top-left
/// corner), or `None` when the shape does not fit there.
pub type FootprintTable = [[Option<u32>; MAX_PAGE_CELLS as usize]; 4];

/// Footprint masks for one grid size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Footprints {
    cols: u8,
    rows: u8,
    table: FootprintTable,
}

impl Footprints {
    /// Build the table. A grid with no cells, or more than 32, gets an all-`None` table.
    pub const fn new(cols: u8, rows: u8) -> Self {
        let mut table: FootprintTable = [[None; MAX_PAGE_CELLS as usize]; 4];
        let total = cols as u16 * rows as u16;
        if total != 0 && total <= MAX_PAGE_CELLS as u16 {
            let mut s = 0;
            while s < Shape::ALL.len() {
                let (w, h) = Shape::ALL[s].size();
                let mut cell = 0u8;
                while (cell as u16) < total {
                    let col = cell % cols;
                    let row = cell / cols;
                    if col + w <= cols && row + h <= rows {
                        let mut mask = 0u32;
                        let mut dy = 0;
                        while dy < h {
                            let mut dx = 0;
                            while dx < w {
                                mask |= 1 << ((row + dy) * cols + col + dx);
                                dx += 1;
                            }
                            dy += 1;
                        }
                        table[s][cell as usize] = Some(mask);
                    }
                    cell += 1;
                }
                s += 1;
            }
        }
        Self { cols, rows, table }
    }

    pub const fn cols(&self) -> u8 {
        self.cols
    }

    pub const fn rows(&self) -> u8 {
        self.rows
    }

    /// Cells on the page, or 0 when the grid is empty or larger than 32 cells.
    #[allow(clippy::cast_possible_truncation)] // the cast runs only when total <= 32
    pub const fn cells(&self) -> u8 {
        let total = self.cols as u16 * self.rows as u16;
        if total <= MAX_PAGE_CELLS as u16 {
            total as u8
        } else {
            0
        }
    }

    /// Occupancy mask of `shape` anchored at `cell`. `None` when it does not fit there.
    pub const fn mask(&self, shape: Shape, cell: Cell) -> Option<u32> {
        self.table[shape.index()][cell.get() as usize]
    }

    /// The raw table, `table[shape.index()][cell]`.
    pub const fn table(&self) -> &FootprintTable {
        &self.table
    }
}

/// Footprints of the default iPhone grid, 4 x 6 (spec §4).
pub static FOOTPRINT: Footprints = Footprints::new(4, 6);

impl Grid {
    /// The footprint table of this grid.
    pub const fn footprints(&self) -> Footprints {
        Footprints::new(self.cols, self.rows)
    }
}

/// The footprint table of `grid`. The default grid borrows [`FOOTPRINT`], so `Layout::new`
/// does not rebuild the table for every page it checks.
fn table_for(grid: &Grid) -> Cow<'static, Footprints> {
    if (grid.cols, grid.rows) == (FOOTPRINT.cols, FOOTPRINT.rows) {
        Cow::Borrowed(&FOOTPRINT)
    } else {
        Cow::Owned(grid.footprints())
    }
}

/// Why a page cannot be placed. `tile` is an index into the tile list.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlaceError {
    /// The grid has no cells, or more than 32.
    #[error("grid has {cols} x {rows} cells, a page needs 1 to 32")]
    BadGrid { cols: u8, rows: u8 },
    /// The tile is an item we cannot size (P37).
    #[error("tile {tile} has an unknown footprint")]
    UnknownFootprint { tile: usize },
    /// A pin names an item that is not on the page.
    #[error("pinned item is not on the page")]
    PinNotOnPage(ItemId),
    /// Two pins name one item.
    #[error("item pinned twice")]
    PinDuplicate(ItemId),
    /// The pinned item does not fit at its cell, or the cell is outside the grid.
    #[error("pin at cell {} is outside the grid", .0.get())]
    PinOutOfGrid(Cell),
    /// A pinned footprint covers a cell another pin covers.
    #[error("pin at cell {} overlaps another pin", .0.get())]
    PinOverlap(Cell),
    /// No free place is left for the tile (2-D, not only by cell count).
    #[error("tile {tile} does not fit on the page")]
    Unplaceable { tile: usize },
}

/// Place every tile of a page. Returns one anchor cell per tile, in tile order.
///
/// 1. Pinned tiles go to their pinned cells. Pins that overlap, leave the grid, repeat an item
///    or name an item not on the page are an error.
/// 2. Every other tile, in order, goes to the lowest cell where its whole footprint is free.
pub fn place_page(grid: &Grid, tiles: &[Tile], pins: &Pins) -> Result<Vec<Cell>, PlaceError> {
    let fp = table_for(grid);
    let total = fp.cells();
    if total == 0 {
        return Err(PlaceError::BadGrid {
            cols: grid.cols,
            rows: grid.rows,
        });
    }
    let mut placed: Vec<Option<Cell>> = vec![None; tiles.len()];
    let mut shapes = Vec::with_capacity(tiles.len());
    for (tile, t) in tiles.iter().enumerate() {
        shapes.push(t.shape().ok_or(PlaceError::UnknownFootprint { tile })?);
    }

    let mut occupied = 0u32;
    for (id, cell) in pins.iter() {
        let i = tiles
            .iter()
            .position(|t| t.id() == *id)
            .ok_or_else(|| PlaceError::PinNotOnPage(id.clone()))?;
        if placed[i].is_some() {
            return Err(PlaceError::PinDuplicate(id.clone()));
        }
        let mask = fp
            .mask(shapes[i], *cell)
            .ok_or(PlaceError::PinOutOfGrid(*cell))?;
        if occupied & mask != 0 {
            return Err(PlaceError::PinOverlap(*cell));
        }
        occupied |= mask;
        placed[i] = Some(*cell);
    }

    first_fit(&fp, &shapes, &mut placed, occupied)
}

/// Place tiles of these shapes, with no pins: each one at the lowest cell where its whole
/// footprint is free, in order. The same model as [`place_page`]. Returns one anchor cell per
/// shape.
pub(crate) fn place_shapes(grid: &Grid, shapes: &[Shape]) -> Result<Vec<Cell>, PlaceError> {
    let fp = table_for(grid);
    if fp.cells() == 0 {
        return Err(PlaceError::BadGrid {
            cols: grid.cols,
            rows: grid.rows,
        });
    }
    first_fit(&fp, shapes, &mut vec![None; shapes.len()], 0)
}

/// Every tile that `placed` leaves out goes to the lowest free cell where it fits, in order.
fn first_fit(
    fp: &Footprints,
    shapes: &[Shape],
    placed: &mut [Option<Cell>],
    mut occupied: u32,
) -> Result<Vec<Cell>, PlaceError> {
    for tile in 0..shapes.len() {
        if placed[tile].is_some() {
            continue;
        }
        let found = (0..fp.cells()).find_map(|c| {
            let cell = Cell::new(c)?;
            let mask = fp.mask(shapes[tile], cell)?;
            (occupied & mask == 0).then_some((cell, mask))
        });
        let (cell, mask) = found.ok_or(PlaceError::Unplaceable { tile })?;
        occupied |= mask;
        placed[tile] = Some(cell);
    }
    Ok(placed.iter().flatten().copied().collect())
}

/// What placement needs to know of one item of a page list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Footing {
    /// `None` when the item cannot be sized (P37).
    pub(crate) shape: Option<Shape>,
    /// A widget, a stack or any other widget-like item (P25 moves them).
    pub(crate) widget: bool,
    /// The cell the item is pinned to, if any.
    pub(crate) pin: Option<Cell>,
}

/// How the unpinned items of a list find their cells. Pinned items take their cells first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    /// The lowest free cell, from the top of the page: a later small item can fill a hole an
    /// earlier widget left ([`place_page`], the comparator's rule).
    FirstFit,
    /// The first free cell at or after the cell of the item before it; a pin moves that point
    /// forward. The rule of the fake SpringBoard (`tidy-sim` `place`), which a read's screen
    /// order fits.
    InOrder,
}

/// The cell of each item of a list under `rule`. `None` when a pin leaves the grid or overlaps
/// another, or an item finds no free cell.
pub(crate) fn cells_by(
    fp: &Footprints,
    shapes: &[Shape],
    pins: &[Option<Cell>],
    rule: Rule,
) -> Option<Vec<Cell>> {
    let total = fp.cells();
    let mut occupied = 0u32;
    let mut placed: Vec<Option<Cell>> = vec![None; shapes.len()];
    for (i, pin) in pins.iter().enumerate() {
        if let Some(cell) = *pin {
            let m = fp.mask(shapes[i], cell)?;
            if occupied & m != 0 {
                return None;
            }
            occupied |= m;
            placed[i] = Some(cell);
        }
    }
    let mut cursor = 0u8;
    for (i, shape) in shapes.iter().enumerate() {
        if let Some(c) = placed[i] {
            cursor = cursor.max(c.get());
            continue;
        }
        let from = if rule == Rule::InOrder { cursor } else { 0 };
        let (c, m) = (from..total).find_map(|c| {
            let m = fp.mask(*shape, Cell::new(c)?)?;
            (occupied & m == 0).then_some((c, m))
        })?;
        occupied |= m;
        cursor = c;
        placed[i] = Cell::new(c);
    }
    placed.into_iter().collect()
}

/// The footprint of each item of a page list as it goes out: a dictionary by [`raw_footing`], a
/// bare string as the app SpringBoard takes it for. `None` for an item that cannot be sized.
pub(crate) fn list_shape(v: &Value) -> (Option<Shape>, bool) {
    match v {
        Value::Dictionary(d) => raw_footing(d),
        Value::String(_) => (Some(Shape::S1x1), false),
        _ => (None, false),
    }
}

/// The cells of a page list as it goes out, with no pins, under [`Rule::FirstFit`]. `None` when
/// an item cannot be sized or the list does not fit. A list that passes K8 lands on these cells
/// under either rule.
pub(crate) fn list_cells(grid: &Grid, items: &[Value]) -> Option<Vec<Cell>> {
    let shapes = items
        .iter()
        .map(|v| list_shape(v).0)
        .collect::<Option<Vec<Shape>>>()?;
    cells_by(
        &table_for(grid),
        &shapes,
        &vec![None; shapes.len()],
        Rule::FirstFit,
    )
}

/// The placement-provability predicate (`selfcheck::Keep` rule K8): the items of one page list,
/// in the order they go out, land where tidy expects and read back in the same order. It holds
/// when
///
/// 1. every item has a known footprint;
/// 2. the list fits the grid under both rules tidy knows, [`Rule::FirstFit`] and
///    [`Rule::InOrder`], and the two give the same cells: which one the phone uses is `[inf]`
///    (P16), so a page they disagree on is unproven;
/// 3. those cells rise in list order, so a read lists the items in the order sent (P19);
/// 4. a page with a widget-like item holds nothing else. SpringBoard may move the widgets of a
///    page it lays out again (P25), and no device evidence says when or how, so a page with a
///    widget and any other item is unproven: a lone item is the only list no reorder changes.
///
/// # P25, the future relaxation
///
/// What is known of P25 comes from IS (`state.py:393-429`) and the fake SpringBoard
/// (`tidy-sim` `apply::reflow`): a page with 20 or more cells in use is laid out again with its
/// widgets first, in reverse order, then the other items. Under that rule a page with fewer
/// than 20 cells in use, or with one widget that is already first, keeps its order, and round 3
/// accepted both. Neither the 20-cell trigger nor "a leading widget stays put" has been seen on
/// a phone, so rule 4 refuses them until a device test shows them. With that evidence, rule 4
/// can become: on a page with 20 or more cells in use, at most one widget-like item, and it is
/// first. A real phone without widgets never meets rule 4.
pub(crate) fn placement_provable(grid: &Grid, items: &[Footing]) -> bool {
    let Some(shapes) = items
        .iter()
        .map(|f| f.shape)
        .collect::<Option<Vec<Shape>>>()
    else {
        return false;
    };
    let fp = table_for(grid);
    if fp.cells() == 0 {
        return false;
    }
    let pins: Vec<Option<Cell>> = items.iter().map(|f| f.pin).collect();
    let (Some(first), Some(in_order)) = (
        cells_by(&fp, &shapes, &pins, Rule::FirstFit),
        cells_by(&fp, &shapes, &pins, Rule::InOrder),
    ) else {
        return false;
    };
    let may_reflow = items.len() > 1 && items.iter().any(|f| f.widget);
    first == in_order && first.windows(2).all(|w| w[0] < w[1]) && !may_reflow
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(mask: u32) -> Vec<u8> {
        (0..32).filter(|b| mask & (1 << b) != 0).collect()
    }

    fn cell(n: u8) -> Cell {
        Cell::new(n).unwrap()
    }

    #[test]
    fn single_cell_masks_are_one_bit() {
        for c in 0..24 {
            assert_eq!(FOOTPRINT.mask(Shape::S1x1, cell(c)), Some(1 << c));
        }
        assert_eq!(FOOTPRINT.mask(Shape::S1x1, cell(24)), None);
        assert_eq!(FOOTPRINT.mask(Shape::S1x1, cell(31)), None);
    }

    #[test]
    fn small_widget_covers_a_2x2_block() {
        let m = FOOTPRINT.mask(Shape::W2x2, cell(0)).unwrap();
        assert_eq!(bits(m), vec![0, 1, 4, 5]);
        let m = FOOTPRINT.mask(Shape::W2x2, cell(9)).unwrap();
        assert_eq!(bits(m), vec![9, 10, 13, 14]);
    }

    #[test]
    fn small_widget_does_not_fit_at_the_right_edge_or_last_row() {
        assert!(FOOTPRINT.mask(Shape::W2x2, cell(3)).is_none());
        assert!(FOOTPRINT.mask(Shape::W2x2, cell(2)).is_some());
        assert!(FOOTPRINT.mask(Shape::W2x2, cell(20)).is_none());
        assert!(FOOTPRINT.mask(Shape::W2x2, cell(16)).is_some());
    }

    #[test]
    fn wide_widgets_anchor_only_in_column_zero() {
        for c in 0..24 {
            let fits = c % 4 == 0;
            assert_eq!(
                FOOTPRINT.mask(Shape::W4x2, cell(c)).is_some(),
                fits && c <= 16
            );
            assert_eq!(
                FOOTPRINT.mask(Shape::W4x4, cell(c)).is_some(),
                fits && c <= 8
            );
        }
        assert_eq!(
            bits(FOOTPRINT.mask(Shape::W4x2, cell(4)).unwrap()),
            (4..12).collect::<Vec<_>>()
        );
        assert_eq!(
            FOOTPRINT.mask(Shape::W4x4, cell(8)).unwrap().count_ones(),
            16
        );
    }

    #[test]
    fn mask_size_matches_shape_cells() {
        for s in Shape::ALL {
            for c in 0..24 {
                if let Some(m) = FOOTPRINT.mask(s, cell(c)) {
                    assert_eq!(m.count_ones(), u32::from(s.cells()));
                    assert_eq!(m >> 24, 0);
                }
            }
        }
    }

    #[test]
    fn table_follows_the_grid() {
        let narrow = Grid {
            cols: 2,
            rows: 3,
            ..Grid::default()
        }
        .footprints();
        assert_eq!(narrow.cells(), 6);
        assert!(narrow.mask(Shape::W4x2, cell(0)).is_none());
        assert_eq!(
            bits(narrow.mask(Shape::W2x2, cell(2)).unwrap()),
            vec![2, 3, 4, 5]
        );
        assert!(narrow.mask(Shape::S1x1, cell(6)).is_none());
    }

    #[test]
    fn oversized_or_empty_grids_have_no_footprints() {
        assert_eq!(Footprints::new(0, 6).cells(), 0);
        assert_eq!(Footprints::new(8, 5).cells(), 0);
        assert!(Footprints::new(8, 5).mask(Shape::S1x1, cell(0)).is_none());
        assert_eq!(Footprints::new(8, 4).cells(), 32);
        assert!(Footprints::new(8, 4).mask(Shape::S1x1, cell(31)).is_some());
    }

    #[test]
    fn static_table_equals_a_fresh_one() {
        assert_eq!(FOOTPRINT, Grid::default().footprints());
    }

    #[test]
    fn placement_on_the_default_grid_borrows_the_static_table() {
        let Cow::Borrowed(table) = table_for(&Grid::default()) else {
            panic!("the default grid builds its own table");
        };
        assert!(std::ptr::eq(table, &raw const FOOTPRINT));
        let wide = Grid {
            cols: 8,
            rows: 4,
            ..Grid::default()
        };
        assert_eq!(*table_for(&wide), wide.footprints());
    }
}

#[cfg(test)]
mod place_tests {
    use super::*;
    use crate::item::WidgetSize::{Large, Medium, Small};
    use crate::testkit::{icon, id, wid};

    fn cells(v: &[Cell]) -> Vec<u8> {
        v.iter().map(|c| c.get()).collect()
    }

    fn cell(n: u8) -> Cell {
        Cell::new(n).unwrap()
    }

    fn place(tiles: &[Tile], pins: &[(u32, u8)]) -> Result<Vec<Cell>, PlaceError> {
        let pins = Pins::new(pins.iter().map(|(n, c)| (id(*n), cell(*c))).collect());
        place_page(&Grid::default(), tiles, &pins)
    }

    #[test]
    fn empty_page_places_nothing() {
        assert_eq!(place(&[], &[]), Ok(vec![]));
    }

    #[test]
    fn icons_fill_in_reading_order() {
        let tiles: Vec<Tile> = (0..24).map(icon).collect();
        assert_eq!(
            cells(&place(&tiles, &[]).unwrap()),
            (0..24).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_25th_icon_overflows() {
        let tiles: Vec<Tile> = (0..25).map(icon).collect();
        assert_eq!(
            place(&tiles, &[]),
            Err(PlaceError::Unplaceable { tile: 24 })
        );
    }

    #[test]
    fn pins_are_placed_before_the_other_tiles() {
        let tiles = [icon(1), icon(2), icon(3)];
        let got = place(&tiles, &[(2, 0)]).unwrap();
        assert_eq!(cells(&got), vec![1, 0, 2]);
    }

    #[test]
    fn a_pin_leaves_a_gap() {
        let tiles = [icon(1), icon(2)];
        let got = place(&tiles, &[(2, 5)]).unwrap();
        assert_eq!(cells(&got), vec![0, 5]);
    }

    #[test]
    fn medium_widget_skips_to_a_row_with_room() {
        let tiles = [icon(1), wid(Medium, 2), icon(3)];
        let got = place(&tiles, &[]).unwrap();
        // The widget needs a whole free row pair, so it starts at row 1. The next icon fills
        // the gap that is left in row 0 (first fit).
        assert_eq!(cells(&got), vec![0, 4, 1]);
    }

    #[test]
    fn mixed_widgets_and_pins() {
        let tiles = [wid(Large, 10), wid(Small, 11), icon(1), icon(2)];
        // Large: cells 0..16. The small widget takes 16, 17, 20, 21. Icon 2 is pinned to the
        // last cell, and icon 1 takes the first free cell.
        let got = place(&tiles, &[(2, 23)]).unwrap();
        assert_eq!(cells(&got), vec![0, 16, 18, 23]);
        // A second small widget still fits, a third has no free 2x2 block left.
        let more = [wid(Large, 10), wid(Small, 11), wid(Small, 12)];
        assert_eq!(cells(&place(&more, &[]).unwrap()), vec![0, 16, 18]);
        let most = [
            wid(Large, 10),
            wid(Small, 11),
            wid(Small, 12),
            wid(Small, 13),
        ];
        assert_eq!(place(&most, &[]), Err(PlaceError::Unplaceable { tile: 3 }));
    }

    #[test]
    fn large_widget_and_medium_widget_fill_a_page() {
        let tiles = [wid(Large, 1), wid(Medium, 2)];
        assert_eq!(cells(&place(&tiles, &[]).unwrap()), vec![0, 16]);
    }

    #[test]
    fn two_large_widgets_overflow() {
        let tiles = [wid(Large, 1), wid(Large, 2)];
        assert_eq!(place(&tiles, &[]), Err(PlaceError::Unplaceable { tile: 1 }));
    }

    #[test]
    fn a_page_can_fit_by_cell_count_and_not_in_2d() {
        // 8 + 3 = 11 cells of 24, but the three pins cut every row pair a medium widget needs.
        let tiles = [wid(Medium, 9), icon(1), icon(2), icon(3)];
        let linear: u8 = tiles.iter().filter_map(Tile::cells).sum();
        assert!(linear <= 24);
        assert_eq!(
            place(&tiles, &[(1, 1), (2, 9), (3, 17)]),
            Err(PlaceError::Unplaceable { tile: 0 })
        );
        // Without the middle pin the widget fits again.
        assert_eq!(
            cells(&place(&tiles, &[(1, 1), (3, 17)]).unwrap()),
            vec![4, 1, 0, 17]
        );
    }

    #[test]
    fn small_widgets_can_run_out_of_2x2_blocks() {
        // Six pinned icons in a pattern with no free 2x2 block, 8 cells of widgets after them.
        let tiles: Vec<Tile> = (1..=6).map(icon).chain([wid(Small, 9)]).collect();
        let pins = [(1, 5), (2, 7), (3, 13), (4, 15), (5, 21), (6, 23)];
        let free = 24 - 6;
        assert!(free >= 4);
        assert_eq!(
            place(&tiles, &pins),
            Err(PlaceError::Unplaceable { tile: 6 })
        );
    }

    #[test]
    fn first_fit_backfills_a_hole_before_a_wide_widget() {
        let tiles = [icon(1), icon(2), icon(3), wid(Medium, 4), icon(5)];
        assert_eq!(cells(&place(&tiles, &[]).unwrap()), vec![0, 1, 2, 4, 3]);
    }

    #[test]
    fn bad_pins_are_refused() {
        let tiles = [icon(1), icon(2), wid(Small, 3)];
        assert_eq!(
            place(&tiles, &[(1, 0), (2, 0)]),
            Err(PlaceError::PinOverlap(cell(0)))
        );
        assert_eq!(
            place(&tiles, &[(1, 24)]),
            Err(PlaceError::PinOutOfGrid(cell(24)))
        );
        assert_eq!(
            place(&tiles, &[(7, 0)]),
            Err(PlaceError::PinNotOnPage(id(7)))
        );
        assert_eq!(
            place(&tiles, &[(1, 0), (1, 1)]),
            Err(PlaceError::PinDuplicate(id(1)))
        );
        // A pinned widget uses its whole footprint: a 2x2 at cell 2 covers 2, 3, 6, 7.
        assert_eq!(
            place(&tiles, &[(3, 2), (1, 7)]),
            Err(PlaceError::PinOverlap(cell(7)))
        );
        assert_eq!(
            place(&tiles, &[(3, 3)]),
            Err(PlaceError::PinOutOfGrid(cell(3)))
        );
    }

    #[test]
    fn unsized_tiles_are_refused() {
        use crate::testkit::opaque;
        let tiles = [icon(1), Tile::Opaque(opaque(2, None))];
        assert_eq!(
            place(&tiles, &[]),
            Err(PlaceError::UnknownFootprint { tile: 1 })
        );
        let sized = [Tile::Opaque(opaque(2, Some(Shape::W4x2)))];
        assert_eq!(cells(&place(&sized, &[]).unwrap()), vec![0]);
    }

    #[test]
    fn grid_with_no_cells_is_refused() {
        let g = Grid {
            cols: 0,
            ..Grid::default()
        };
        assert_eq!(
            place_page(&g, &[icon(1)], &Pins::default()),
            Err(PlaceError::BadGrid { cols: 0, rows: 6 })
        );
    }

    #[test]
    fn small_grids_place_too() {
        let g = Grid {
            cols: 2,
            rows: 2,
            ..Grid::default()
        };
        let tiles = [icon(1), wid(Small, 2)];
        assert_eq!(
            place_page(&g, &tiles, &Pins::default()),
            Err(PlaceError::Unplaceable { tile: 1 })
        );
        let tiles = [wid(Small, 2), icon(1)];
        assert_eq!(
            place_page(&g, &tiles, &Pins::default()),
            Err(PlaceError::Unplaceable { tile: 1 })
        );
    }
}
