use rune::AppSpec;
use tidy_app::layout::{WINDOW, slot_origin};
use tidy_app::{AppId, Home, view};

fn holding_app_1_over_slot_6(home: &mut Home) {
    let ([x0, y0], [x5, y5]) = (slot_origin(0), slot_origin(5));
    home.pick_up(AppId(1));
    home.carry([x5 - x0 + 10.0, y5 - y0 + 8.0]);
}

fn main() {
    rune::run(AppSpec::<Home> {
        scenes: &[("holding", holding_app_1_over_slot_6)],
        ..AppSpec::new("tidy", WINDOW, Home::default, view)
    });
}
