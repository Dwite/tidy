//! The Home Screen model: which app sits in which slot, and the icon a drag is holding.

use crate::layout::{self, SLOTS};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AppId(pub u8);

impl AppId {
    #[must_use]
    pub fn name(self) -> String {
        format!("App {}", self.0)
    }

    #[must_use]
    pub fn key(self) -> String {
        format!("app-{}", self.0)
    }
}

/// An icon held by a drag: lifted from slot `from`, landing in slot `to` if dropped now, and
/// drawn `offset` points away from `from`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lift {
    pub app: AppId,
    pub from: u8,
    pub to: u8,
    pub offset: [f32; 2],
}

#[derive(Clone, Debug)]
pub struct Home {
    grid: Vec<AppId>,
    dock: [AppId; 4],
    lift: Option<Lift>,
}

impl Default for Home {
    fn default() -> Self {
        Home {
            grid: (1..=SLOTS).map(AppId).collect(),
            dock: [
                AppId(SLOTS + 1),
                AppId(SLOTS + 2),
                AppId(SLOTS + 3),
                AppId(SLOTS + 4),
            ],
            lift: None,
        }
    }
}

impl Home {
    #[must_use]
    pub fn grid(&self) -> &[AppId] {
        &self.grid
    }

    #[must_use]
    pub fn dock(&self) -> [AppId; 4] {
        self.dock
    }

    #[must_use]
    pub fn lift(&self) -> Option<Lift> {
        self.lift
    }

    /// The grid as drawn: while an icon is held, it already owns its landing slot and the icons
    /// between have stepped aside.
    #[must_use]
    pub fn arranged(&self) -> Vec<AppId> {
        match self.lift {
            Some(lift) => moved(&self.grid, lift.from, lift.to),
            None => self.grid.clone(),
        }
    }

    pub fn pick_up(&mut self, app: AppId) {
        let Some(from) = (0u8..)
            .zip(&self.grid)
            .find_map(|(slot, a)| (*a == app).then_some(slot))
        else {
            return;
        };
        self.lift = Some(Lift {
            app,
            from,
            to: from,
            offset: [0.0, 0.0],
        });
    }

    pub fn carry(&mut self, offset: [f32; 2]) {
        let count = u8::try_from(self.grid.len()).unwrap_or(SLOTS);
        if let Some(lift) = &mut self.lift {
            let [x, y] = layout::slot_origin(lift.from);
            lift.offset = offset;
            lift.to = layout::nearest_slot([x + offset[0], y + offset[1]], count);
        }
    }

    pub fn put_down(&mut self) {
        if self.lift.is_some() {
            self.grid = self.arranged();
            self.lift = None;
        }
    }

    pub fn put_back(&mut self) {
        self.lift = None;
    }
}

fn moved(order: &[AppId], from: u8, to: u8) -> Vec<AppId> {
    let mut order = order.to_vec();
    let app = order.remove(usize::from(from));
    order.insert(usize::from(to), app);
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(order: &[AppId]) -> Vec<u8> {
        order.iter().map(|a| a.0).collect()
    }

    #[test]
    fn dragging_app_1_onto_slot_6_shifts_apps_2_to_6_back_one_slot() {
        let mut home = Home::default();
        home.pick_up(AppId(1));
        let [x0, y0] = layout::slot_origin(0);
        let [x5, y5] = layout::slot_origin(5);
        home.carry([x5 - x0, y5 - y0]);
        assert_eq!(home.lift().map(|l| l.to), Some(5));
        assert_eq!(names(&home.arranged()[..7]), [2, 3, 4, 5, 6, 1, 7]);
        assert_eq!(
            names(&home.grid()[..2]),
            [1, 2],
            "the grid only changes on drop"
        );
        home.put_down();
        assert_eq!(names(&home.grid()[..7]), [2, 3, 4, 5, 6, 1, 7]);
        assert_eq!(home.lift(), None);
    }

    #[test]
    fn a_cancelled_drag_leaves_the_grid_alone() {
        let mut home = Home::default();
        home.pick_up(AppId(3));
        home.carry([200.0, 300.0]);
        home.put_back();
        assert_eq!(home.grid(), Home::default().grid());
    }

    #[test]
    fn dragging_past_the_last_slot_lands_in_the_last_slot() {
        let mut home = Home::default();
        home.pick_up(AppId(1));
        home.carry([5000.0, 5000.0]);
        home.put_down();
        assert_eq!(home.grid().last(), Some(&AppId(1)));
    }
}
