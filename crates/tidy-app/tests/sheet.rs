//! The approval sheet against the Demo phone: what it shows before Apply, what a write that
//! goes wrong leaves the person, and what the sheet refuses while it is open.

mod common;

use common::{Ui, on_screen, press, reverse_first_page, swap_first_two, verdict};
use tidy_app::demo::DemoPhone;
use tidy_app::sheet::{Sheet, Verdict};
use tidy_sim::Quirks;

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
    ui.phone.interfere_after_send(reverse_first_page);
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
fn keeping_what_is_on_the_phone_closes_the_offer_and_opens_the_gate() {
    let mut ui = needs_attention();
    assert!(
        !ui.rt.state.can_review(),
        "no new write while the offer waits"
    );
    ui.click("keep-current");
    assert!(!ui.has("sheet"));
    ui.frames(120);
    assert_eq!(ui.phone.sends(), 1, "no automatic rollback");
    assert!(!ui.has("restore-offer"), "the offer is closed");
    assert!(ui.rt.state.can_review(), "the person decided");

    // The journal holds the decision: a check brings no offer back.
    ui.rt.update(|s, _| s.check_phone());
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert!(!ui.has("restore"));
    ui.click("done");
    assert!(!ui.has("restore-offer"));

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
fn escape_on_the_outcome_keeps_the_restore_offer() {
    let mut ui = needs_attention();
    ui.escape();
    ui.frames(120);
    assert_eq!(ui.phone.sends(), 1, "Escape sends nothing");
    assert!(ui.has("restore-offer"), "Escape does not spend the offer");
    restore_from_the_toolbar(ui);
}

#[test]
fn an_open_offer_comes_back_from_the_journal_after_a_check() {
    let mut ui = needs_attention();
    ui.escape();
    ui.rt.update(|s, _| s.check_phone());
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    assert!(ui.has("restore"), "the journal still holds the offer");
    assert!(
        ui.has("difference-0"),
        "the sheet lists the differences again"
    );
    assert_eq!(ui.phone.sends(), 1);
}

/// (f) The sheet showed the phone in another state than the offer's: Restore refuses, even when
/// the phone has meanwhile gone back to the offer's state unseen.
#[test]
fn restore_sends_only_over_the_layout_the_sheet_showed() {
    let mut ui = needs_attention();
    ui.escape();
    let mut seen = None;
    ui.phone.edit(|dev| {
        seen = Some(dev.state().clone());
        swap_first_two(dev);
    });
    ui.rt.update(|s, _| s.check_phone());
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    assert!(
        !ui.has("restore"),
        "no Restore from a sheet that shows another state"
    );
    assert!(
        ui.has("keep-current"),
        "the person can still close the offer"
    );

    // The phone goes back to the offer's state; the editor has not read it.
    let seen = seen.expect("the state the offer showed");
    ui.phone.edit(|dev| *dev.state_mut() = seen);
    ui.rt.update(|s, _| s.restore());
    ui.frames(60);
    assert_eq!(
        ui.phone.sends(),
        1,
        "a Restore never sends over a state the sheet did not show"
    );
    assert!(!matches!(ui.rt.state.sheet(), Sheet::Working(_)));

    // A read that shows the offer's state again binds the sheet to it.
    ui.click("check-phone");
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert!(ui.has("restore"));
    ui.click("restore");
    ui.wait("the restore ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::Restored));
    assert_eq!(ui.phone.sends(), 2);
}

/// A Restore the engine refuses because the phone moved on sends nothing and shows the offer
/// again, from the read made after the refusal.
#[test]
fn a_restore_the_phone_moved_away_from_shows_the_offer_again() {
    let mut ui = needs_attention();
    ui.phone.edit(swap_first_two);
    ui.click("restore");
    ui.wait("the restore ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(ui.phone.sends(), 1, "the engine refused: nothing was sent");
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    assert!(!ui.has("restore"), "the sheet shows the phone as it is now");
    assert!(ui.has("keep-current"));
}

/// A window whose first read matches and whose second does not: the write needs a person, and
/// no new write starts until they decide.
#[test]
fn a_mixed_readback_closes_the_apply_gate() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    ui.phone.interfere_after_send_reads(1, reverse_first_page);
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    assert!(!ui.rt.state.can_review());
    ui.escape();
    ui.edit(tidy_app::state::Tidy::review);
    assert!(
        matches!(ui.rt.state.sheet(), Sheet::Closed),
        "no review while the write needs a decision"
    );
    let review = ui.element("review").expect("the review button");
    assert!(!review.focusable, "the toolbar keeps Review off");
    assert_eq!(ui.phone.sends(), 1);
}

/// A window with a mismatch and a failed read: the journal stays open, so there is no offer yet.
/// The gate closes on Check Phone, and the check makes the offer.
#[test]
fn a_changed_write_whose_journal_stays_open_asks_for_a_check() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    ui.phone.interfere_after_send(reverse_first_page);
    ui.phone.fail_read_after_send(2);
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    assert!(ui.rt.state.needs_check(), "the gate is closed");
    assert!(!ui.has("restore"), "no offer from a pending journal");
    assert!(ui.has("check-phone"));
    ui.click("check-phone");
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    assert!(ui.has("restore"), "the closed journal holds the offer");
    assert!(!ui.rt.state.can_review());
    assert_eq!(ui.phone.sends(), 1);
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
    ui.until_armed();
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

/// The review names what the write may change unseen next to Apply, and no warning repeats it;
/// the outcome does not bring back what the review said.
#[test]
fn review_lists_the_warnings_before_apply_and_the_outcome_does_not_repeat_them() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    let mut warnings = Vec::new();
    while let Some(e) = ui.element(&format!("warning-{}", warnings.len())) {
        warnings.push(e.label.unwrap_or_default());
    }
    let mut also = Vec::new();
    while let Some(e) = ui.element(&format!("unchecked-{}", also.len())) {
        also.push(e.label.unwrap_or_default());
    }
    assert!(
        !also.is_empty(),
        "the review names what the write may change"
    );
    for w in &warnings {
        assert!(
            !w.contains("close up") && !w.contains("which widget"),
            "a warning repeats a line next to Apply: {w}"
        );
    }
    let apply = ui.element("apply").expect("apply").rect;
    let first = ui.element("unchecked-0").expect("a line").rect;
    assert!(first[1] < apply[1], "the lines sit above Apply");
    assert_eq!(ui.phone.sends(), 0);

    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::Verified));
    let Sheet::Done(f) = ui.rt.state.sheet() else {
        unreachable!()
    };
    for w in warnings.iter().chain(&also) {
        assert!(
            !f.notes.contains(w),
            "the outcome does not bring back a line the review showed: {w}"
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

/// (c) Recovery's reads say the write landed, then the check's own read shows the phone
/// changed: the sheet never shows Verified from the older reads.
#[test]
fn check_phone_judges_by_its_latest_read() {
    let mut ui = unconfirmed(exact_phone());
    ui.phone.speak_again();
    // Recovery reads the window (two reads), then the check reads once more.
    ui.phone.interfere_after_reads(2, swap_first_two);
    ui.click("check-phone");
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_ne!(
        verdict(&ui),
        Some(Verdict::Verified),
        "a later, different read wins over the window's"
    );
    assert_eq!(verdict(&ui), Some(Verdict::MovedOn));
    assert!(!ui.rt.state.needs_check(), "the write is closed");
    assert_eq!(ui.phone.sends(), 1, "a check never writes");
}

#[test]
fn a_long_list_of_refusals_scrolls_and_keeps_cancel_on_screen() {
    let mut ui = Ui::on(common::phone_missing_apps(), false);
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    ui.settle();
    let Sheet::Review(r) = ui.rt.state.sheet() else {
        panic!("the review is open");
    };
    let problems = r.problems.len();
    assert!(problems > 12, "a long list: {problems}");
    assert!(ui.has(&format!("problem-{}", problems - 1)));
    assert!(on_screen(&ui, "cancel"), "Cancel stays in the window");
    assert!(on_screen(&ui, "apply"), "Apply stays in the window");
    let body = ui.element("review-body").expect("the scrolling part").rect;
    let cancel = ui.element("cancel").expect("cancel").rect;
    assert!(
        body[1] + body[3] <= cancel[1],
        "the list ends above the buttons"
    );
    ui.click("cancel");
    assert!(!ui.has("sheet"), "Cancel works");
    assert_eq!(ui.phone.sends(), 0);
}

#[test]
fn the_overflow_row_shows_the_rest_of_a_long_list() {
    let mut ui = Ui::new();
    ui.edit(|s| common::move_many(s, 10));
    ui.phone.interfere_after_send(reverse_first_page);
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    ui.settle();
    let Sheet::Done(f) = ui.rt.state.sheet() else {
        unreachable!()
    };
    let (key, n) = if f.differences.len() > 6 {
        ("difference", f.differences.len())
    } else {
        ("lost", f.lost.len())
    };
    assert!(n > 6, "a list past six lines");
    assert!(ui.has(&format!("{key}-5")));
    assert!(
        !ui.has(&format!("{key}-6")),
        "past six lines the rest waits"
    );
    let more = ui
        .element(&format!("{key}-more"))
        .expect("the overflow row");
    assert_eq!(more.role, "button");
    assert_eq!(
        more.label.as_deref(),
        Some(format!("Show {} More", n - 6).as_str())
    );
    ui.click(&format!("{key}-more"));
    ui.settle();
    assert!(ui.has(&format!("{key}-{}", n - 1)), "every line shows");
    assert!(!ui.has(&format!("{key}-more")));
    assert!(
        on_screen(&ui, "keep-current"),
        "the buttons stay in the window"
    );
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

#[test]
fn restore_is_never_the_most_prominent_control() {
    let mut ui = needs_attention();
    let fill = |ui: &Ui, key: &str| ui.element(key).expect(key).fill;
    assert_eq!(
        fill(&ui, "restore"),
        fill(&ui, "keep-current"),
        "Restore and Keep share the plain look: neither is the default"
    );
    ui.escape();
    assert!(
        fill(&ui, "restore-offer").a < 0.01,
        "the toolbar's way back to the offer is borderless"
    );
    ui.click("restore-offer");
    ui.click("keep-current");
    ui.frames(60);
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    assert_ne!(
        fill(&ui, "apply"),
        fill(&ui, "cancel"),
        "Apply stays the primary button"
    );
}

/// P1-1 (r6): a send counts only once its sheet has shown the button and what the send also
/// does. In the smallest window, with a hidden page and 23 changes, Return right after Review
/// Changes, before any frame draws the sheet, sends nothing; nor do Return and a click on Apply
/// while the sheet fades in. Once Apply and its lines show whole, Return sends once.
#[test]
fn apply_waits_until_the_review_has_shown() {
    let phone = DemoPhone::new();
    phone.edit(|d| d.state_mut().pages[1].hidden = true);
    let mut ui = Ui::sized(
        phone,
        false,
        1.0,
        common::instant(),
        tidy_app::view::MIN_WINDOW,
    );
    common::long_draft(&mut ui, 23);
    press(&mut ui, "review");
    common::press_return(&mut ui);
    ui.rt.frame(1.0 / 60.0);
    assert!(matches!(ui.rt.state.sheet(), Sheet::Review(_)));
    let mut while_fading = 0;
    for _ in 0..6 {
        if ui.element("apply").is_some_and(|e| e.opacity < 0.99) {
            while_fading += 1;
        }
        common::press_return(&mut ui);
        ui.rt.frame(1.0 / 60.0);
        if ui.has("apply") {
            press(&mut ui, "apply");
        }
        ui.rt.frame(1.0 / 60.0);
    }
    assert!(while_fading > 0, "the presses ran while Apply faded in");
    ui.frames(3);
    assert!(
        matches!(ui.rt.state.sheet(), Sheet::Review(_)),
        "no send starts before the sheet has shown"
    );
    assert_eq!(ui.phone.sends(), 0);

    ui.settle();
    assert!(ui.fully_visible("apply") && ui.fully_visible("unchecked-0"));
    common::press_return(&mut ui);
    ui.frames(3);
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(ui.phone.sends(), 1);
}

/// P1-1 (r6), Restore: the offer's Restore counts only once the offer has shown, in the frame
/// it first draws or while it fades in.
#[test]
fn restore_waits_until_the_offer_has_shown() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    ui.phone.interfere_after_send(reverse_first_page);
    ui.click("review");
    ui.click("apply");
    let t0 = std::time::Instant::now();
    while !matches!(ui.rt.state.sheet(), Sheet::Done(_)) {
        assert!(t0.elapsed().as_secs() < 30, "timed out: the apply ends");
        ui.rt.frame(1.0 / 60.0);
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    ui.rt.update(|s, _| s.restore());
    for _ in 0..6 {
        ui.rt.frame(1.0 / 60.0);
        if ui.has("restore") {
            press(&mut ui, "restore");
        }
    }
    ui.frames(3);
    assert!(
        !matches!(ui.rt.state.sheet(), Sheet::Working(_)),
        "no Restore starts before the offer has shown"
    );
    assert_eq!(ui.phone.sends(), 1);

    ui.click("restore");
    ui.wait("the restore ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(ui.phone.sends(), 2);
}

/// P1-3 (r6): a Restore the engine refuses keeps each edit made since the offer as its own undo
/// step. Not Now on the offer, two dock icons moved to page 3 one at a time, the phone's page 1
/// changes, Restore (refused, nothing sent): the first Undo takes back the second move only.
#[test]
fn a_refused_restore_keeps_each_undo_step() {
    let mut ui = needs_attention();
    ui.click("not-now");
    let before = ui.rt.state.draft().clone();
    let mut first = None;
    let mut second = None;
    ui.edit(|t| first = common::dock_icon_to_page_3(t));
    ui.edit(|t| second = common::dock_icon_to_page_3(t));
    let (first, second) = (first.unwrap(), second.unwrap());
    ui.click("restore-offer");
    ui.phone.edit(swap_first_two);
    ui.click("restore");
    ui.wait("the restore ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(ui.phone.sends(), 1, "the engine refused: nothing was sent");
    let lost = match ui.rt.state.sheet() {
        Sheet::Done(f) => f.lost.clone(),
        _ => Vec::new(),
    };
    assert!(lost.is_empty(), "{lost:?}");
    ui.edit(tidy_app::state::Tidy::close_sheet);
    undo_twice_back_to(&mut ui, &first, &second, &before);
}

/// P1-3 (r6), Check Phone: the same shared re-read keeps each undo step.
#[test]
fn check_phone_keeps_each_undo_step() {
    let mut ui = Ui::new();
    let before = ui.rt.state.draft().clone();
    let mut first = None;
    let mut second = None;
    ui.edit(|t| first = common::dock_icon_to_page_3(t));
    ui.edit(|t| second = common::dock_icon_to_page_3(t));
    let (first, second) = (first.unwrap(), second.unwrap());
    ui.phone.edit(swap_first_two);
    ui.edit(tidy_app::state::Tidy::check_phone);
    ui.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    ui.edit(tidy_app::state::Tidy::close_sheet);
    undo_twice_back_to(&mut ui, &first, &second, &before);
}

/// Undo once: only `second` is back in the dock. Undo again: both are, and the dock and page 3
/// are as in `before`.
fn undo_twice_back_to(
    ui: &mut Ui,
    first: &tidy_core::ItemId,
    second: &tidy_core::ItemId,
    before: &tidy_core::Layout,
) {
    assert!(!common::in_dock(&ui.rt.state, first) && !common::in_dock(&ui.rt.state, second));
    ui.key('z', false);
    assert!(
        common::in_dock(&ui.rt.state, second) && !common::in_dock(&ui.rt.state, first),
        "one Undo takes back the second move only"
    );
    ui.key('z', false);
    assert!(common::in_dock(&ui.rt.state, first) && common::in_dock(&ui.rt.state, second));
    let draft = ui.rt.state.draft();
    assert_eq!(draft.dock(), before.dock());
    assert_eq!(draft.pages()[2].tiles(), before.pages()[2].tiles());
}
