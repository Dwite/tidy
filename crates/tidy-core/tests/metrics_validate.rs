//! A grid parsed from the phone's metrics feeds `validate` as a device grid: no
//! `GridFromDefaults` warning, and every grid check runs against the phone's numbers, not the
//! defaults. The phone is `tidy-sim`; all ids are fake.

#[path = "common/sim_kit.rs"]
mod sim_kit;

use sim_kit::{inventory, metrics_grid, plan_on, read, send, uuids};
use tidy_core::{
    Container, DisplayId, Grid, GridSource, ItemId, Place, Violation, Warning, WireFlags,
    build_payload,
};
use tidy_sim::fixture::packed_page;
use tidy_sim::{App, Icon, Quirks, SbState, SimDevice};

fn phone(grid: tidy_sim::Grid) -> SimDevice {
    let mut state = SbState::empty();
    state.grid = grid;
    for id in ["x.a", "x.b", "x.c", "x.d"] {
        state.install(App::user(id, "Fake"));
    }
    state.dock = vec![Icon::app("x.a"), Icon::app("x.b"), Icon::app("x.c")];
    let page = packed_page(&mut state, vec![Icon::app("x.d")]);
    state.pages = vec![page];
    SimDevice::new(state, Quirks::ios27_2())
}

#[test]
fn a_metrics_grid_validates_without_the_defaults_warning_and_lands() {
    let mut dev = phone(tidy_sim::Grid::default());
    let src = read(&mut dev);
    let inv = inventory(&dev);
    let grid = metrics_grid(&dev);
    assert!(matches!(grid.source, GridSource::Metrics(_)));
    let from = |g: &Grid| {
        plan_on(&src, &inv, src.layout(), WireFlags::default(), g)
            .unwrap()
            .warnings()
            .iter()
            .any(|w| matches!(w, Warning::GridFromDefaults))
    };
    assert!(!from(&grid));
    assert!(from(&Grid::default()));
    let v = plan_on(&src, &inv, src.layout(), WireFlags::default(), &grid).unwrap();
    assert_eq!(v.grid(), &grid);
    let built = build_payload(&v, &inv, &mut uuids()).unwrap();
    send(&mut dev, &built);
    assert_eq!(
        tidy_core::canon(read(&mut dev).layout()),
        tidy_core::canon(src.layout())
    );
}

/// The phone's dock holds 3. The session decoded with the defaults (4), so an edit put a fourth
/// app in the dock. The defaults pass it; the phone's own grid refuses it.
#[test]
fn validate_checks_the_phones_grid_not_the_defaults() {
    let mut dev = phone(tidy_sim::Grid::new(4, 6, 3, 3, 3).unwrap());
    let src = read(&mut dev);
    let inv = inventory(&dev);
    let d = ItemId::Display(DisplayId::parse("x.d").unwrap());
    let target = src
        .layout()
        .move_item(
            &d,
            Place {
                container: Container::Dock,
                index: 3,
            },
        )
        .unwrap();
    let grid = metrics_grid(&dev);
    assert_eq!(grid.dock_slots, 3);
    assert!(plan_on(&src, &inv, &target, WireFlags::default(), &Grid::default()).is_ok());
    let refused = plan_on(&src, &inv, &target, WireFlags::default(), &grid).unwrap_err();
    assert!(
        refused
            .violations()
            .contains(&Violation::DockFull { found: 4, max: 3 }),
        "{refused:?}"
    );
}
