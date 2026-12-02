//! Grid-unit geometry and hit-testing (O§10).
//!
//! Coordinates are grid units, not pixels: `x` runs over `[0, cols]` and `y` over `[0, rows]` on a
//! page, `x` over `[0, dock_slots]` on the dock. Cell `(c, r)` is the square `[c, c+1) x [r, r+1)`,
//! so a stroke keeps its meaning at any window size.
//!
//! Border rules, in one place:
//!
//! - A point on a border between two cells is in the cell to its right and below. The outer
//!   border of the surface belongs to the last column and the last row, so `x == cols` hits the
//!   last column. A point outside `[0, cols] x [0, rows]` hits nothing (`Hit::Outside`).
//! - A widget owns every cell of its footprint.
//! - An item is *enclosed* by a closed stroke when the centre of its rectangle is inside the
//!   polygon (even-odd rule). A centre on the outline counts as inside. A closed stroke of fewer
//!   than three points encloses nothing: a loop is never read as a line.
//! - An item is *crossed* by an open stroke when the stroke passes within half a cell of the
//!   item's core, which is its rectangle shrunk by half a cell on each side (a single point for a
//!   1x1 icon). For an icon that is "within 0.5 of its centre", as O§10 says; for a widget it is
//!   "over the widget, with rounded corners".
//! - A region covers the items whose rectangle centre is inside it, borders included: the test of
//!   [`GridRect::contains`], on the same numbers.
//! - A folder page has the columns and rows the phone's metrics give. Only a grid without metrics
//!   (the spec defaults) falls back to the smallest square that holds `folder_page_slots`.
//!
//! Everything here is pure arithmetic on `f64` copies of the `f32` points, so a result does not
//! depend on the order of float operations beyond what the code states.

// Geometry reads best with the usual `x, y, a, b, c, d` of the formulas.
#![allow(clippy::many_single_char_names)]

use crate::id::{Cell, ItemId};
use crate::item::{DockTile, FolderPage, Shape};
use crate::layout::{Grid, Page};
use crate::place::{PlaceError, place_page};

/// Largest coordinate. A page has at most 32 cells, so no grid is wider or taller than this. Every
/// constructor holds a point to it, and the stored form refuses more.
pub const MAX_COORD: f32 = 32.0;

/// Slack of the "within half a cell" test, in squared cells. It makes `0.5` exactly on the limit
/// count, whatever the rounding of the `f32` inputs.
const NEAR_EPS: f64 = 1e-9;

/// A coordinate was not finite, or outside `[0, MAX_COORD]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("grid coordinate must be a number from 0 to {MAX_COORD}")]
pub struct BadCoord;

fn coord(v: f32) -> Result<f32, BadCoord> {
    if v.is_finite() && (0.0..=MAX_COORD).contains(&v) {
        // `-0.0 + 0.0` is `+0.0`: one zero, so equal points print and compare alike.
        Ok(v + 0.0)
    } else {
        Err(BadCoord)
    }
}

/// A point in grid units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridPt {
    x: f32,
    y: f32,
}

impl GridPt {
    /// A point. Both numbers must be finite and in `[0, MAX_COORD]`.
    pub fn new(x: f32, y: f32) -> Result<Self, BadCoord> {
        Ok(Self {
            x: coord(x)?,
            y: coord(y)?,
        })
    }

    /// A point pulled into `[0, cols] x [0, rows]`, and into `[0, MAX_COORD]`: a stroke that
    /// leaves the page ends on its edge. A number that is not finite becomes `0`.
    pub fn clamped(x: f32, y: f32, cols: u8, rows: u8) -> Self {
        let fix = |v: f32, max: u8| {
            if v.is_finite() {
                v.clamp(0.0, f32::from(max).min(MAX_COORD)) + 0.0
            } else {
                0.0
            }
        };
        Self {
            x: fix(x, cols),
            y: fix(y, rows),
        }
    }

    pub fn x(self) -> f32 {
        self.x
    }

    pub fn y(self) -> f32 {
        self.y
    }

    fn xy(self) -> (f64, f64) {
        (f64::from(self.x), f64::from(self.y))
    }
}

/// A rectangle in grid units: top-left corner, width, height. Width and height may be `0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl GridRect {
    /// A rectangle. The corner and the far corner must be inside `[0, MAX_COORD]`, and the size
    /// not negative.
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Result<Self, BadCoord> {
        let (x, y, w, h) = (coord(x)?, coord(y)?, coord(w)?, coord(h)?);
        coord(x + w)?;
        coord(y + h)?;
        Ok(Self { x, y, w, h })
    }

    /// The rectangle with these two opposite corners, in either order: a drag.
    pub fn from_corners(a: GridPt, b: GridPt) -> Self {
        let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
        let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
        Self {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        }
    }

    /// The smallest rectangle that holds every point. `None` for no points.
    pub fn bounds(points: &[GridPt]) -> Option<Self> {
        let first = points.first()?;
        let (mut x0, mut x1, mut y0, mut y1) = (first.x, first.x, first.y, first.y);
        for p in points {
            x0 = x0.min(p.x);
            x1 = x1.max(p.x);
            y0 = y0.min(p.y);
            y1 = y1.max(p.y);
        }
        Some(Self {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        })
    }

    pub fn x(self) -> f32 {
        self.x
    }

    pub fn y(self) -> f32 {
        self.y
    }

    pub fn w(self) -> f32 {
        self.w
    }

    pub fn h(self) -> f32 {
        self.h
    }

    /// Whether the point is inside, the borders included. The far edges are `x + w` and `y + h`
    /// in `f64`: the same rule as a region's cover.
    pub fn contains(self, p: GridPt) -> bool {
        self.bounds_f64().contains(p.xy())
    }

    fn bounds_f64(self) -> Rect {
        let (x, y, w, h) = (
            f64::from(self.x),
            f64::from(self.y),
            f64::from(self.w),
            f64::from(self.h),
        );
        Rect {
            x0: x,
            y0: y,
            x1: x + w,
            y1: y + h,
        }
    }
}

/// Why a surface has no geometry.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GeometryError {
    /// The page is shown but not editable ([`PageLock`](crate::PageLock)): decode could not size
    /// its tiles, so their rectangles are not known.
    #[error("the page is locked, its tiles have no known rectangles")]
    Locked,
    /// The page does not place on its grid. [`Layout::new`](crate::Layout::new) refuses such a
    /// page, so this is a page built by hand.
    #[error("the page does not place on its grid: {0}")]
    Unplaceable(PlaceError),
    /// The grid has no cells, or more than 32.
    #[error("the grid has no usable cells")]
    BadGrid,
    /// The surface is not in the layout: the page, the folder or the folder's page is gone.
    #[error("the surface is not in the layout")]
    Missing,
}

/// One item and the cells it owns.
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    item: ItemId,
    anchor: Cell,
    shape: Shape,
    rect: GridRect,
}

impl Slot {
    pub fn item(&self) -> &ItemId {
        &self.item
    }

    /// The top-left cell of the footprint.
    pub fn anchor(&self) -> Cell {
        self.anchor
    }

    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// The footprint in grid units.
    pub fn rect(&self) -> GridRect {
        self.rect
    }
}

/// What lies under a point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hit {
    /// An item owns the cell under the point.
    Item(ItemId),
    /// The cell under the point is free.
    Empty(Cell),
    /// The point is outside the surface, or not a number.
    Outside,
}

/// The cells of one surface (a page, the dock, a folder page) and what sits on them.
#[derive(Clone, Debug, PartialEq)]
pub struct Geometry {
    cols: u8,
    rows: u8,
    slots: Vec<Slot>,
    /// `owner[cell]` is the index in `slots` of the item that owns the cell.
    owner: Vec<Option<usize>>,
}

/// An axis-aligned rectangle in `f64`, corners `(x0, y0)` and `(x1, y1)`.
#[derive(Clone, Copy)]
struct Rect {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Rect {
    /// Borders included.
    fn contains(self, (x, y): (f64, f64)) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
}

impl Geometry {
    fn build(cols: u8, rows: u8, slots: Vec<Slot>) -> Result<Self, GeometryError> {
        let cells = usize::from(cols) * usize::from(rows);
        if cells == 0 || cells > 32 {
            return Err(GeometryError::BadGrid);
        }
        let mut owner = vec![None; cells];
        for (i, s) in slots.iter().enumerate() {
            let (w, h) = s.shape.size();
            let (c0, r0) = (s.anchor.get() % cols, s.anchor.get() / cols);
            for r in r0..(r0 + h).min(rows) {
                for c in c0..(c0 + w).min(cols) {
                    owner[usize::from(r) * usize::from(cols) + usize::from(c)] = Some(i);
                }
            }
        }
        Ok(Self {
            cols,
            rows,
            slots,
            owner,
        })
    }

    fn slot(cols: u8, item: ItemId, anchor: Cell, shape: Shape) -> Slot {
        let (w, h) = shape.size();
        let (c, r) = (anchor.get() % cols, anchor.get() / cols);
        Slot {
            item,
            anchor,
            shape,
            // Whole numbers up to 32 are exact in `f32`, and a footprint fits the grid.
            rect: GridRect {
                x: f32::from(c),
                y: f32::from(r),
                w: f32::from(w),
                h: f32::from(h),
            },
        }
    }

    /// The geometry of a Home Screen page: every tile where [`place_page`] puts it.
    pub fn of_page(grid: &Grid, page: &Page) -> Result<Self, GeometryError> {
        if page.lock().is_some() {
            return Err(GeometryError::Locked);
        }
        let cells = place_page(grid, page.tiles(), page.pins()).map_err(|e| match e {
            PlaceError::UnknownFootprint { .. } => GeometryError::Locked,
            PlaceError::BadGrid { .. } => GeometryError::BadGrid,
            other => GeometryError::Unplaceable(other),
        })?;
        let slots = page
            .tiles()
            .iter()
            .zip(cells)
            .filter_map(|(t, cell)| {
                t.shape()
                    .map(|shape| Self::slot(grid.cols.max(1), t.id(), cell, shape))
            })
            .collect();
        Self::build(grid.cols, grid.rows, slots)
    }

    /// The geometry of the dock: one row, and tile `i` in slot `i`.
    pub fn of_dock(grid: &Grid, dock: &[DockTile]) -> Result<Self, GeometryError> {
        let cols = grid.dock_slots;
        let slots = dock
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                let cell = u8::try_from(i).ok().and_then(Cell::new)?;
                (i < usize::from(cols)).then(|| Self::slot(cols.max(1), t.id(), cell, Shape::S1x1))
            })
            .collect();
        Self::build(cols, 1, slots)
    }

    /// The geometry of one folder page, icon `i` in cell `i`, on the folder grid of
    /// [`folder_dims`].
    pub fn of_folder_page(grid: &Grid, page: &FolderPage) -> Result<Self, GeometryError> {
        let (cols, rows) = folder_dims(grid).ok_or(GeometryError::BadGrid)?;
        let out = page
            .icons()
            .enumerate()
            .filter_map(|(i, icon)| {
                let cell = u8::try_from(i).ok().and_then(Cell::new)?;
                Some(Self::slot(cols, icon.id().clone(), cell, Shape::S1x1))
            })
            .collect();
        Self::build(cols, rows, out)
    }

    pub fn cols(&self) -> u8 {
        self.cols
    }

    pub fn rows(&self) -> u8 {
        self.rows
    }

    /// The items, in the order of the tile list.
    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    /// The slot of `item`.
    pub fn slot_of(&self, item: &ItemId) -> Option<&Slot> {
        self.slots.iter().find(|s| s.item == *item)
    }

    /// The cell under `p`, by the border rules in the module docs. `None` outside the surface.
    pub fn cell_at(&self, p: GridPt) -> Option<Cell> {
        let (x, y) = (p.x, p.y);
        let (cols, rows) = (f32::from(self.cols), f32::from(self.rows));
        if !(x.is_finite() && y.is_finite()) || x < 0.0 || y < 0.0 || x > cols || y > rows {
            return None;
        }
        // `p` is in range, so the truncation is a floor and fits a `u8`. The outer border
        // belongs to the last column and row.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (c, r) = (
            (x.floor() as u8).min(self.cols - 1),
            (y.floor() as u8).min(self.rows - 1),
        );
        Cell::new(r * self.cols + c)
    }

    /// What lies under `p`: the item that owns the cell, or the free cell, or nothing.
    pub fn hit(&self, p: GridPt) -> Hit {
        let Some(cell) = self.cell_at(p) else {
            return Hit::Outside;
        };
        match self.owner[usize::from(cell.get())] {
            Some(i) => Hit::Item(self.slots[i].item.clone()),
            None => Hit::Empty(cell),
        }
    }

    /// The items of a rectangle: those whose rectangle centre is inside it, borders included, in
    /// tile order.
    pub fn in_rect(&self, rect: GridRect) -> Vec<ItemId> {
        let r = rect.bounds_f64();
        self.slots
            .iter()
            .filter(|s| r.contains(centre(s.rect.bounds_f64())))
            .map(|s| s.item.clone())
            .collect()
    }

    /// The items a stroke covers, in tile order: those it encloses when it is closed, those it
    /// crosses when it is open. A closed stroke of fewer than three points encloses nothing. See
    /// the module docs for both rules.
    pub fn covered_by(&self, points: &[GridPt], closed: bool) -> Vec<ItemId> {
        if points.is_empty() || (closed && points.len() < 3) {
            return Vec::new();
        }
        let line: Vec<(f64, f64)> = points.iter().map(|p| p.xy()).collect();
        let enclose = closed;
        self.slots
            .iter()
            .filter(|s| {
                let rect = s.rect.bounds_f64();
                if enclose {
                    point_in_polygon(centre(rect), &line)
                } else {
                    near_core(rect, &line)
                }
            })
            .map(|s| s.item.clone())
            .collect()
    }

    /// The items a closed stroke encloses, whatever its length. For a polygon of fewer than three
    /// points that is nothing.
    pub fn enclosed_by(&self, points: &[GridPt]) -> Vec<ItemId> {
        self.covered_by(points, true)
    }

    /// Whether `p` is on the surface: in `[0, cols] x [0, rows]`.
    pub fn holds(&self, p: GridPt) -> bool {
        self.cell_at(p).is_some()
    }

    /// The items an open stroke crosses, in tile order.
    pub fn crossed_by(&self, points: &[GridPt]) -> Vec<ItemId> {
        self.covered_by(points, false)
    }
}

/// The columns and rows of a folder page: the phone's `homeScreenIconFolderColumns` and
/// `homeScreenIconFolderRows` when the grid came from its metrics, else the smallest square that
/// holds `folder_page_slots` (`[inf]`, OQ10: 9 slots make 3 x 3). `None` when the slots do not fit
/// 32 cells.
pub fn folder_dims(grid: &Grid) -> Option<(u8, u8)> {
    if let Some(dims) = crate::metrics::folder_dims(grid) {
        return Some(dims);
    }
    let slots = u16::from(grid.folder_page_slots);
    let mut cols = 1u8;
    while u16::from(cols) * u16::from(cols) < slots {
        cols += 1;
    }
    let rows = u8::try_from(slots.div_ceil(u16::from(cols))).ok()?;
    (usize::from(cols) * usize::from(rows) <= 32).then_some((cols, rows))
}

fn centre(r: Rect) -> (f64, f64) {
    (f64::midpoint(r.x0, r.x1), f64::midpoint(r.y0, r.y1))
}

/// Even-odd point in polygon. The polygon closes from its last point to its first. A point on the
/// outline is inside.
fn point_in_polygon(p: (f64, f64), poly: &[(f64, f64)]) -> bool {
    let n = poly.len();
    let mut inside = false;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if on_segment(p, a, b) {
            return true;
        }
        // The edge crosses the horizontal line through `p`, half-open so a vertex counts once.
        if (a.1 > p.1) != (b.1 > p.1) {
            let x = a.0 + (p.1 - a.1) * (b.0 - a.0) / (b.1 - a.1);
            if p.0 < x {
                inside = !inside;
            }
        }
    }
    inside
}

fn cross(o: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
}

fn on_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> bool {
    cross(a, b, p) == 0.0
        && p.0 >= a.0.min(b.0)
        && p.0 <= a.0.max(b.0)
        && p.1 >= a.1.min(b.1)
        && p.1 <= a.1.max(b.1)
}

fn dist2(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (a.0 - b.0, a.1 - b.1);
    dx * dx + dy * dy
}

/// Squared distance from `p` to the segment `a b`.
fn point_segment2(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    if len2 == 0.0 {
        return dist2(p, a);
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
    dist2(p, (a.0 + t * dx, a.1 + t * dy))
}

/// Whether the closed segments `a b` and `c d` share a point.
fn segments_meet(a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64)) -> bool {
    let (d1, d2) = (cross(a, b, c), cross(a, b, d));
    let (d3, d4) = (cross(c, d, a), cross(c, d, b));
    if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0))
        && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
    {
        return true;
    }
    on_segment(c, a, b) || on_segment(d, a, b) || on_segment(a, c, d) || on_segment(b, c, d)
}

/// Squared distance between the closed segments `a b` and `c d`.
fn segment_segment2(a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64)) -> f64 {
    if segments_meet(a, b, c, d) {
        return 0.0;
    }
    point_segment2(a, c, d)
        .min(point_segment2(b, c, d))
        .min(point_segment2(c, a, b))
        .min(point_segment2(d, a, b))
}

/// Squared distance from `p` to the rectangle, `0` inside it.
fn point_rect2(p: (f64, f64), r: Rect) -> f64 {
    let dx = (r.x0 - p.0).max(0.0).max(p.0 - r.x1);
    let dy = (r.y0 - p.1).max(0.0).max(p.1 - r.y1);
    dx * dx + dy * dy
}

/// Whether the polyline passes within half a cell of the rectangle's core.
fn near_core(rect: Rect, line: &[(f64, f64)]) -> bool {
    let core = Rect {
        x0: rect.x0 + 0.5,
        y0: rect.y0 + 0.5,
        x1: (rect.x1 - 0.5).max(rect.x0 + 0.5),
        y1: (rect.y1 - 0.5).max(rect.y0 + 0.5),
    };
    let limit = 0.25 + NEAR_EPS;
    if line.iter().any(|p| point_rect2(*p, core) <= limit) {
        return true;
    }
    let corners = [
        (core.x0, core.y0),
        (core.x1, core.y0),
        (core.x1, core.y1),
        (core.x0, core.y1),
    ];
    line.windows(2).any(|seg| {
        (0..4).any(|i| segment_segment2(seg[0], seg[1], corners[i], corners[(i + 1) % 4]) <= limit)
    })
}
