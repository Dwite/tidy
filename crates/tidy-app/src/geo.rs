//! Home Screen geometry. Real iPhone proportions on a 393 × 852 pt screen (iPhone 15 and 16),
//! drawn at [`S`] of their size so the phone fits a laptop display.
//!
//! Everything is in *screen points*: the origin is the top-left of the phone's screen, and the
//! unit is the scaled point. A page offset is added by the caller. The drag code does its hit
//! tests here, never against the element tree, so a drag costs arithmetic and no layout.

use tidy_core::Shape;

/// How much of the real phone is drawn.
pub const S: f32 = 0.8;

const fn p(points: f32) -> f32 {
    points * S
}

pub const SCREEN_W: f32 = p(393.0);
pub const SCREEN_H: f32 = p(852.0);
pub const SCREEN_RADIUS: f32 = p(55.0);
pub const BEZEL: f32 = p(11.0);
pub const PHONE_W: f32 = SCREEN_W + 2.0 * BEZEL;
pub const PHONE_H: f32 = SCREEN_H + 2.0 * BEZEL;
pub const PHONE_RADIUS: f32 = SCREEN_RADIUS + BEZEL;

/// The strip at each side of the screen where a resting icon turns the page.
pub const EDGE: f32 = SCREEN_W * 0.07;

pub const COLS: u8 = 4;
pub const ROWS: u8 = 6;

/// The icon art, and its corner radius (Apple's 22.37 % of the side).
pub const ICON: f32 = p(60.0);
pub const ICON_RADIUS: f32 = ICON * 0.2237;
pub const PITCH_X: f32 = p(88.0);
pub const PITCH_Y: f32 = p(104.0);
pub const GRID_Y: f32 = p(78.0);
/// A tile is the icon and its label: the box a drag grabs.
pub const TILE_W: f32 = PITCH_X;
pub const TILE_H: f32 = ICON + p(24.0);
pub const LABEL_GAP: f32 = p(5.0);

pub const DOCK_X: f32 = p(13.0);
pub const DOCK_W: f32 = SCREEN_W - 2.0 * DOCK_X;
pub const DOCK_H: f32 = p(92.0);
pub const DOCK_Y: f32 = SCREEN_H - p(13.0) - DOCK_H;
pub const DOCK_RADIUS: f32 = p(36.0);
pub const DOCK_PAD: f32 = p(14.0);

/// How far a drag may stray from the dock bar and still aim at it.
#[must_use]
pub const fn p_dock_slop() -> f32 {
    p(10.0)
}

/// The page dots above the dock.
pub const DOTS_Y: f32 = DOCK_Y - p(26.0);

/// The page dots: one row inside the screen above the dock, the "+" dot last. They are the
/// page switcher too: a click turns the page, a drop lands on that page.
pub const DOT: f32 = 6.0;
pub const DOT_GAP: f32 = 7.0;
/// The hit area of a dot: as wide as its step, so neighbours never overlap, and taller than it.
pub const DOT_HIT: [f32; 2] = [DOT + DOT_GAP, 22.0];

/// An open folder: a rounded panel over the page, as many icons across as a folder page has
/// columns ([`folder_cols`]).
const PANEL_SIDE: f32 = p(30.0);
pub const PANEL_RADIUS: f32 = p(40.0);
pub const PANEL_TOP: f32 = p(52.0);
const PANEL_PAD: f32 = p(15.0);
pub const PANEL_ROW: f32 = TILE_H + p(14.0);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    #[must_use]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[must_use]
    pub fn contains(self, [px, py]: [f32; 2]) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    #[must_use]
    pub fn center(self) -> [f32; 2] {
        [self.x + self.w / 2.0, self.y + self.h / 2.0]
    }

    /// The same rectangle moved by `dx`.
    #[must_use]
    pub const fn shifted(self, dx: f32) -> Self {
        Self {
            x: self.x + dx,
            ..self
        }
    }

    /// The rectangle shrunk by `by` on every side.
    #[must_use]
    pub fn inset(self, by: f32) -> Self {
        Self {
            x: self.x + by,
            y: self.y + by,
            w: (self.w - 2.0 * by).max(0.0),
            h: (self.h - 2.0 * by).max(0.0),
        }
    }
}

/// The tile box (icon and label) of `cell` on a page of `cols` columns.
#[must_use]
pub fn tile_rect(cell: u8, cols: u8) -> Rect {
    let (col, row) = (cell % cols.max(1), cell / cols.max(1));
    let grid_w = f32::from(cols) * PITCH_X;
    let left = (SCREEN_W - grid_w) / 2.0;
    Rect::new(
        left + f32::from(col) * PITCH_X,
        GRID_Y + f32::from(row) * PITCH_Y,
        TILE_W,
        TILE_H,
    )
}

/// The box a widget of `shape` anchored at `cell` fills: icon-aligned on every side.
#[must_use]
pub fn widget_rect(cell: u8, cols: u8, shape: Shape) -> Rect {
    let (w, h) = shape.size();
    let t = tile_rect(cell, cols);
    let inset = (PITCH_X - ICON) / 2.0;
    Rect::new(
        t.x + inset,
        t.y,
        f32::from(w) * PITCH_X - 2.0 * inset,
        f32::from(h) * PITCH_Y - (PITCH_Y - ICON),
    )
}

/// The icon art inside a tile box.
#[must_use]
pub fn icon_rect(tile: Rect) -> Rect {
    Rect::new(tile.x + (tile.w - ICON) / 2.0, tile.y, ICON, ICON)
}

/// The cell under a point of a page: `None` outside the grid.
#[must_use]
pub fn cell_at([x, y]: [f32; 2], cols: u8, rows: u8) -> Option<u8> {
    let grid_w = f32::from(cols) * PITCH_X;
    let left = (SCREEN_W - grid_w) / 2.0;
    let (cx, cy) = ((x - left) / PITCH_X, (y - GRID_Y) / PITCH_Y);
    if cx < 0.0 || cy < 0.0 || cx >= f32::from(cols) || cy >= f32::from(rows) {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "both are inside the grid, so small and not negative"
    )]
    Some(cy as u8 * cols + cx as u8)
}

#[must_use]
pub const fn dock_rect() -> Rect {
    Rect::new(DOCK_X, DOCK_Y, DOCK_W, DOCK_H)
}

pub fn dock_pitch(slots: u8) -> f32 {
    (DOCK_W - 2.0 * DOCK_PAD) / f32::from(slots.max(1))
}

/// The tile box of dock slot `index` of `slots`.
#[must_use]
pub fn dock_tile_rect(index: usize, slots: u8) -> Rect {
    let pitch = dock_pitch(slots);
    #[expect(
        clippy::cast_precision_loss,
        reason = "a dock holds a handful of slots"
    )]
    let center = DOCK_X + DOCK_PAD + (index as f32 + 0.5) * pitch;
    Rect::new(
        center - TILE_W / 2.0,
        DOCK_Y + (DOCK_H - ICON) / 2.0,
        TILE_W,
        ICON,
    )
}

/// The dock slot under `x`, `slots` slots wide.
#[must_use]
pub fn dock_slot_at(x: f32, slots: u8) -> usize {
    let raw = (x - DOCK_X - DOCK_PAD) / dock_pitch(slots);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to the slot count first"
    )]
    {
        raw.floor().clamp(0.0, f32::from(slots.max(1)) - 1.0) as usize
    }
}

/// The centre of page dot `index` of `count` (the "+" dot included), in screen points.
#[must_use]
pub fn dot_center(index: usize, count: usize) -> [f32; 2] {
    #[expect(clippy::cast_precision_loss, reason = "at most 16 dots")]
    let (i, n) = (index as f32, count as f32);
    let width = n * DOT + (n - 1.0).max(0.0) * DOT_GAP;
    [
        (SCREEN_W - width) / 2.0 + DOT / 2.0 + i * (DOT + DOT_GAP),
        DOTS_Y + DOT / 2.0,
    ]
}

/// The page dot under a point, of `count` dots. Dots are hit generously: a drag aims at them
/// from far away.
#[must_use]
pub fn dot_at(point: [f32; 2], count: usize) -> Option<usize> {
    (0..count).find(|&i| {
        let [cx, cy] = dot_center(i, count);
        let [w, h] = DOT_HIT;
        Rect::new(cx - w / 2.0, cy - h / 2.0, w, h).contains(point)
    })
}

/// The columns of a folder page on `grid`: the one count the panel draws, aims a drop and
/// hit-tests a mark by. It is the core's ([`folder_dims`](tidy_core::annot::folder_dims)), so
/// the panel and the model agree on which cell an icon is in; 3 when the grid's folder page has
/// no shape the core knows.
#[must_use]
pub fn folder_cols(grid: &tidy_core::Grid) -> u8 {
    tidy_core::annot::folder_dims(grid).map_or(3, |(cols, _)| cols.max(1))
}

/// The width of a folder panel `cols` icons across.
#[must_use]
pub fn panel_w(cols: u8) -> f32 {
    f32::from(cols.max(1)) * PITCH_X + PANEL_SIDE
}

/// The open folder's panel, centred on the screen, `cols` icons across, with room for `icons`
/// icons.
#[must_use]
pub fn panel_rect(icons: usize, cols: u8) -> Rect {
    let rows = icons.div_ceil(usize::from(cols.max(1))).max(1);
    #[expect(clippy::cast_precision_loss, reason = "at most 32 cells")]
    let h = PANEL_TOP + rows as f32 * PANEL_ROW + PANEL_PAD;
    let w = panel_w(cols);
    Rect::new((SCREEN_W - w) / 2.0, (SCREEN_H - h) / 2.0 - p(40.0), w, h)
}

/// The tile box of icon `index` in an open folder's `panel`, `cols` icons across.
#[must_use]
pub fn panel_tile_rect(panel: Rect, index: usize, cols: u8) -> Rect {
    let cols = usize::from(cols.max(1));
    #[expect(clippy::cast_precision_loss, reason = "at most 32 cells")]
    let (col, row) = ((index % cols) as f32, (index / cols) as f32);
    Rect::new(
        panel.x + PANEL_SIDE / 2.0 + col * PITCH_X,
        panel.y + PANEL_TOP + row * PANEL_ROW,
        TILE_W,
        TILE_H,
    )
}

/// The icon slot of an open folder under a point: the insertion index among `icons`.
#[must_use]
pub fn panel_slot_at(panel: Rect, point: [f32; 2], icons: usize, cols: u8) -> usize {
    let local_x = point[0] - panel.x - PANEL_SIDE / 2.0;
    let local_y = point[1] - panel.y - PANEL_TOP;
    let last = f32::from(cols.max(1) - 1);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to the grid first"
    )]
    let (col, row) = (
        (local_x / PITCH_X).floor().clamp(0.0, last) as usize,
        (local_y / PANEL_ROW).floor().max(0.0) as usize,
    );
    (row * usize::from(cols.max(1)) + col).min(icons)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cell_is_its_own_cell_at_its_centre() {
        for cell in 0..COLS * ROWS {
            let t = tile_rect(cell, COLS);
            assert_eq!(cell_at(icon_rect(t).center(), COLS, ROWS), Some(cell));
        }
    }

    #[test]
    fn the_grid_ends_above_the_page_dots() {
        let last = tile_rect(COLS * ROWS - 1, COLS);
        assert!(last.y + last.h < DOTS_Y, "{} vs {DOTS_Y}", last.y + last.h);
    }

    #[test]
    fn points_outside_the_grid_hit_no_cell() {
        assert_eq!(cell_at([-4.0, 100.0], COLS, ROWS), None);
        assert_eq!(cell_at([100.0, DOCK_Y], COLS, ROWS), None);
    }

    #[test]
    fn a_medium_widget_spans_four_columns_edge_to_edge_of_the_icons() {
        let w = widget_rect(0, COLS, Shape::W4x2);
        let first = icon_rect(tile_rect(0, COLS));
        let last = icon_rect(tile_rect(3, COLS));
        assert!((w.x - first.x).abs() < 0.01);
        assert!((w.x + w.w - (last.x + last.w)).abs() < 0.01);
    }

    #[test]
    fn dock_slots_and_dots_find_their_own_centres() {
        for i in 0..4 {
            let c = dock_tile_rect(i, 4).center();
            assert_eq!(dock_slot_at(c[0], 4), i);
        }
        for n in 1..=6 {
            for i in 0..n {
                assert_eq!(dot_at(dot_center(i, n), n), Some(i));
            }
        }
    }

    #[test]
    fn folder_panel_slots_map_back_to_their_tiles() {
        for cols in [2, 3, 4] {
            let panel = panel_rect(5, cols);
            for i in 0..5 {
                let tile = panel_tile_rect(panel, i, cols);
                assert!(panel.contains(tile.center()), "{cols} across, icon {i}");
                assert_eq!(panel_slot_at(panel, tile.center(), 5, cols), i);
            }
        }
    }
}
