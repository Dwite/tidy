//! The editor, driven headless: element-tree assertions (keys and rects) on a window with no
//! display. The Demo phone is the fake SpringBoard of `tidy-sim`; nothing here touches a real
//! phone.

mod common;

use common::Ui;
use tidy_app::sheet::{Sheet, Verdict};
use tidy_app::view::world::page_order;

fn sheet_verdict(ui: &Ui) -> Option<Verdict> {
    match ui.rt.state.sheet() {
        Sheet::Done(f) => Some(f.verdict),
        _ => None,
    }
}

#[test]
fn the_editor_draws_the_phone_its_pages_and_an_empty_change_list() {
    let ui = Ui::new();
    for key in [
        "sidebar",
        "toolbar",
        "phone",
        "screen",
        "dock",
        "inspector",
        "changes-empty",
    ] {
        assert!(ui.has(key), "missing {key}");
    }
    let screen = ui.element("screen").expect("screen").rect;
    assert!(
        (screen[2] / screen[3] - 393.0 / 852.0).abs() < 0.01,
        "the screen keeps a 393 x 852 pt iPhone's proportions"
    );
    let notes = ui.button("Notes 2").expect("an app on page 1");
    assert!(
        notes.rect[0] > screen[0] && notes.rect[1] > screen[1],
        "icons sit inside the screen"
    );
    assert!(ui.button("Calls").is_some(), "the dock shows its apps");
    for i in 0..4 {
        assert!(ui.has(&format!("dot-{i}")), "a switcher dot per page");
    }
    assert!(ui.has("dot-new"), "a plus dot adds a page");
    assert!(ui.button("Review Changes").is_none() || !ui.rt.state.can_undo());
    assert_eq!(ui.rt.state.lines().len(), 0);
    assert_eq!(ui.rt.state.device_name(), "Demo iPhone");
}

#[test]
fn dragging_an_icon_moves_it_and_the_change_list_says_so() {
    let mut ui = Ui::new();
    let notes = ui.center_of("Notes 2");
    let maps = ui.center_of("Maps Atlas");
    let before = (ui.center_of("Notes 2")[0], ui.center_of("Maps Atlas")[0]);
    assert!(before.0 < before.1);

    ui.drag_to(notes, maps, 24, 0.0);
    assert!(ui.rt.state.carry().is_some(), "the icon is held mid-drag");
    assert!(ui.has("ghost"), "an empty place marks where it would land");
    assert!(
        ui.rt.live_only_events() > 0,
        "moves inside one cell skip the view"
    );
    let held = ui.center("tile-app.tidy.demo.notes-2");
    assert!(
        (held[0] - maps[0]).abs() < 12.0 && (held[1] - maps[1]).abs() < 30.0,
        "the held tile follows the pointer: {held:?} vs {maps:?}"
    );
    ui.drop_at(maps);

    assert!(ui.rt.state.carry().is_none());
    assert!(
        ui.center_of("Notes 2")[0] > ui.center_of("Maps Atlas")[0],
        "Notes 2 now sits to the right of Maps Atlas"
    );
    let texts = ui.change_texts();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(
        texts[0].starts_with("Move \u{201c}Notes 2\u{201d} to position ")
            && texts[0].ends_with(" on Page 1"),
        "{texts:?}"
    );
    assert!(ui.has("changes-count"));
    assert!(ui.rt.state.can_undo());
    assert!(!ui.has("ghost"));
}

#[test]
fn dropping_on_a_page_dot_moves_an_icon_to_that_page() {
    let mut ui = Ui::new();
    let notes = ui.center_of("Notes 2");
    let dot = ui.center("dot-2");
    ui.drag_to(notes, dot, 30, 0.0);
    assert_eq!(
        ui.element("dot-2").map(|_| ()),
        Some(()),
        "the dot stays under the pointer"
    );
    ui.drop_at(dot);
    let texts = ui.change_texts();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert_eq!(
        texts[0], "Move \u{201c}Notes 2\u{201d} to position 19 on Page 3",
        "a human place, in curly quotes"
    );
    assert_eq!(
        ui.rt.state.lines()[0].detail.as_deref(),
        Some("From position 1 on Page 1"),
        "the caption says where it came from, not the verb again"
    );
    let third = page_order(ui.rt.state.draft(), 2);
    assert_eq!(third.len(), 19);
}

#[test]
fn a_page_with_a_widget_refuses_a_drop_and_says_why() {
    let mut ui = Ui::new();
    let notes = ui.center_of("Notes 2");
    let dot = ui.center("dot-1");
    ui.drag_to(notes, dot, 20, 0.0);
    ui.drop_at(dot);
    assert!(ui.rt.state.lines().is_empty(), "nothing changed");
    let notice = ui.rt.state.notice().expect("a notice explains the refusal");
    assert!(notice.contains("widget"), "{notice}");
    assert!(ui.has("notice"));
}

#[test]
fn resting_on_an_icon_makes_a_folder_and_a_quick_pass_only_reorders() {
    let mut ui = Ui::new();
    let notes = ui.center_of("Notes 2");
    let calendar = ui.center_of("Calendar Pro");
    ui.drag_to(notes, calendar, 20, 0.0);
    ui.drop_at(calendar);
    assert!(
        ui.change_texts()
            .iter()
            .all(|t| !t.contains("Create folder")),
        "dropping without resting makes no folder: {:?}",
        ui.change_texts()
    );

    let mut ui = Ui::new();
    let notes = ui.center_of("Notes 2");
    let calendar = ui.center_of("Calendar Pro");
    ui.drag_to(notes, calendar, 20, 0.8);
    ui.drop_at(calendar);
    let texts = ui.change_texts();
    assert!(
        texts.iter().any(|t| t.starts_with("Create folder")),
        "resting 0.8 s over an icon merges: {texts:?}"
    );
}

#[test]
fn undo_and_redo_keys_step_through_the_edits() {
    let mut ui = Ui::new();
    let notes = ui.center_of("Notes 2");
    let maps = ui.center_of("Maps Atlas");
    ui.drag_to(notes, maps, 12, 0.0);
    ui.drop_at(maps);
    assert_eq!(ui.change_texts().len(), 1);
    ui.key('z', false);
    assert!(ui.change_texts().is_empty(), "Cmd-Z takes the move back");
    assert!(ui.has("changes-empty"));
    ui.key('z', true);
    assert_eq!(ui.change_texts().len(), 1, "Shift-Cmd-Z does it again");
}

#[test]
fn the_approval_sheet_applies_to_the_demo_phone_and_shows_verified() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    let n = ui.change_texts().len();
    assert!(n >= 3, "three edits make at least three changes: {n}");
    assert!(!ui.has("sheet"));
    ui.click("review");
    assert!(ui.has("sheet") && ui.has("apply") && ui.has("cancel"));
    assert!(matches!(ui.rt.state.sheet(), Sheet::Review(_)));
    assert_eq!(ui.phone.sends(), 0, "nothing is sent before Apply");

    ui.click("apply");
    assert!(
        matches!(ui.rt.state.sheet(), Sheet::Working(_)) || sheet_verdict(&ui).is_some(),
        "the sheet shows progress or the end"
    );
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(sheet_verdict(&ui), Some(Verdict::Verified));
    assert!(ui.has("outcome"));
    assert!(!ui.has("restore"), "a verified write offers no restore");
    assert_eq!(ui.phone.sends(), 1);
    assert!(
        ui.rt.state.lines().is_empty(),
        "the phone now shows the draft"
    );

    ui.click("done");
    assert!(!ui.has("sheet"));
}

#[test]
fn cancel_sends_nothing() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    ui.click("cancel");
    assert!(!ui.has("sheet"));
    assert_eq!(ui.phone.sends(), 0);
    assert!(!ui.rt.state.lines().is_empty(), "the edits stay");
}

#[test]
fn a_write_that_leaves_the_phone_changed_offers_restore_and_waits_for_a_click() {
    let mut ui = Ui::new();
    let original = ui.phone.page_ids();
    ui.edit(tidy_app::scenes::edited);
    ui.phone.interfere_after_send(|dev| {
        if let Some(page) = dev.state_mut().pages.get_mut(0) {
            page.slots.reverse();
            for (i, slot) in page.slots.iter_mut().enumerate() {
                slot.cell = u8::try_from(i).unwrap_or(0);
            }
        }
    });
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(sheet_verdict(&ui), Some(Verdict::NeedsAttention));
    assert!(ui.has("restore"), "a Restore button needs a click");
    assert!(ui.has("keep-current"));

    ui.frames(120);
    assert_eq!(ui.phone.sends(), 1, "no automatic rollback");
    assert_ne!(
        ui.phone.page_ids(),
        original,
        "the phone still holds what the write left"
    );

    ui.click("restore");
    ui.wait("the restore ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(sheet_verdict(&ui), Some(Verdict::Restored));
    assert_eq!(ui.phone.sends(), 2);
    assert_eq!(
        ui.phone.page_ids(),
        original,
        "the backup is back on the phone"
    );
    assert!(!ui.has("restore"));
}

#[test]
fn a_write_that_never_lands_ends_not_applied_and_keeps_the_edits() {
    let mut ui = Ui::new();
    let original = ui.phone.page_ids();
    ui.edit(tidy_app::scenes::edited);
    let lines = ui.change_texts();
    ui.phone.lose_next_send();
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(sheet_verdict(&ui), Some(Verdict::NotApplied));
    assert_eq!(ui.phone.page_ids(), original);
    ui.click("done");
    assert_eq!(ui.change_texts(), lines, "the edits are still the draft");
}

#[test]
fn page_dots_and_arrow_keys_turn_the_page() {
    let mut ui = Ui::new();
    assert_eq!(ui.rt.state.page(), 0);
    ui.click("dot-2");
    assert_eq!(ui.rt.state.page(), 2);
    ui.settle();
    assert!(ui.button("Budget Bee").is_some());
    let screen = ui.element("screen").expect("screen").rect;
    let bee = ui.center_of("Budget Bee");
    assert!(
        bee[0] > screen[0] && bee[0] < screen[0] + screen[2],
        "page 3 slid into view"
    );
    assert!(ui.element("page-row-2").is_some());
}

#[test]
fn a_drag_runs_the_aim_once_per_cell_not_per_frame() {
    let mut ui = Ui::new();
    let notes = ui.center_of("Notes 2");
    let maps = ui.center_of("Maps Atlas");
    // Lift, then wander for 120 frames inside the cell of Maps Atlas, never on its icon.
    ui.drag_to(notes, [maps[0], maps[1] + 22.0], 12, 0.0);
    let before = ui.rt.state.aims();
    for i in 0..120u16 {
        let dx = f32::from(i % 20) - 10.0;
        ui.rt.pointer_move(maps[0] + dx, maps[1] + 22.0);
        ui.rt.frame(1.0 / 120.0);
    }
    let inside = ui.rt.state.aims() - before;
    assert!(inside <= 1, "120 frames in one cell aimed {inside} times");
    ui.drop_at([maps[0], maps[1] + 22.0]);
    assert_eq!(ui.change_texts().len(), 1, "the drop still lands");
}

#[test]
fn an_arrow_key_during_a_drag_aims_at_the_page_it_turns_to() {
    let mut ui = Ui::new();
    let notes = ui.center_of("Notes 2");
    let maps = ui.center_of("Maps Atlas");
    let spot = [maps[0], maps[1] + 22.0];
    ui.drag_to(notes, spot, 12, 0.0);
    let on_first = ui
        .rt
        .state
        .carry()
        .and_then(|c| c.target.clone())
        .expect("aimed at page 1");
    ui.arrow(rune::Key::Right);
    ui.arrow(rune::Key::Right);
    assert_eq!(ui.rt.state.page(), 2);
    let carry = ui.rt.state.carry().expect("still held");
    assert_ne!(
        carry.target.as_ref(),
        Some(&on_first),
        "the aim of page 1 does not survive the turn"
    );
    ui.drop_at(spot);
    let held = ui.rt.state.draft().pages()[2].tiles().iter().any(|t| {
        matches!(t, tidy_core::Tile::Icon(i)
                if tidy_app::state::label_of(&ui.rt.state, i) == "Notes 2")
    });
    assert!(held, "the icon lands on the page the person turned to");
}

#[test]
fn small_captions_use_the_secondary_label_colour_in_dark_mode() {
    let mut ui = common::Ui::on(tidy_app::demo::DemoPhone::new(), true);
    ui.edit(tidy_app::scenes::edited);
    ui.settle();
    let faint: Vec<String> = ui
        .rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.text_style.as_ref().is_some_and(|s| s.size <= 11.0))
        .filter(|e| e.text_color.is_some_and(|c| c.a < 0.6))
        .map(|e| e.text.unwrap_or_default())
        .collect();
    assert!(
        faint.is_empty(),
        "11-pt text in a tertiary colour: {faint:?}"
    );
}
