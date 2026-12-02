//! The approval sheet against the Demo phone: what it shows before Apply, what a write that
//! goes wrong leaves the person, and what the sheet refuses while it is open.

mod common;

use common::Ui;
use tidy_app::demo::DemoPhone;
use tidy_app::sheet::{Sheet, Verdict};
use tidy_sim::Quirks;

fn verdict(ui: &Ui) -> Option<Verdict> {
    match ui.rt.state.sheet() {
        Sheet::Done(f) => Some(f.verdict),
        _ => None,
    }
}

/// The centre of the first icon of page 1 in the draft.
fn first_icon(ui: &Ui) -> [f32; 2] {
    let first = ui.rt.state.draft().pages()[0]
        .tiles()
        .iter()
        .find_map(|t| match t {
            tidy_core::Tile::Icon(i) => Some(i.id().clone()),
            _ => None,
        })
        .expect("an icon on page 1");
    ui.center(&format!("tile-{}", tidy_app::labels::item_key(&first)))
}

/// An apply whose write leaves page 1 in an order nobody asked for: the sheet ends on
/// `NeedsAttention` with a Restore offer.
fn needs_attention() -> Ui {
    let mut ui = Ui::new();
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
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    assert!(ui.has("restore") && ui.has("keep-current"));
    ui
}

fn restore_from_the_toolbar(mut ui: Ui) {
    let original_sends = ui.phone.sends();
    ui.click("restore-offer");
    assert!(ui.has("restore"), "the toolbar entry opens the offer again");
    assert_eq!(ui.phone.sends(), original_sends, "opening it sends nothing");
    ui.click("restore");
    ui.wait("the restore ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::Restored));
    assert_eq!(ui.phone.sends(), original_sends + 1);
    ui.click("done");
    assert!(!ui.has("restore-offer"), "a spent offer leaves the toolbar");
}

#[test]
fn keeping_what_is_on_the_phone_keeps_the_restore_offer() {
    let mut ui = needs_attention();
    ui.click("keep-current");
    assert!(!ui.has("sheet"));
    ui.frames(120);
    assert_eq!(ui.phone.sends(), 1, "no automatic rollback");
    assert!(ui.has("restore-offer"), "a toolbar entry reaches it");
    restore_from_the_toolbar(ui);
}

#[test]
fn escape_on_the_outcome_keeps_the_restore_offer() {
    let mut ui = needs_attention();
    ui.escape();
    ui.frames(120);
    assert_eq!(ui.phone.sends(), 1, "Escape sends nothing");
    assert!(ui.has("restore-offer"), "Escape does not spend the offer");
    restore_from_the_toolbar(ui);
}

#[test]
fn a_later_verified_write_retires_the_offer() {
    let mut ui = needs_attention();
    ui.click("keep-current");
    assert!(ui.has("restore-offer"));
    let icon = first_icon(&ui);
    let dot = ui.center("dot-2");
    ui.drag_to(icon, dot, 30, 0.0);
    ui.drop_at(dot);
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::Verified));
    ui.click("done");
    assert!(
        !ui.has("restore-offer"),
        "the phone moved on from the state the offer was made against"
    );
}

#[test]
fn undo_redo_and_drag_change_nothing_while_review_is_open() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    let lines = ui.change_texts();
    let draft = ui.rt.state.draft().clone();
    let held = first_icon(&ui);
    let dot = ui.center("dot-2");
    ui.click("review");
    ui.key('z', false);
    ui.key('z', true);
    ui.rt.update(|s, _| {
        s.undo();
        s.redo();
        s.revert_all();
    });
    ui.frames(3);
    ui.drag_to(held, dot, 20, 0.0);
    ui.drop_at(dot);
    assert!(matches!(ui.rt.state.sheet(), Sheet::Review(_)));
    assert!(ui.rt.state.carry().is_none(), "no icon was lifted");
    assert_eq!(
        ui.rt.state.draft(),
        &draft,
        "the draft is what was reviewed"
    );
    assert_eq!(ui.rt.state.lines().len(), lines.len());
    assert_eq!(ui.phone.sends(), 0);
}

#[test]
fn apply_twice_sends_once() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    let [x, y] = ui.center("apply");
    ui.rt.pointer_down(x, y);
    ui.rt.frame(0.0);
    ui.rt.pointer_up(x, y);
    ui.rt.pointer_down(x, y);
    ui.rt.pointer_up(x, y);
    ui.rt.update(|s, _| s.apply());
    ui.frames(3);
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::Verified));
    ui.frames(60);
    assert_eq!(ui.phone.sends(), 1);
}

#[test]
fn review_lists_the_warnings_before_apply_and_the_outcome_does_not_repeat_them() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    let mut warnings = Vec::new();
    while let Some(e) = ui.element(&format!("warning-{}", warnings.len())) {
        warnings.push(e.label.unwrap_or_default());
    }
    assert!(
        !warnings.is_empty(),
        "the review shows what validation warns about"
    );
    let apply = ui.element("apply").expect("apply").rect;
    let first = ui.element("warning-0").expect("a warning").rect;
    assert!(first[1] < apply[1], "the warnings sit above Apply");
    assert_eq!(ui.phone.sends(), 0);

    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::Verified));
    let Sheet::Done(f) = ui.rt.state.sheet() else {
        unreachable!()
    };
    for w in &warnings {
        assert!(
            !f.notes.contains(w),
            "the outcome does not bring back a warning the review showed: {w}"
        );
    }
}

#[test]
fn the_outcome_names_where_the_phone_differs_and_the_edits_it_could_not_keep() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    let approved = ui.change_texts();
    drop(ui);
    let ui = needs_attention();
    let first = ui
        .element("difference-0")
        .expect("the sheet lists the places that differ");
    let text = first.label.unwrap_or_default();
    assert!(text.to_lowercase().contains("page"), "{text}");
    assert_ne!(
        ui.change_texts(),
        approved,
        "the phone changed page 1 too, so its edits leave the draft"
    );
    assert!(
        ui.has("lost-0"),
        "edits the reread could not keep are named, not dropped in silence"
    );
}

/// A Demo phone that keeps a write exactly as sent, so a check by exact content can prove it.
fn exact_phone() -> DemoPhone {
    DemoPhone::with_state(tidy_app::demo::seed(), Quirks::ideal())
}

/// An apply whose write lands, and then the phone stops answering: the sheet ends on
/// `Unconfirmed`, and the journal of the write stays open.
fn unconfirmed(phone: DemoPhone) -> Ui {
    let mut ui = Ui::on(phone, false);
    ui.edit(tidy_app::scenes::edited);
    ui.phone.go_silent_after_send();
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::Unconfirmed));
    assert_eq!(ui.phone.sends(), 1);
    ui
}

#[test]
fn check_phone_closes_a_write_tidy_could_not_confirm() {
    let mut ui = unconfirmed(exact_phone());
    ui.phone.speak_again();
    ui.click("check-phone");
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(
        verdict(&ui),
        Some(Verdict::Verified),
        "the write had landed"
    );
    assert!(ui.rt.state.lines().is_empty(), "the phone shows the draft");
    assert_eq!(ui.phone.sends(), 1, "a check never writes");
}

#[test]
fn a_check_of_a_silent_phone_keeps_the_write_open() {
    let mut ui = unconfirmed(DemoPhone::new());
    ui.click("check-phone");
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::Unconfirmed));
    assert!(ui.has("check-phone"), "the person can look again");
    assert_eq!(ui.phone.sends(), 1);
}

#[test]
fn after_an_unconfirmed_write_the_next_write_waits_for_a_check() {
    let mut ui = unconfirmed(exact_phone());
    ui.phone.speak_again();
    ui.click("done");
    assert!(
        ui.has("toolbar-check-phone"),
        "the toolbar offers the check"
    );
    ui.rt.update(|s, _| s.review());
    ui.frames(3);
    assert!(
        !matches!(ui.rt.state.sheet(), Sheet::Review(_)),
        "no review of a new write while the last one is open"
    );
    ui.click("toolbar-check-phone");
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::Verified));
    ui.click("done");
    assert!(!ui.has("toolbar-check-phone"));

    let icon = first_icon(&ui);
    let dot = ui.center("dot-2");
    ui.drag_to(icon, dot, 30, 0.0);
    ui.drop_at(dot);
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::Verified));
    assert_eq!(ui.phone.sends(), 2);
}

#[test]
fn a_check_that_finds_neither_layout_offers_restore_and_writes_nothing() {
    // The iOS 27.2 profile adjusts a write on its own. Live, tidy tolerates that; a check after
    // the fact judges by exact content, so it cannot tell the adjustment from another edit.
    let mut ui = unconfirmed(DemoPhone::new());
    ui.phone.speak_again();
    ui.click("check-phone");
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    assert!(ui.has("restore"), "the person decides");
    assert!(!ui.rt.state.needs_check(), "the write is closed");
    ui.frames(60);
    assert_eq!(ui.phone.sends(), 1, "a check never writes");
}
