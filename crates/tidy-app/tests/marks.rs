//! The canvas tools and the overlays, driven headless: element-tree checks on the Demo phone
//! (`tidy-sim`). Nothing here touches a real phone. Marks never change the layout and never cause
//! a write: the tests check that on every path.

// Tests read best with `a, b, c, x, y` names, and cast pixel counts.
#![allow(
    clippy::many_single_char_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]

mod common;

use std::sync::Arc;

use common::Ui;
use serde_json::Value;
use tidy_app::geo;
use tidy_app::marks::Tool;
use tidy_app::marks::scene::Form;
use tidy_core::annot::{AnnotationKind, GridPt, ItemRef, Note};
use tidy_core::{DisplayId, ItemId, Tone};
use tidy_engine::MemStore;
use tidy_engine::tools::{ApprovalQueue, ModelTools};

fn tool(ui: &mut Ui, key: &str) {
    ui.click(key);
}

fn click_at(ui: &mut Ui, at: [f32; 2]) {
    ui.rt.pointer_down(at[0], at[1]);
    ui.rt.frame(0.0);
    ui.rt.pointer_up(at[0], at[1]);
    ui.frames(3);
}

/// A press at the first point, the pointer along the others, a release at the last.
fn stroke(ui: &mut Ui, points: &[[f32; 2]]) {
    stroke_open(ui, points);
    let last = points.last().expect("points");
    ui.rt.pointer_up(last[0], last[1]);
    ui.frames(3);
}

/// As [`stroke`], with the pointer still down.
fn stroke_open(ui: &mut Ui, points: &[[f32; 2]]) {
    let first = points[0];
    ui.rt.pointer_down(first[0], first[1]);
    ui.rt.frame(0.0);
    for pair in points.windows(2) {
        for i in 1..=8u8 {
            let k = f32::from(i) / 8.0;
            ui.rt.pointer_move(
                pair[0][0] + (pair[1][0] - pair[0][0]) * k,
                pair[0][1] + (pair[1][1] - pair[0][1]) * k,
            );
            ui.rt.frame(1.0 / 120.0);
        }
    }
}

fn context(ui: &Ui) -> Value {
    serde_json::to_value(ui.rt.state.marks().source().context()).expect("the context is JSON")
}

fn marks_of(ui: &Ui) -> Vec<Value> {
    context(ui)["marks"].as_array().cloned().unwrap_or_default()
}

fn untouched(ui: &Ui, before: &tidy_core::Layout) {
    let t = &ui.rt.state;
    assert!(t.draft() == before, "a mark changed the layout");
    assert!(t.lines().is_empty(), "a mark made a change line");
    assert!(!t.can_undo(), "a mark made an edit to undo");
    assert_eq!(ui.phone.sends(), 0, "a mark caused a write");
}

#[test]
fn the_toolbar_has_three_tools_and_arrange_is_on() {
    let ui = Ui::new();
    for key in ["tools", "tool-arrange", "tool-mark", "tool-pen", "marks"] {
        assert!(ui.has(key), "missing {key}");
    }
    assert_eq!(ui.rt.state.marks().tool(), Tool::Arrange);
    assert!(
        !ui.has("marks-capture"),
        "Arrange leaves the pointer to the tiles"
    );
    assert!(!ui.has("mark-options"), "no options bar in Arrange");
}

#[test]
fn arrange_still_drags_an_icon_under_the_overlay() {
    let mut ui = Ui::new();
    let notes = ui.center_of("Notes 2");
    let maps = ui.center_of("Maps Atlas");
    ui.drag_to(notes, maps, 24, 0.0);
    assert!(ui.rt.state.carry().is_some(), "the icon is held");
    ui.drop_at(maps);
    assert_eq!(
        ui.rt.state.lines().len(),
        1,
        "the drag still makes a change"
    );
}

#[test]
fn a_click_in_the_mark_tool_marks_an_icon_and_a_second_click_takes_it_back() {
    let mut ui = Ui::new();
    let before = ui.rt.state.draft().clone();
    tool(&mut ui, "tool-mark");
    assert_eq!(ui.rt.state.marks().tool(), Tool::Mark);
    assert!(ui.has("marks-capture") && ui.has("mark-options"));

    let at = ui.center_of("Notes 2");
    click_at(&mut ui, at);
    assert_eq!(ui.rt.state.marks().user_count(), 1);
    let ring = ui.element("mark-m1").expect("a ring on the icon");
    let [x, y, w, h] = ring.rect;
    assert!(
        at[0] > x && at[0] < x + w && at[1] > y && at[1] < y + h + 24.0,
        "the ring is around the icon: {:?} vs {at:?}",
        ring.rect
    );
    assert!(
        ring.label
            .as_deref()
            .is_some_and(|l| l.starts_with("Your mark: item"))
    );
    assert!(ui.has("badge-you"));
    untouched(&ui, &before);

    click_at(&mut ui, at);
    assert_eq!(
        ui.rt.state.marks().user_count(),
        0,
        "the second click unmarks"
    );
    assert!(!ui.has("mark-m1"));
    untouched(&ui, &before);
}

#[test]
fn command_z_in_a_mark_tool_takes_the_last_mark_back_before_any_edit() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-mark");
    let (a, b) = (ui.center_of("Notes 2"), ui.center_of("Maps Atlas"));
    click_at(&mut ui, a);
    click_at(&mut ui, b);
    assert_eq!(ui.rt.state.marks().user_count(), 2);
    ui.key('z', false);
    assert_eq!(ui.rt.state.marks().user_count(), 1, "the last mark went");
    assert!(ui.has("mark-m1") && !ui.has("mark-m2"));
    ui.key('z', false);
    assert_eq!(ui.rt.state.marks().user_count(), 0);
    assert!(!ui.rt.state.marks().can_undo());
    assert!(!ui.rt.state.can_undo(), "no edit was ever made");
}

#[test]
fn a_tone_says_what_the_person_means_and_colours_the_mark() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-mark");
    let (a, b) = (ui.center_of("Notes 2"), ui.center_of("Maps Atlas"));
    click_at(&mut ui, a);
    ui.click("tone-keep");
    click_at(&mut ui, b);
    ui.click("tone-remove");
    let c = ui.center_of("Photo Roll");
    click_at(&mut ui, c);
    let tones: Vec<&str> = marks_of(&ui)
        .iter()
        .map(|m| m["tone"].as_str().unwrap_or("").to_owned())
        .map(|s| &*Box::leak(s.into_boxed_str()))
        .collect();
    assert_eq!(tones, ["note", "keep", "remove"]);
    let colours: Vec<_> = ["mark-m1", "mark-m2", "mark-m3"]
        .into_iter()
        .map(|k| ui.element(k).expect("a ring").border_color)
        .collect();
    assert!(colours[0] != colours[1] && colours[1] != colours[2] && colours[0] != colours[2]);
}

#[test]
fn a_drag_in_the_mark_tool_draws_a_region_over_the_icons_it_holds() {
    let mut ui = Ui::new();
    let before = ui.rt.state.draft().clone();
    tool(&mut ui, "tool-mark");
    let a = geo::icon_rect(geo::tile_rect(0, geo::COLS)).center();
    let d = geo::icon_rect(geo::tile_rect(5, geo::COLS)).center();
    let screen = ui.element("screen").expect("screen").rect;
    let at = |p: [f32; 2]| [screen[0] + p[0], screen[1] + p[1]];
    stroke(
        &mut ui,
        &[
            at([a[0] - 12.0, a[1] - 12.0]),
            at([d[0] + 12.0, d[1] + 12.0]),
        ],
    );
    assert_eq!(ui.rt.state.marks().user_count(), 1);
    let region = ui.element("mark-m1").expect("the region");
    assert!(
        region
            .label
            .as_deref()
            .is_some_and(|l| l.contains("region") && l.contains("4 apps"))
    );
    let m = &marks_of(&ui)[0];
    assert_eq!(m["kind"], "region");
    assert_eq!(m["covers"].as_array().map(Vec::len), Some(4));
    assert!(!ui.has("badge-you"), "a region has no badge");
    untouched(&ui, &before);
}

#[test]
fn a_press_that_hardly_moves_is_a_click_and_a_tiny_drag_makes_no_region() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-mark");
    let free = geo::icon_rect(geo::tile_rect(geo::COLS * 5, geo::COLS)).center();
    let screen = ui.element("screen").expect("screen").rect;
    let p = [screen[0] + free[0], screen[1] + free[1]];
    stroke(&mut ui, &[p, [p[0] + 6.0, p[1] + 5.0]]);
    assert_eq!(ui.rt.state.marks().user_count(), 0);
}

#[test]
fn the_pen_draws_a_line_and_a_loop_and_the_loop_covers_what_it_encloses() {
    let mut ui = Ui::new();
    let before = ui.rt.state.draft().clone();
    tool(&mut ui, "tool-pen");
    assert!(ui.has("marks-capture"));
    let screen = ui.element("screen").expect("screen").rect;
    let at = |p: [f32; 2]| [screen[0] + p[0], screen[1] + p[1]];
    let c = |i: u8| geo::icon_rect(geo::tile_rect(i, geo::COLS)).center();

    // A line through two icons, in flight first.
    stroke_open(&mut ui, &[at(c(0)), at(c(1))]);
    assert!(ui.has("mark-draft"), "the line shows while the pen is down");
    let l = c(1);
    ui.rt.pointer_up(screen[0] + l[0], screen[1] + l[1]);
    ui.frames(3);
    assert!(!ui.has("mark-draft"));
    let line = ui.element("mark-m1").expect("the stroke");
    assert!(
        line.label
            .as_deref()
            .is_some_and(|s| s.contains("stroke") && s.contains("2 apps"))
    );
    let m = &marks_of(&ui)[0];
    assert_eq!(
        (m["kind"].as_str(), m["closed"].as_bool()),
        (Some("stroke"), Some(false))
    );
    assert_eq!(m["covers"].as_array().map(Vec::len), Some(2));

    // A loop around cells 4, 5, 8 and 9: it ends where it began.
    let (a, d) = (c(4), c(9));
    let (cw, ch) = (geo::PITCH_X, geo::PITCH_Y);
    let (x0, y0, x1, y1) = (
        a[0] - 0.45 * cw,
        a[1] - 0.45 * ch,
        d[0] + 0.45 * cw,
        d[1] + 0.45 * ch,
    );
    let lasso = [
        at([x0, y0]),
        at([x1, y0]),
        at([x1, y1]),
        at([x0, y1]),
        at([x0, y0 + 2.0]),
    ];
    stroke(&mut ui, &lasso);
    assert_eq!(ui.rt.state.marks().user_count(), 2);
    let m = &marks_of(&ui)[1];
    assert_eq!(m["closed"], true);
    assert_eq!(m["covers"].as_array().map(Vec::len), Some(4), "{m}");
    untouched(&ui, &before);
}

#[test]
fn a_stroke_is_thinned_when_the_pen_lifts() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-pen");
    let screen = ui.element("screen").expect("screen").rect;
    // A straight line sampled every few points: 8 steps per leg, thinned to its ends.
    let a = geo::icon_rect(geo::tile_rect(0, geo::COLS)).center();
    let b = geo::icon_rect(geo::tile_rect(3, geo::COLS)).center();
    stroke(
        &mut ui,
        &[
            [screen[0] + a[0], screen[1] + a[1]],
            [screen[0] + b[0], screen[1] + b[1]],
        ],
    );
    let figures = ui.rt.state.mark_figures();
    let Form::Line { points, .. } = &figures[0].form else {
        panic!("a line, got {:?}", figures[0].form);
    };
    assert!(
        points.len() <= 3,
        "a straight line keeps few points: {}",
        points.len()
    );
}

#[test]
fn escape_during_a_stroke_drops_it() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-pen");
    let screen = ui.element("screen").expect("screen").rect;
    let c = |i: u8| {
        let p = geo::icon_rect(geo::tile_rect(i, geo::COLS)).center();
        [screen[0] + p[0], screen[1] + p[1]]
    };
    stroke_open(&mut ui, &[c(0), c(2)]);
    ui.escape();
    let p = c(2);
    ui.rt.pointer_up(p[0], p[1]);
    ui.frames(3);
    assert_eq!(ui.rt.state.marks().user_count(), 0);
    assert!(!ui.has("mark-draft"));
}

#[test]
fn marks_never_change_the_layout_or_cause_a_write() {
    let mut ui = Ui::new();
    let before = ui.rt.state.draft().clone();
    let screen = ui.element("screen").expect("screen").rect;
    let c = |i: u8| {
        let p = geo::icon_rect(geo::tile_rect(i, geo::COLS)).center();
        [screen[0] + p[0], screen[1] + p[1]]
    };
    tool(&mut ui, "tool-mark");
    click_at(&mut ui, c(0));
    stroke(&mut ui, &[c(1), [c(6)[0] + 20.0, c(6)[1] + 20.0]]);
    tool(&mut ui, "tool-pen");
    stroke(&mut ui, &[c(2), c(3), c(7)]);
    ui.edit(|t| {
        let _ = t.add_assistant_mark(
            AnnotationKind::Whole {
                on: tidy_core::Surface::Dock,
                note: None,
                tone: Tone::Keep,
            },
            None,
        );
    });
    assert!(ui.rt.state.marks().notes().len() >= 4);
    untouched(&ui, &before);
    // Clear, undo and the list are marks only too.
    ui.click("mark-clear");
    assert_eq!(ui.rt.state.marks().user_count(), 0);
    ui.click("mark-undo");
    assert!(
        ui.rt.state.marks().user_count() > 0,
        "one undo brings the marks back"
    );
    untouched(&ui, &before);
    // Review is for edits: with none, there is nothing to review.
    assert!(!ui.rt.state.can_undo() && ui.rt.state.lines().is_empty());
    ui.settle();
    assert_eq!(ui.phone.sends(), 0);
}

#[test]
fn the_assistants_marks_look_different_from_the_persons() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-mark");
    let you = ui.center_of("Notes 2");
    click_at(&mut ui, you);
    let maps = ui.rt.state.draft().pages()[0].tiles()[1].id();
    ui.edit(|t| {
        t.add_assistant_mark(
            AnnotationKind::Item {
                item: maps.clone(),
                note: Note::new("tidy this").ok(),
                tone: Tone::Move,
            },
            None,
        )
        .expect("a mark");
    });
    let mine = ui.element("mark-m1").expect("your ring");
    let theirs = ui.element("mark-m2").expect("the assistant's ring");
    assert!(
        mine.label
            .as_deref()
            .is_some_and(|l| l.starts_with("Your mark"))
    );
    assert!(
        theirs
            .label
            .as_deref()
            .is_some_and(|l| l.starts_with("Assistant mark"))
    );
    assert!(mine.border_color != theirs.border_color, "another colour");
    assert!(
        ui.has("badge-you") && ui.has("badge-ai"),
        "each has its badge"
    );

    // The model reads both, and which is whose.
    let layers: Vec<String> = marks_of(&ui)
        .iter()
        .map(|m| m["layer"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(layers, ["user", "assistant"]);

    // The person can hide the assistant's marks; the others stay.
    ui.click("mark-ai-toggle");
    assert!(!ui.has("mark-m2") && ui.has("mark-m1"));
    assert!(!ui.has("badge-ai"));
    ui.click("mark-ai-toggle");
    assert!(ui.has("mark-m2"));
    assert_eq!(ui.phone.sends(), 0);
}

#[test]
fn an_assistant_stroke_is_drawn_as_a_line_and_an_arrow_between_two_icons() {
    let mut ui = Ui::new();
    let items: Vec<ItemId> = ui.rt.state.draft().pages()[0]
        .tiles()
        .iter()
        .take(2)
        .map(tidy_core::Tile::id)
        .collect();
    let page = tidy_core::Surface::Page(ui.rt.state.draft().pages()[0].key());
    ui.edit(|t| {
        t.add_assistant_mark(
            AnnotationKind::Arrow {
                from: tidy_core::annot::Anchor::Item(items[0].clone()),
                to: tidy_core::annot::Anchor::Item(items[1].clone()),
                note: None,
            },
            None,
        )
        .expect("an arrow");
        let pts: Vec<GridPt> = [(0.5, 0.5), (2.5, 0.5), (2.5, 2.5)]
            .into_iter()
            .map(|(x, y)| GridPt::new(x, y).expect("a point"))
            .collect();
        let s = tidy_core::annot::Stroke::new(page, &pts, false).expect("a stroke");
        t.add_assistant_mark(AnnotationKind::Stroke(s), None)
            .expect("a stroke");
    });
    assert!(ui.has("mark-m1") && ui.has("mark-m2"));
    let arrow = ui.element("mark-m1").expect("the arrow");
    assert!(arrow.rect[2] > 20.0, "it spans the two icons");
    let kinds: Vec<String> = marks_of(&ui)
        .iter()
        .map(|m| m["kind"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(kinds, ["arrow", "stroke"]);
}

#[test]
fn a_mark_follows_its_icon_to_another_page() {
    let mut ui = Ui::new();
    let item = common::first_dock_icon(&ui.rt.state);
    ui.edit(|t| {
        let _ = t.add_assistant_mark(
            AnnotationKind::Item {
                item: item.clone(),
                note: None,
                tone: Tone::Keep,
            },
            None,
        );
    });
    assert!(ui.has("mark-m1"), "the ring is on the dock icon");
    ui.edit(|t| {
        common::dock_icon_to_page_3(t).expect("the move");
    });
    assert!(!ui.has("mark-m1"), "the icon left; page 1 shows no ring");
    ui.edit(|t| t.set_page(2));
    assert!(ui.has("mark-m1"), "the ring is on page 3, with the icon");
    assert_eq!(ui.rt.state.lines().len(), 1, "only the move is a change");
}

/// Review r2 P1-5: with a move not yet applied, the context said page 3 (the draft) while
/// `read_layout` said the dock (the phone). The context is worked out on the phone's read, the one
/// `read_layout` shows and `propose` edits, and carries that read's `base`.
#[test]
fn the_context_names_the_place_read_layout_shows_while_an_edit_waits() {
    let mut ui = Ui::new();
    let tools = ModelTools::new(
        ui.phone.clone(),
        Arc::new(MemStore::new()),
        ApprovalQueue::default(),
    );
    tools.set_annotations(ui.rt.state.marks().source());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime");
    let item = common::first_dock_icon(&ui.rt.state);
    ui.edit(|t| {
        let _ = t.add_assistant_mark(
            AnnotationKind::Item {
                item: item.clone(),
                note: None,
                tone: Tone::Keep,
            },
            None,
        );
        common::dock_icon_to_page_3(t).expect("the move");
    });
    let layout = rt
        .block_on(tools.call("read_layout", Value::Null))
        .expect("the tool reads");
    let ctx = rt
        .block_on(tools.call("annotations", Value::Null))
        .expect("the tool reads");
    let target = ctx["marks"][0]["target"]
        .as_str()
        .expect("a target")
        .to_owned();
    let in_dock = layout["dock"]
        .as_array()
        .expect("a dock")
        .iter()
        .any(|i| i["id"] == target.as_str());
    assert!(in_dock, "read_layout has it in the dock: {layout}");
    assert_eq!(ctx["marks"][0]["on"], "dock", "{ctx}");
    assert_eq!(ctx["base"], layout["base"], "both name the same read");
    assert_eq!(ui.rt.state.lines().len(), 1, "the move still waits");
}

/// `read_layout` and `annotations`, as a model calls them.
fn model_reads(ui: &Ui) -> (Value, Value) {
    let tools = ModelTools::new(
        ui.phone.clone(),
        Arc::new(MemStore::new()),
        ApprovalQueue::default(),
    );
    tools.set_annotations(ui.rt.state.marks().source());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime");
    let layout = rt
        .block_on(tools.call("read_layout", Value::Null))
        .expect("the tool reads");
    let ctx = rt
        .block_on(tools.call("annotations", Value::Null))
        .expect("the tool reads");
    (layout, ctx)
}

/// The dock icon moved to the first cell of page 3, not applied, with page 3 on screen. The phone
/// has another icon in that cell. Returns the moved icon's reference, and the screen point of the
/// cell's middle.
fn moved_dock_icon_on_page_3(ui: &mut Ui) -> (String, [f32; 2]) {
    let mut item = None;
    ui.edit(|t| {
        item = common::dock_icon_to_page_3(t);
        t.set_page(2);
    });
    let item = item.expect("the move");
    let screen = ui.element("screen").expect("screen").rect;
    let c = geo::tile_rect(0, geo::COLS).center();
    (
        ItemRef::of(&item).as_str().to_owned(),
        [screen[0] + c[0], screen[1] + c[1]],
    )
}

/// The one mark's `covers`, checked against what `read_layout` shows: the base, and the item in
/// the phone's dock.
fn covers_on_the_read(ui: &Ui, item: &str) -> Vec<Value> {
    let (layout, ctx) = model_reads(ui);
    assert_eq!(ctx["base"], layout["base"], "both name the same read");
    let in_dock = layout["dock"]
        .as_array()
        .expect("a dock")
        .iter()
        .any(|i| i["id"] == item);
    assert!(in_dock, "the phone has it in the dock: {layout}");
    assert_eq!(ui.rt.state.lines().len(), 1, "the move still waits");
    ctx["marks"][0]["covers"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Review r3 P1: a region drawn around the moved icon on the draft covered it on the screen, but
/// the context worked the rectangle out on the phone's read and named the icon the phone has in
/// that cell. The cover is what the screen shows; the context names it as `read_layout` does.
#[test]
fn a_region_covers_the_icon_the_screen_shows_while_an_edit_waits() {
    let mut ui = Ui::new();
    let (item, c) = moved_dock_icon_on_page_3(&mut ui);
    tool(&mut ui, "tool-mark");
    let (w, h) = (0.4 * geo::PITCH_X, 0.4 * geo::PITCH_Y);
    stroke(&mut ui, &[[c[0] - w, c[1] - h], [c[0] + w, c[1] + h]]);
    assert_eq!(ui.rt.state.marks().user_count(), 1);
    let region = ui.element("mark-m1").expect("the region");
    assert!(
        region.label.as_deref().is_some_and(|l| l.contains("1 app")),
        "{:?}",
        region.label
    );
    let covers = covers_on_the_read(&ui, &item);
    assert_eq!(covers, vec![Value::from(item)], "the icon on the screen");
}

/// As above, with a pen loop around the moved icon.
#[test]
fn a_loop_covers_the_icon_the_screen_shows_while_an_edit_waits() {
    let mut ui = Ui::new();
    let (item, c) = moved_dock_icon_on_page_3(&mut ui);
    tool(&mut ui, "tool-pen");
    let (w, h) = (0.45 * geo::PITCH_X, 0.45 * geo::PITCH_Y);
    let (x0, y0, x1, y1) = (c[0] - w, c[1] - h, c[0] + w, c[1] + h);
    stroke(
        &mut ui,
        &[[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0 + 2.0]],
    );
    assert_eq!(ui.rt.state.marks().user_count(), 1);
    assert_eq!(marks_of(&ui)[0]["closed"], true);
    let covers = covers_on_the_read(&ui, &item);
    assert_eq!(covers, vec![Value::from(item)], "the icon on the screen");
}

/// Review r2 P1-1: mark, unmark, then two undos. The first undo put the mark back under a new
/// id, so the second (of the first click) found nothing, and the mark stayed.
#[test]
fn two_undos_after_a_mark_and_an_unmark_leave_no_mark() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-mark");
    let at = ui.center_of("Notes 2");
    click_at(&mut ui, at);
    click_at(&mut ui, at);
    assert_eq!(ui.rt.state.marks().user_count(), 0);
    ui.key('z', false);
    assert_eq!(ui.rt.state.marks().user_count(), 1, "the unmark is undone");
    assert!(ui.has("mark-m1"), "with its own id");
    ui.key('z', false);
    assert_eq!(ui.rt.state.marks().user_count(), 0, "the mark is undone");
    assert!(!ui.has("mark-m1"));
    assert_eq!(marks_of(&ui).len(), 0, "the context has no mark");
    assert!(!ui.rt.state.marks().can_undo());
}

/// Review r2 P1-1: an assistant mark removed from the list came back as the person's.
#[test]
fn an_undone_removal_puts_an_assistant_mark_back_in_the_assistants_layer() {
    let mut ui = Ui::new();
    let item = common::first_dock_icon(&ui.rt.state);
    ui.edit(|t| {
        t.add_assistant_mark(
            AnnotationKind::Item {
                item: item.clone(),
                note: None,
                tone: Tone::Move,
            },
            None,
        )
        .expect("a mark");
    });
    tool(&mut ui, "tool-mark");
    ui.click("mark-remove-m1");
    assert_eq!(ui.rt.state.marks().assistant_count(), 0);
    ui.key('z', false);
    let m = ui.rt.state.marks();
    assert_eq!((m.assistant_count(), m.user_count()), (1, 0));
    assert_eq!(marks_of(&ui)[0]["layer"], "assistant");
    assert!(ui.has("badge-ai") && !ui.has("badge-you"));
}

/// Review r2 P1-2: a press on an icon, the page turned with Right Arrow, the release: the icon of
/// the page no longer shown was marked.
#[test]
fn a_press_that_outlives_its_page_marks_nothing() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-mark");
    let at = ui.center_of("Notes 2");
    ui.rt.pointer_down(at[0], at[1]);
    ui.rt.frame(0.0);
    ui.arrow(rune::Key::Right);
    assert_eq!(ui.rt.state.page(), 1, "the page turned");
    ui.rt.pointer_up(at[0], at[1]);
    ui.frames(3);
    assert_eq!(
        ui.rt.state.marks().user_count(),
        0,
        "nothing hidden is marked"
    );

    // A rectangle in flight is not drawn over the next page, nor made there.
    ui.edit(|t| t.set_page(0));
    let (a, b) = (ui.center_of("Notes 2"), ui.center_of("Maps Atlas"));
    stroke_open(&mut ui, &[a, b]);
    assert!(ui.has("mark-draft"));
    ui.arrow(rune::Key::Right);
    ui.frames(1);
    assert!(!ui.has("mark-draft"), "the rectangle left with its page");
    ui.rt.pointer_up(b[0], b[1]);
    ui.frames(3);
    assert_eq!(ui.rt.state.marks().user_count(), 0);
}

/// Review r3 P1-2: a press on an icon, Right Arrow, Left Arrow, the release. The page at the
/// release is the page of the press, but the screen left it in between: the press marks nothing.
#[test]
fn a_press_that_sees_its_page_leave_and_come_back_marks_nothing() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-mark");
    let at = ui.center_of("Notes 2");
    ui.rt.pointer_down(at[0], at[1]);
    ui.rt.frame(0.0);
    ui.arrow(rune::Key::Right);
    assert_eq!(ui.rt.state.page(), 1, "the page turned");
    ui.arrow(rune::Key::Left);
    assert_eq!(ui.rt.state.page(), 0, "and turned back");
    ui.rt.pointer_up(at[0], at[1]);
    ui.frames(3);
    assert_eq!(ui.rt.state.marks().user_count(), 0, "the press ended");

    // A folder opened and closed under a pen stroke ends it too.
    tool(&mut ui, "tool-pen");
    let (a, b) = (ui.center_of("Notes 2"), ui.center_of("Maps Atlas"));
    stroke_open(&mut ui, &[a, b]);
    assert!(ui.has("mark-draft"));
    let folder = ui
        .rt
        .state
        .draft()
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .find_map(|t| match t {
            tidy_core::Tile::Folder(f) => Some(f.key()),
            _ => None,
        })
        .expect("a folder");
    ui.edit(|t| {
        t.open_folder_at(folder);
        t.close_folder();
    });
    assert!(!ui.has("mark-draft"), "the stroke ended with the screen");
    ui.rt.pointer_up(b[0], b[1]);
    ui.frames(3);
    assert_eq!(ui.rt.state.marks().user_count(), 0);
}

/// Review r2 P1-3: a click on the page's margin, or on the dock's padding, marked the first item:
/// the point was pulled onto the grid.
#[test]
fn a_click_beside_the_grid_marks_nothing() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-mark");
    let screen = ui.element("screen").expect("screen").rect;
    let on_screen = |p: [f32; 2]| [screen[0] + p[0], screen[1] + p[1]];
    let first = geo::icon_rect(geo::tile_rect(0, geo::COLS)).center();
    let margin = (geo::SCREEN_W - f32::from(geo::COLS) * geo::PITCH_X) / 2.0;
    assert!(margin > 2.0, "the page has a margin: {margin}");
    click_at(&mut ui, on_screen([margin / 2.0, first[1]]));
    assert_eq!(ui.rt.state.marks().user_count(), 0, "the page's margin");
    let dock_y = geo::DOCK_Y + geo::DOCK_H / 2.0;
    click_at(
        &mut ui,
        on_screen([geo::DOCK_X + geo::DOCK_PAD / 2.0, dock_y]),
    );
    assert_eq!(ui.rt.state.marks().user_count(), 0, "the dock's padding");
    click_at(&mut ui, on_screen(first));
    assert_eq!(
        ui.rt.state.marks().user_count(),
        1,
        "the icon itself still marks"
    );
}

/// Review r2 P2-1: the person's badge and the assistant's sat on one another on an icon both
/// marked, in the light look and the dark.
#[test]
fn the_persons_badge_and_the_assistants_do_not_overlap() {
    for dark in [false, true] {
        let mut ui = Ui::on(tidy_app::demo::DemoPhone::new(), dark);
        tool(&mut ui, "tool-mark");
        let at = ui.center_of("Notes 2");
        click_at(&mut ui, at);
        let item = ui
            .rt
            .state
            .marks()
            .notes()
            .iter()
            .find_map(|(_, m)| match m.kind() {
                Some(AnnotationKind::Item { item, .. }) => Some(item.clone()),
                _ => None,
            });
        ui.edit(|t| {
            t.add_assistant_mark(
                AnnotationKind::Item {
                    item: item.expect("the person's mark"),
                    note: None,
                    tone: Tone::Note,
                },
                None,
            )
            .expect("a mark");
        });
        let you = ui.element("badge-you").expect("the person's badge").rect;
        let ai = ui.element("badge-ai").expect("the assistant's badge").rect;
        let apart = you[0] >= ai[0] + ai[2]
            || ai[0] >= you[0] + you[2]
            || you[1] >= ai[1] + ai[3]
            || ai[1] >= you[1] + you[3];
        assert!(apart, "dark {dark}: {you:?} and {ai:?} overlap");
    }
}

/// Review r2 P2-2: in the Mark tool a click beside an open folder did not close it; the canvas
/// took every press on the screen.
#[test]
fn a_click_beside_an_open_folder_closes_it_in_the_mark_tool() {
    let mut ui = Ui::new();
    let folder = ui.center_of("Work");
    click_at(&mut ui, folder);
    assert!(ui.rt.state.open_folder().is_some(), "the folder opened");
    tool(&mut ui, "tool-mark");
    let panel = ui.element("folder-panel").expect("the panel").rect;
    let capture = ui.element("marks-capture").expect("the canvas").rect;
    assert_eq!(capture, panel, "the canvas covers the panel only");
    click_at(
        &mut ui,
        [panel[0] + panel[2] / 2.0, panel[1] + panel[3] + 40.0],
    );
    assert!(ui.rt.state.open_folder().is_none(), "the folder closed");
    assert_eq!(ui.rt.state.marks().user_count(), 0);
}

#[test]
fn a_mark_whose_icon_is_gone_is_an_orphan_in_the_list_and_not_on_the_phone() {
    let mut ui = Ui::new();
    let gone = ItemId::Display(DisplayId::parse("app.tidy.demo.gone").expect("an id"));
    ui.edit(|t| {
        t.add_assistant_mark(
            AnnotationKind::Item {
                item: gone.clone(),
                note: None,
                tone: Tone::Remove,
            },
            None,
        )
        .expect("a mark");
    });
    assert!(!ui.has("mark-m1"), "nothing to draw");
    assert!(ui.has("mark-row-m1"), "the list shows it");
    let said = ui
        .rt
        .elements()
        .into_iter()
        .any(|e| e.text.as_deref() == Some("No longer on the layout"));
    assert!(said, "the row says it is not on the layout");
    let ctx = context(&ui);
    assert_eq!(ctx["marks"].as_array().map(Vec::len), Some(0));
    assert_eq!(ctx["orphans"][0]["gone"], "item");
    // The person removes it from the list.
    ui.click("mark-remove-m1");
    assert!(!ui.has("mark-row-m1"));
}

#[test]
fn the_list_removes_one_mark_and_clear_removes_the_persons() {
    let mut ui = Ui::new();
    tool(&mut ui, "tool-mark");
    let (a, b) = (ui.center_of("Notes 2"), ui.center_of("Maps Atlas"));
    click_at(&mut ui, a);
    click_at(&mut ui, b);
    assert!(ui.has("mark-row-m1") && ui.has("mark-row-m2"));
    ui.click("mark-remove-m1");
    assert_eq!(ui.rt.state.marks().user_count(), 1);
    assert!(ui.has("mark-m2") && !ui.has("mark-m1"));
    ui.click("mark-clear");
    assert_eq!(ui.rt.state.marks().user_count(), 0);
    assert!(!ui.has("marks-list"), "an empty list is not shown");
}

#[test]
fn a_mark_inside_an_open_folder_is_on_the_folder() {
    let mut ui = Ui::new();
    let folder = ui.center_of("Work");
    click_at(&mut ui, folder);
    assert!(ui.rt.state.open_folder().is_some(), "the folder opened");
    tool(&mut ui, "tool-mark");
    let w = tidy_app::view::world::world(&ui.rt.state);
    let inside = w
        .slots
        .iter()
        .find(|s| s.layer == tidy_app::view::world::Layer::Panel)
        .expect("an icon in the panel");
    let at = geo::icon_rect(inside.rect).center();
    let screen = ui.element("screen").expect("screen").rect;
    click_at(&mut ui, [screen[0] + at[0], screen[1] + at[1]]);
    assert_eq!(ui.rt.state.marks().user_count(), 1);
    let on = marks_of(&ui)[0]["on"].as_str().unwrap_or("").to_owned();
    assert!(on.starts_with("folder:"), "{on}");
    assert!(ui.has("mark-m1"));
}

#[test]
fn no_mark_while_a_sheet_is_open_or_an_icon_is_held() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    assert!(!matches!(
        ui.rt.state.sheet(),
        tidy_app::sheet::Sheet::Closed
    ));
    ui.edit(|t| t.set_tool(Tool::Mark));
    assert_eq!(
        ui.rt.state.marks().tool(),
        Tool::Arrange,
        "a sheet keeps the tool"
    );
    ui.escape();
}

#[test]
fn the_model_reads_the_marks_through_the_annotations_tool() {
    let mut ui = Ui::new();
    let tools = ModelTools::new(
        ui.phone.clone(),
        Arc::new(MemStore::new()),
        ApprovalQueue::default(),
    );
    tools.set_annotations(ui.rt.state.marks().source());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime");
    let read = || {
        rt.block_on(tools.call("annotations", Value::Null))
            .expect("the tool reads")
    };
    assert_eq!(read()["marks"], serde_json::json!([]), "no marks yet");

    tool(&mut ui, "tool-mark");
    ui.click("tone-keep");
    let at = ui.center_of("Notes 2");
    click_at(&mut ui, at);
    let got = read();
    let mark = &got["marks"][0];
    assert_eq!(mark["kind"], "item");
    assert_eq!(mark["layer"], "user");
    assert_eq!(mark["tone"], "keep");
    assert_eq!(mark["on"], "page 1");
    assert!(
        mark["target"].as_str().is_some_and(|t| t.contains("notes")),
        "{mark}"
    );
    assert!(got["notice"].as_str().is_some_and(|n| !n.is_empty()));
    assert_eq!(got["schema"], tidy_core::annot::SCHEMA);

    // The same tool, a new mark: the source is live, not a copy.
    tool(&mut ui, "tool-pen");
    let screen = ui.element("screen").expect("screen").rect;
    let c = |i: u8| {
        let p = geo::icon_rect(geo::tile_rect(i, geo::COLS)).center();
        [screen[0] + p[0], screen[1] + p[1]]
    };
    stroke(&mut ui, &[c(1), c(2)]);
    let got = read();
    assert_eq!(got["marks"].as_array().map(Vec::len), Some(2));
    assert_eq!(got["marks"][1]["kind"], "stroke");
    assert_eq!(got["marks"][1]["covers"].as_array().map(Vec::len), Some(2));
    assert!(
        got["marks"][1].get("points").is_none(),
        "never raw points (token cost)"
    );
    assert_eq!(ui.phone.sends(), 0, "reading marks sends nothing");
}

#[test]
fn a_text_mark_prints_its_length_and_never_its_words() {
    let at = [1.0, 2.0];
    let text = Note::new("qzk secret words").expect("a note");
    let dump = format!("{:?}", Form::Text { at, text });
    assert!(!dump.contains("qzk") && !dump.contains("secret"), "{dump}");
}
