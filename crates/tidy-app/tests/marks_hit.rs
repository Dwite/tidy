//! O§10 hit-tests: a screen point, a dragged rectangle or a stroke, to the icons it names. Each
//! test reads the geometry the phone view draws (`view::world`) and the core's geometry through
//! `marks::frame`, so the two must agree on every icon. Synthetic Demo phone only.

// Tests read best with `a, b, c, x, y` names, and cast pixel counts.
#![allow(
    clippy::many_single_char_names,
    clippy::assert_is_empty,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]

mod common;

use common::Ui;
use tidy_app::geo::{self, Rect};
use tidy_app::marks::frame::{Frame, frame_at, frame_of, item_at, items_in, items_under};
use tidy_app::view::world::{Body, Layer, Slot, world};
use tidy_core::{ItemId, Surface, Tile};

fn page(ui: &mut Ui, i: usize) {
    ui.edit(|s| s.set_page(i));
}

/// Where a person aims at a slot: the art of an icon, the body of a widget.
fn aim(s: &Slot) -> [f32; 2] {
    match s.body {
        Body::Icon { .. } | Body::Folder { .. } => geo::icon_rect(s.rect).center(),
        Body::Widget { .. } | Body::Suggestions => s.rect.center(),
    }
}

fn on_screen(r: Rect) -> bool {
    r.x >= 0.0 && r.x + r.w <= geo::SCREEN_W + 0.5
}

fn frame_for(ui: &Ui, point: [f32; 2]) -> Option<Frame> {
    let t = &ui.rt.state;
    frame_at(t.draft(), t.page(), t.mark_canvas().open, point)
}

/// The tile `i` of the first page, as the demo packs it: cell `i`.
fn cell_center(i: u8) -> [f32; 2] {
    geo::icon_rect(geo::tile_rect(i, geo::COLS)).center()
}

fn ids_at(ui: &Ui, cells: &[u8]) -> Vec<ItemId> {
    let page = &ui.rt.state.draft().pages()[0];
    cells
        .iter()
        .map(|c| page.tiles()[usize::from(*c)].id())
        .collect()
}

#[test]
fn a_point_on_any_icon_hits_that_icon_on_every_page_and_the_dock() {
    let mut ui = Ui::new();
    let mut checked = 0;
    for p in 0..ui.rt.state.page_count() {
        page(&mut ui, p);
        let w = world(&ui.rt.state);
        for s in w.slots.iter().filter(|s| s.layer == Layer::Screen) {
            if !on_screen(s.rect) || matches!(s.body, Body::Suggestions) {
                continue;
            }
            let point = aim(s);
            let frame = frame_for(&ui, point).expect("a surface under the icon");
            assert_eq!(
                item_at(ui.rt.state.draft(), &frame, point),
                Some(s.id.clone()),
                "page {p}, {:?}",
                s.body
            );
            checked += 1;
        }
    }
    assert!(
        checked >= 20,
        "the pages and the dock hold icons: {checked}"
    );
}

#[test]
fn the_label_under_an_icon_and_its_corners_hit_the_same_icon() {
    let ui = Ui::new();
    let w = world(&ui.rt.state);
    let s = w
        .slots
        .iter()
        .find(|s| matches!(s.body, Body::Icon { .. }) && s.rect.y < geo::DOCK_Y)
        .expect("an icon on page 1");
    let t = s.rect;
    for point in [
        [t.x + t.w / 2.0, t.y + t.h - 2.0],
        [t.x + 3.0, t.y + 3.0],
        [t.x + t.w - 3.0, t.y + t.h - 3.0],
    ] {
        let frame = frame_for(&ui, point).expect("a surface");
        assert_eq!(
            item_at(ui.rt.state.draft(), &frame, point),
            Some(s.id.clone()),
            "{point:?}"
        );
    }
}

#[test]
fn a_free_cell_and_points_off_the_surfaces_hit_nothing() {
    let mut ui = Ui::new();
    page(&mut ui, 1);
    // Page 2 holds one widget: a cell beside it is covered by the widget, one below is free.
    let layout = ui.rt.state.draft().clone();
    let free = geo::icon_rect(geo::tile_rect(geo::COLS * 5, geo::COLS)).center();
    let frame = frame_for(&ui, free).expect("the page");
    assert_eq!(item_at(&layout, &frame, free), None, "a free cell");

    for off in [
        [-6.0, 200.0],
        [geo::SCREEN_W + 6.0, 200.0],
        [200.0, 12.0],
        [200.0, geo::DOTS_Y + 6.0],
    ] {
        assert!(frame_for(&ui, off).is_none(), "{off:?} is on no surface");
    }
    let page_frame = frame_for(&ui, free).expect("the page");
    assert_eq!(item_at(&layout, &page_frame, [-6.0, 200.0]), None);
}

#[test]
fn a_widget_owns_every_cell_of_its_footprint() {
    let mut ui = Ui::new();
    page(&mut ui, 1);
    let w = world(&ui.rt.state);
    let widget = w
        .slots
        .iter()
        .find(|s| matches!(s.body, Body::Widget { .. }) && on_screen(s.rect))
        .expect("the widget on page 2");
    let r = widget.rect;
    for point in [
        [r.x + 6.0, r.y + 6.0],
        [r.x + r.w - 6.0, r.y + r.h - 6.0],
        [r.x + r.w / 2.0, r.y + r.h / 2.0],
    ] {
        let frame = frame_for(&ui, point).expect("the page");
        assert_eq!(
            item_at(ui.rt.state.draft(), &frame, point),
            Some(widget.id.clone()),
            "{point:?}"
        );
    }
}

#[test]
fn a_dragged_rectangle_covers_the_icons_whose_middle_it_holds() {
    let ui = Ui::new();
    let layout = ui.rt.state.draft();
    let start = cell_center(0);
    let frame = frame_for(&ui, start).expect("the page");
    // Cells 0, 1, 4 and 5: two rows of two. The rectangle reaches 10 pt past the icons' centres.
    let (from, to) = (
        [start[0] - 10.0, start[1] - 10.0],
        [cell_center(5)[0] + 10.0, cell_center(5)[1] + 10.0],
    );
    assert_eq!(
        items_in(layout, &frame, from, to),
        ids_at(&ui, &[0, 1, 4, 5]),
        "tile order, the first two columns of the first two rows"
    );
    // The same rectangle dragged from the other corner is the same rectangle.
    assert_eq!(
        items_in(layout, &frame, to, from),
        ids_at(&ui, &[0, 1, 4, 5])
    );
    // A rectangle that holds no middle covers nothing.
    let tiny = [start[0] + 14.0, start[1] + 14.0];
    assert!(items_in(layout, &frame, tiny, [tiny[0] + 4.0, tiny[1] + 4.0]).is_empty());
}

#[test]
fn an_open_stroke_covers_the_icons_it_passes_over_and_no_others() {
    let ui = Ui::new();
    let layout = ui.rt.state.draft();
    let frame = frame_for(&ui, cell_center(0)).expect("the page");
    // A line through the middle of cells 0 and 1, from the left of one to the right of the other.
    let a = cell_center(0);
    let b = cell_center(1);
    let line = [[a[0] - 6.0, a[1]], b, [b[0] + 6.0, b[1]]];
    assert_eq!(
        items_under(layout, &frame, &line, false),
        ids_at(&ui, &[0, 1]),
        "the two icons on the line, not the row below"
    );
    // A line down a column covers that column's icons.
    let c = cell_center(2);
    let down = [c, cell_center(6), cell_center(10)];
    assert_eq!(
        items_under(layout, &frame, &down, false),
        ids_at(&ui, &[2, 6, 10])
    );
    // One point is a tap: it covers the icon under it.
    assert_eq!(
        items_under(layout, &frame, &[cell_center(4)], false),
        ids_at(&ui, &[4])
    );
}

#[test]
fn a_loop_covers_what_it_encloses_and_a_short_loop_covers_nothing() {
    let ui = Ui::new();
    let layout = ui.rt.state.draft();
    let frame = frame_for(&ui, cell_center(0)).expect("the page");
    let [cw, ch] = frame.cell();
    let (a, d) = (cell_center(0), cell_center(5));
    // A loop around cells 0, 1, 4 and 5, 0.4 cell out from their middles.
    let (x0, y0, x1, y1) = (
        a[0] - 0.4 * cw,
        a[1] - 0.4 * ch,
        d[0] + 0.4 * cw,
        d[1] + 0.4 * ch,
    );
    let lasso = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
    assert_eq!(
        items_under(layout, &frame, &lasso, true),
        ids_at(&ui, &[0, 1, 4, 5]),
        "the four icons inside, and cells 2, 3 and 6 stay out"
    );
    // A loop around a 3 x 3 block encloses its middle icon, which no part of the line passes: the
    // same points as an open line miss it. A loop is not a line.
    let (m0, m1) = (cell_center(0), cell_center(10));
    let (x0, y0, x1, y1) = (
        m0[0] - 0.4 * cw,
        m0[1] - 0.4 * ch,
        m1[0] + 0.4 * cw,
        m1[1] + 0.4 * ch,
    );
    let big = [[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]];
    let middle = ids_at(&ui, &[5]).remove(0);
    let closed = items_under(layout, &frame, &big, true);
    let open = items_under(layout, &frame, &big, false);
    assert_eq!(closed.len(), 9, "the whole block");
    assert!(closed.contains(&middle));
    assert!(
        !open.contains(&middle),
        "no line passes over the middle icon"
    );
    // Two points cannot close a loop.
    assert!(items_under(layout, &frame, &lasso[..2], true).is_empty());
}

#[test]
fn a_stroke_that_leaves_the_page_ends_on_its_edge() {
    let ui = Ui::new();
    let frame = frame_for(&ui, cell_center(0)).expect("the page");
    let p = frame.to_grid([-500.0, 9000.0]);
    assert!(p.x() >= 0.0 && p.y() <= f32::from(frame.rows()));
    assert!((p.x() - 0.0).abs() < f32::EPSILON);
    assert!((p.y() - f32::from(frame.rows())).abs() < f32::EPSILON);
}

#[test]
fn the_screen_and_the_grid_map_back_and_forth() {
    let ui = Ui::new();
    for point in [cell_center(0), cell_center(7), cell_center(23)] {
        let frame = frame_for(&ui, point).expect("the page");
        let back = frame.to_screen(frame.to_grid(point));
        assert!(
            (back[0] - point[0]).abs() < 0.01 && (back[1] - point[1]).abs() < 0.01,
            "{point:?} -> {back:?}"
        );
    }
    // The dock: one row, a point in a slot is in that slot.
    let dock = frame_for(&ui, geo::dock_tile_rect(2, 4).center()).expect("the dock");
    assert_eq!(dock.surface(), Surface::Dock);
    assert_eq!((dock.cols(), dock.rows()), (4, 1));
    let p = dock.to_grid(geo::dock_tile_rect(2, 4).center());
    assert!(
        (p.x() - 2.5).abs() < 0.01 && (p.y() - 0.5).abs() < 0.01,
        "{p:?}"
    );
}

#[test]
fn an_open_folder_takes_the_hits_and_the_page_behind_it_takes_none() {
    let mut ui = Ui::new();
    let (key, first) = ui
        .rt
        .state
        .draft()
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .find_map(|t| match t {
            Tile::Folder(f) => Some((f.key(), f.icons().next()?.id().clone())),
            _ => None,
        })
        .expect("a folder");
    ui.edit(|s| s.open_folder_at(key));
    let w = world(&ui.rt.state);
    let panel = w.panel.as_ref().expect("the panel").rect;
    let inside: Vec<&Slot> = w.slots.iter().filter(|s| s.layer == Layer::Panel).collect();
    assert!(!inside.is_empty());
    for s in &inside {
        let point = geo::icon_rect(s.rect).center();
        let frame = frame_for(&ui, point).expect("the panel");
        assert_eq!(frame.surface(), Surface::folder(key));
        assert_eq!(
            item_at(ui.rt.state.draft(), &frame, point),
            Some(s.id.clone())
        );
    }
    assert!(inside.iter().any(|s| s.id == first));
    // A point on the page behind the panel names no surface.
    let behind = [panel.x - 12.0, panel.y - 12.0];
    assert!(frame_for(&ui, behind).is_none());
    // And a surface that is not on screen has no frame.
    let t = &ui.rt.state;
    let other = t.draft().pages()[0].key();
    assert!(frame_of(t.draft(), 0, Some((key, panel)), Surface::Page(other)).is_none());
}

/// Review r2 P1-4: a Demo folder whose page is two columns wide. The panel drew three across
/// while the hit-test used two, so a click on one app marked another. Both take the columns from
/// one place ([`geo::folder_cols`]).
#[test]
fn a_two_column_folder_hits_the_icon_the_panel_draws() {
    let mut state = tidy_app::demo::seed();
    let g = state.grid;
    state.grid =
        tidy_sim::model::Grid::new(g.cols(), g.rows(), g.dock(), 2, 4).expect("a valid grid");
    let mut ui = Ui::on(
        tidy_app::demo::DemoPhone::with_state(state, tidy_sim::Quirks::ios27_2()),
        false,
    );
    assert_eq!(geo::folder_cols(ui.rt.state.draft().grid()), 2);
    let key = ui
        .rt
        .state
        .draft()
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .find_map(|t| match t {
            Tile::Folder(f) if f.icons().count() > 2 => Some(f.key()),
            _ => None,
        })
        .expect("a folder with more than one row");
    ui.edit(|s| s.open_folder_at(key));
    let w = world(&ui.rt.state);
    let panel = w.panel.as_ref().expect("the panel").rect;
    let inside: Vec<&Slot> = w.slots.iter().filter(|s| s.layer == Layer::Panel).collect();
    let mut columns: Vec<i32> = inside.iter().map(|s| s.rect.x.round() as i32).collect();
    columns.sort_unstable();
    columns.dedup();
    assert_eq!(columns.len(), 2, "the panel draws two across: {columns:?}");
    for s in &inside {
        let point = geo::icon_rect(s.rect).center();
        assert!(panel.contains(point), "inside the panel");
        let frame = frame_for(&ui, point).expect("the panel");
        assert_eq!(frame.cols(), 2);
        assert_eq!(
            item_at(ui.rt.state.draft(), &frame, point),
            Some(s.id.clone()),
            "the icon drawn there"
        );
    }
}

/// Review r2 P1-3: a point beside the grid is pulled onto it for a drag's ends, never for a click.
#[test]
fn a_point_beside_the_grid_names_no_item_but_a_drag_end_there_reaches_the_edge() {
    let ui = Ui::new();
    let t = &ui.rt.state;
    let first = geo::icon_rect(geo::tile_rect(0, geo::COLS)).center();
    let beside = [1.0, first[1]];
    let frame = frame_for(&ui, beside).expect("the page reaches the screen's edge");
    assert_eq!(item_at(t.draft(), &frame, beside), None, "the margin");
    assert!(frame.to_grid_within(beside).is_none());
    assert_eq!(
        frame.to_grid(beside).x(),
        0.0,
        "a drag's end is pulled onto the edge"
    );

    let pad = [
        geo::DOCK_X + geo::DOCK_PAD / 2.0,
        geo::DOCK_Y + geo::DOCK_H / 2.0,
    ];
    let dock = frame_for(&ui, pad).expect("the dock");
    assert_eq!(dock.surface(), Surface::Dock);
    assert_eq!(item_at(t.draft(), &dock, pad), None, "the dock's padding");
}
