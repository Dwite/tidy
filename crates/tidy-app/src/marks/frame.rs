//! Where a surface is on the screen: the map between screen points and the grid units of a mark
//! (O§10), and the hit-tests that turn a point or a stroke into the icons it names.
//!
//! A [`Frame`] is one surface (a page, the dock, an open folder) at its place on the phone's
//! screen. Marks keep grid units, so a frame is the only place that knows pixels. Cell `(c, r)`
//! is centred on the middle of its tile (the icon and its label), so the point a person sees as
//! "the icon" is inside the cell the core's [`Geometry`] gives that icon.
//!
//! The hit-tests here are pure: a layout and screen points in, items out. They use the core's
//! geometry for every rule about borders, widgets, loops and lines, so the canvas and the model
//! agree on what a mark covers.

use tidy_core::annot::{Geometry, GridPt, GridRect, Hit, Slot, folder_dims};
use tidy_core::{FolderKey, Grid, ItemId, Layout, Shape, Surface};

use crate::geo::{self, Rect};

/// One surface at its place on the screen, in screen points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    surface: Surface,
    /// The screen point of grid `(0, 0)`.
    origin: [f32; 2],
    /// The size of one cell, in screen points.
    cell: [f32; 2],
    cols: u8,
    rows: u8,
    kind: Kind,
}

/// What the frame is drawn on, so an item's art box is found as the phone's view puts it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Page,
    Dock,
    /// An open folder: the panel's rectangle.
    Panel(Rect),
}

/// Half of the label under an icon: the icon art sits this far above the middle of its tile.
const ART_RISE: f32 = (geo::TILE_H - geo::ICON) / 2.0;

impl Frame {
    /// The page with key `surface`'s place: the grid of the phone's pages.
    #[must_use]
    pub fn page(surface: Surface, cols: u8, rows: u8) -> Self {
        let left = (geo::SCREEN_W - f32::from(cols) * geo::PITCH_X) / 2.0;
        Self {
            surface,
            origin: [left, geo::GRID_Y + (geo::TILE_H - geo::PITCH_Y) / 2.0],
            cell: [geo::PITCH_X, geo::PITCH_Y],
            cols,
            rows,
            kind: Kind::Page,
        }
    }

    /// The dock: one row, `slots` wide.
    #[must_use]
    pub fn dock(slots: u8) -> Self {
        Self {
            surface: Surface::Dock,
            origin: [geo::DOCK_X + geo::DOCK_PAD, geo::DOCK_Y],
            cell: [geo::dock_pitch(slots), geo::DOCK_H],
            cols: slots,
            rows: 1,
            kind: Kind::Dock,
        }
    }

    /// The first page of the open folder `folder`, in `panel`, on `grid`: the core's folder page
    /// ([`folder_dims`]), whose columns are the ones the panel draws ([`geo::folder_cols`]).
    /// `None` when the grid's folder page has no shape the core knows.
    #[must_use]
    pub fn panel(folder: FolderKey, panel: Rect, grid: &Grid) -> Option<Self> {
        let (cols, rows) = folder_dims(grid)?;
        let first = geo::panel_tile_rect(panel, 0, cols);
        Some(Self {
            surface: Surface::folder(folder),
            origin: [first.x, first.y + (geo::TILE_H - geo::PANEL_ROW) / 2.0],
            cell: [geo::PITCH_X, geo::PANEL_ROW],
            cols,
            rows,
            kind: Kind::Panel(panel),
        })
    }

    #[must_use]
    pub fn surface(&self) -> Surface {
        self.surface
    }

    /// The columns of the surface.
    #[must_use]
    pub fn cols(&self) -> u8 {
        self.cols
    }

    /// The rows of the surface.
    #[must_use]
    pub fn rows(&self) -> u8 {
        self.rows
    }

    /// The size of one cell, in screen points.
    #[must_use]
    pub fn cell(&self) -> [f32; 2] {
        self.cell
    }

    /// The surface's area on the screen.
    #[must_use]
    pub fn area(&self) -> Rect {
        Rect::new(
            self.origin[0],
            self.origin[1],
            f32::from(self.cols) * self.cell[0],
            f32::from(self.rows) * self.cell[1],
        )
    }

    /// The grid point under a screen point, pulled onto the surface: a stroke that leaves it ends
    /// on its edge.
    #[must_use]
    pub fn to_grid(&self, [x, y]: [f32; 2]) -> GridPt {
        GridPt::clamped(
            (x - self.origin[0]) / self.cell[0],
            (y - self.origin[1]) / self.cell[1],
            self.cols,
            self.rows,
        )
    }

    /// The grid point under a screen point, when it is on the surface's grid: `None` over a
    /// page's margin, the dock's padding or a panel's edge. A click hit-tests this point, never a
    /// clamped one, so a press beside the grid names no icon.
    #[must_use]
    pub fn to_grid_within(&self, [x, y]: [f32; 2]) -> Option<GridPt> {
        let gx = (x - self.origin[0]) / self.cell[0];
        let gy = (y - self.origin[1]) / self.cell[1];
        let inside = (0.0..=f32::from(self.cols)).contains(&gx)
            && (0.0..=f32::from(self.rows)).contains(&gy);
        inside.then(|| GridPt::new(gx, gy).ok()).flatten()
    }

    /// The screen point of a grid point.
    #[must_use]
    pub fn to_screen(&self, p: GridPt) -> [f32; 2] {
        [
            self.origin[0] + p.x() * self.cell[0],
            self.origin[1] + p.y() * self.cell[1],
        ]
    }

    /// The screen rectangle of a grid rectangle.
    #[must_use]
    pub fn rect_to_screen(&self, r: GridRect) -> Rect {
        let [x, y] = self.to_screen(GridPt::clamped(r.x(), r.y(), self.cols, self.rows));
        Rect::new(x, y, r.w() * self.cell[0], r.h() * self.cell[1])
    }

    /// The screen box of the item in `slot`: the icon art of one cell, or the widget's body, as
    /// the phone view draws them.
    #[must_use]
    pub fn item_rect(&self, slot: &Slot) -> Rect {
        let cell = slot.anchor().get();
        match self.kind {
            Kind::Page => {
                let tile = geo::tile_rect(cell, self.cols);
                if slot.shape() == Shape::S1x1 {
                    geo::icon_rect(tile)
                } else {
                    geo::widget_rect(cell, self.cols, slot.shape())
                }
            }
            Kind::Dock => geo::icon_rect(geo::dock_tile_rect(usize::from(cell), self.cols)),
            Kind::Panel(panel) => {
                geo::icon_rect(geo::panel_tile_rect(panel, usize::from(cell), self.cols))
            }
        }
    }

    /// The screen point just above an icon's art, where a mark's badge sits: kept for the middle
    /// of the cell's tile when the item is wider than one cell.
    #[must_use]
    pub fn art_rise(&self) -> f32 {
        match self.kind {
            Kind::Dock => 0.0,
            Kind::Page | Kind::Panel(_) => ART_RISE,
        }
    }

    /// Whether a screen point is over this surface.
    #[must_use]
    pub fn holds(&self, p: [f32; 2]) -> bool {
        match self.kind {
            Kind::Panel(panel) => panel.contains(p),
            Kind::Dock => geo::dock_rect().contains(p),
            Kind::Page => {
                let a = self.area();
                // A page reaches from the grid's top down to the page dots.
                Rect::new(0.0, a.y, geo::SCREEN_W, geo::DOTS_Y - a.y).contains(p)
            }
        }
    }
}

/// What the screen shows to mark: the surfaces under the pointer, the open folder's panel first,
/// else the dock, else the page.
///
/// With a folder open only its panel takes marks: the page and the dock are dimmed behind it,
/// as they are for a drag.
#[must_use]
pub fn frame_at(
    layout: &Layout,
    page: usize,
    open_folder: Option<(FolderKey, Rect)>,
    point: [f32; 2],
) -> Option<Frame> {
    if let Some((key, panel)) = open_folder {
        let frame = Frame::panel(key, panel, layout.grid())?;
        return frame.holds(point).then_some(frame);
    }
    let grid = layout.grid();
    let dock = Frame::dock(grid.dock_slots);
    if dock.holds(point) {
        return Some(dock);
    }
    let key = layout.pages().get(page)?.key();
    let frame = Frame::page(Surface::Page(key), grid.cols, grid.rows);
    frame.holds(point).then_some(frame)
}

/// The frame of `surface` as the screen shows it now, or `None` when the screen shows another
/// surface (another page, or a folder that is closed).
#[must_use]
pub fn frame_of(
    layout: &Layout,
    page: usize,
    open_folder: Option<(FolderKey, Rect)>,
    surface: Surface,
) -> Option<Frame> {
    let grid = layout.grid();
    match (surface, open_folder) {
        (Surface::Dock, None) => Some(Frame::dock(grid.dock_slots)),
        (Surface::Page(key), None) => (layout.pages().get(page)?.key() == key)
            .then(|| Frame::page(surface, grid.cols, grid.rows)),
        (Surface::Folder { folder, page: 0 }, Some((open, panel))) if folder == open => {
            Frame::panel(folder, panel, grid)
        }
        _ => None,
    }
}

fn geometry(layout: &Layout, frame: &Frame) -> Option<Geometry> {
    Geometry::of_surface(layout, frame.surface()).ok()
}

/// The item under a screen point: a click's target. `None` over a free cell or off the grid (a
/// page's margin, the dock's padding): the point is never pulled onto the grid, as a drag's ends
/// are.
#[must_use]
pub fn item_at(layout: &Layout, frame: &Frame, point: [f32; 2]) -> Option<ItemId> {
    if !frame.holds(point) {
        return None;
    }
    match geometry(layout, frame)?.hit(frame.to_grid_within(point)?) {
        Hit::Item(id) => Some(id),
        Hit::Empty(_) | Hit::Outside => None,
    }
}

/// The items a dragged rectangle covers: those whose middle is inside it, as a region mark
/// covers them.
#[must_use]
pub fn items_in(layout: &Layout, frame: &Frame, from: [f32; 2], to: [f32; 2]) -> Vec<ItemId> {
    let rect = GridRect::from_corners(frame.to_grid(from), frame.to_grid(to));
    geometry(layout, frame).map_or_else(Vec::new, |g| g.in_rect(rect))
}

/// The items a stroke covers: those inside a closed loop, those a line passes over.
#[must_use]
pub fn items_under(
    layout: &Layout,
    frame: &Frame,
    stroke: &[[f32; 2]],
    closed: bool,
) -> Vec<ItemId> {
    let points: Vec<GridPt> = stroke.iter().map(|p| frame.to_grid(*p)).collect();
    geometry(layout, frame).map_or_else(Vec::new, |g| g.covered_by(&points, closed))
}
