//! Home Screen geometry in points, on a 393 × 852 pt screen (iPhone 15 and 16).

pub const COLS: u8 = 4;
pub const ROWS: u8 = 6;
pub const SLOTS: u8 = COLS * ROWS;

pub const SCREEN: [f32; 2] = [393.0, 852.0];
pub const SCREEN_RADIUS: f32 = 55.0;
pub const BEZEL: f32 = 12.0;
pub const PHONE: [f32; 2] = [SCREEN[0] + 2.0 * BEZEL, SCREEN[1] + 2.0 * BEZEL];
pub const PHONE_RADIUS: f32 = SCREEN_RADIUS + BEZEL;
pub const WINDOW: (f32, f32) = (PHONE[0] + 64.0, PHONE[1] + 64.0);

pub const ICON: f32 = 62.0;
pub const ICON_RADIUS: f32 = ICON * 0.225;
pub const LABEL_GAP: f32 = 6.0;
pub const CELL: [f32; 2] = [(SCREEN[0] - 2.0 * GRID_INSET) / COLS as f32, 86.0];
pub const GRID_INSET: f32 = 20.0;
pub const GRID_TOP: f32 = 72.0;
pub const ROW_PITCH: f32 = 98.0;

pub const DOCK: [f32; 2] = [SCREEN[0] - 2.0 * DOCK_INSET, 92.0];
pub const DOCK_INSET: f32 = 12.0;
pub const DOCK_RADIUS: f32 = 34.0;
pub const DOCK_TOP: f32 = SCREEN[1] - DOCK_INSET - DOCK[1];
pub const DOTS_TOP: f32 = DOCK_TOP - 28.0;

/// Top-left of the cell (icon and label) in `slot`, in screen points.
#[must_use]
pub fn slot_origin(slot: u8) -> [f32; 2] {
    let col = f32::from(slot % COLS);
    let row = f32::from(slot / COLS);
    [GRID_INSET + col * CELL[0], GRID_TOP + row * ROW_PITCH]
}

/// The slot among the first `count` whose cell origin is nearest `origin`.
#[must_use]
pub fn nearest_slot(origin: [f32; 2], count: u8) -> u8 {
    let distance = |slot: u8| {
        let [x, y] = slot_origin(slot);
        (x - origin[0]).powi(2) + (y - origin[1]).powi(2)
    };
    (0..count.max(1))
        .min_by(|a, b| distance(*a).total_cmp(&distance(*b)))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_slot_is_its_own_nearest_slot() {
        for slot in 0..SLOTS {
            assert_eq!(nearest_slot(slot_origin(slot), SLOTS), slot);
        }
    }

    #[test]
    fn the_grid_ends_above_the_page_dots() {
        let [_, y] = slot_origin(SLOTS - 1);
        assert!(
            y + CELL[1] < DOTS_TOP,
            "last row bottom {} overlaps dots at {DOTS_TOP}",
            y + CELL[1]
        );
    }
}
