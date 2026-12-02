//! Review r3 of PR 16: a decision binds what the editor showed, grid included, and a result
//! sheet keeps what the write did apart from what the phone shows now.

mod common;

use common::{
    Ui, exact_phone, first_dock_icon, headline, needs_attention, page_of, reverse_first_page,
    set_columns, swap_first_two, unconfirmed, verdict,
};
use tidy_app::labels::item_key;
use tidy_app::sheet::{Sheet, Verdict};

fn done(ui: &mut Ui, what: &str) {
    ui.wait(what, |s| matches!(s.sheet(), Sheet::Done(_)));
}

/// P1-1: the offer showed the phone on 4 columns; the phone goes to 5 columns with the same
/// icon lists. That is another layout: Restore sends nothing.
#[test]
fn restore_refuses_a_grid_the_sheet_did_not_show() {
    let mut ui = needs_attention();
    ui.phone.edit(|d| set_columns(d, 5));
    ui.click("restore");
    done(&mut ui, "the restore ends");
    assert_eq!(ui.phone.sends(), 1, "a grid-only change is another layout");
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    assert!(!ui.has("restore"), "the sheet shows the phone as it is now");
}

/// P1-2: recovery's two reads match the target on 4 columns, then the phone goes to 5 columns
/// before the check's own read. The write is history, not the phone's state.
#[test]
fn check_phone_counts_a_grid_change_as_another_layout() {
    let mut ui = unconfirmed(exact_phone());
    ui.phone.speak_again();
    ui.phone.interfere_after_reads(2, |d| set_columns(d, 5));
    ui.click("check-phone");
    done(&mut ui, "the check ends");
    assert_eq!(verdict(&ui), Some(Verdict::MovedOn));
    assert!(!headline(&ui).contains("landed"), "{}", headline(&ui));
    assert_eq!(ui.phone.sends(), 1);
}

/// P1-3: both Restore readbacks match the backup, then two icons swap before the app's own
/// read. The sheet says the Restore landed and that the phone shows something else now.
#[test]
fn a_restore_the_phone_moved_from_before_the_next_read_is_not_current() {
    let mut ui = needs_attention();
    ui.phone.interfere_after_send_reads(2, swap_first_two);
    ui.click("restore");
    done(&mut ui, "the restore ends");
    assert_eq!(ui.phone.sends(), 2);
    assert_eq!(verdict(&ui), Some(Verdict::MovedOn));
    assert!(!headline(&ui).contains("restored"), "{}", headline(&ui));
    let result = ui.element("fact-result").expect("what the Restore did");
    let latest = ui.element("fact-latest").expect("what the phone shows now");
    assert!(
        result.label.unwrap_or_default().contains("backup"),
        "the result names the backup"
    );
    assert!(
        latest.label.unwrap_or_default().contains("different"),
        "the latest read differs"
    );
}

/// P1-4: a Restore the engine refuses keeps the edits made after the offer, and their undo.
#[test]
fn a_refused_restore_keeps_the_draft_edits() {
    let mut ui = needs_attention();
    ui.escape();
    let item = first_dock_icon(&ui.rt.state);
    let from = ui.center(&format!("tile-{}", item_key(&item)));
    let dot = ui.center("dot-2");
    ui.drag_to(from, dot, 30, 0.0);
    ui.drop_at(dot);
    assert_eq!(page_of(&ui.rt.state, &item), Some(2), "the drag moved it");
    ui.click("restore-offer");
    assert!(ui.has("restore"));
    ui.phone.edit(swap_first_two);
    ui.click("restore");
    done(&mut ui, "the restore ends");
    assert_eq!(ui.phone.sends(), 1, "the engine refused");
    assert_eq!(
        page_of(&ui.rt.state, &item),
        Some(2),
        "the edit survives the refusal"
    );
    assert!(ui.rt.state.can_undo(), "and so does its undo");
}

/// P2-1: a Restore whose own journal stays pending leaves the offer's choices closed until
/// Check Phone: Keep does nothing, and no review opens.
#[test]
fn a_restore_whose_journal_stays_open_closes_the_offer_choices() {
    let mut ui = needs_attention();
    ui.phone.interfere_after_send(reverse_first_page);
    ui.phone.fail_read_after_send(2);
    ui.click("restore");
    done(&mut ui, "the restore ends");
    assert_eq!(ui.phone.sends(), 2);
    assert!(ui.rt.state.needs_check(), "the Restore's journal is open");
    assert!(!ui.has("keep-current"), "no Keep while the journal is open");
    assert!(!ui.has("restore"), "no Restore while the journal is open");
    assert!(ui.has("check-phone"));
    ui.edit(tidy_app::state::Tidy::keep);
    ui.frames(60);
    assert!(!ui.rt.state.can_review(), "Keep reopens nothing");
    assert_eq!(ui.phone.sends(), 2);
}

/// P2-2: the check's own read fails. The write closed; what the phone shows now is not known.
#[test]
fn a_check_whose_own_read_fails_says_the_phone_is_unconfirmed() {
    let mut ui = unconfirmed(exact_phone());
    ui.phone.speak_again();
    // Recovery reads twice; the check's own read is the third.
    ui.phone.fail_read(3);
    ui.click("check-phone");
    done(&mut ui, "the check ends");
    assert_eq!(verdict(&ui), Some(Verdict::Unconfirmed));
    assert!(
        !headline(&ui).contains("changed after"),
        "{}",
        headline(&ui)
    );
    assert_eq!(ui.phone.sends(), 1);
}

/// P2-3: the first read after the send shows a state nobody wrote, the last one shows the
/// approved layout. The sheet says what each read showed, and never that the phone shows
/// neither layout.
#[test]
fn a_window_that_ends_on_the_target_describes_its_reads() {
    let mut ui = Ui::on(exact_phone(), false);
    ui.edit(tidy_app::scenes::edited);
    ui.phone.interfere_after_send(swap_first_two);
    ui.phone.interfere_after_send_reads(1, swap_first_two);
    ui.click("review");
    ui.click("apply");
    done(&mut ui, "the apply ends");
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    let Sheet::Done(f) = ui.rt.state.sheet() else {
        unreachable!()
    };
    let history = f.notes.first().cloned().unwrap_or_default();
    assert!(
        history.contains("read 1 showed a Home Screen that is neither")
            && history.contains("read 2 showed your new layout"),
        "{history}"
    );
    assert!(
        !headline(&ui).contains("shows neither"),
        "{}",
        headline(&ui)
    );
    assert!(
        f.differences.is_empty(),
        "the last read is the approved layout: {:?}",
        f.differences
    );
    let note = f.differences_note.clone().unwrap_or_default();
    assert!(note.contains("shows the layout you approved"), "{note}");
    assert!(ui.has("restore"), "the person still decides");
}

/// Visual: the white label of Apply reads at 4.5:1 or more on its fill, light and dark.
#[test]
fn apply_reads_at_four_and_a_half_to_one() {
    for dark in [false, true] {
        let mut ui = Ui::on(tidy_app::demo::DemoPhone::new(), dark);
        ui.edit(tidy_app::scenes::edited);
        ui.click("review");
        ui.settle();
        let fill = ui.element("apply").expect("apply").fill;
        let contrast = 1.05 / (fill.luminance() + 0.05);
        assert!(contrast >= 4.5, "dark {dark}: {contrast:.2}:1");
    }
}

/// Visual: a refused review says how many problems block Apply, above the list.
#[test]
fn a_refused_review_counts_its_blockers_above_the_list() {
    let mut ui = Ui::on(common::phone_missing_apps(), false);
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    ui.settle();
    let Sheet::Review(r) = ui.rt.state.sheet() else {
        panic!("the review is open");
    };
    let n = r.problems.len();
    let summary = ui.element("problems-summary").expect("the summary");
    assert_eq!(
        summary.label.as_deref(),
        Some(format!("{n} problems block Apply").as_str())
    );
    let first = ui.element("problem-0").expect("the first problem").rect;
    assert!(
        summary.rect[1] < first[1],
        "the summary sits above the list"
    );
}

/// Visual: both kinds of offer sheet have a neutral Not Now that closes the sheet and keeps
/// the offer.
#[test]
fn both_offer_sheets_have_not_now() {
    let mut ui = needs_attention();
    let fill = |ui: &Ui, key: &str| ui.element(key).expect(key).fill;
    assert!(ui.has("not-now"), "the offer over the state it showed");
    assert_eq!(fill(&ui, "not-now"), fill(&ui, "keep-current"), "plain");
    ui.click("not-now");
    assert!(!ui.has("sheet"));
    assert!(ui.has("restore-offer"), "the offer stays");

    ui.phone.edit(swap_first_two);
    ui.rt.update(|s, _| s.check_phone());
    done(&mut ui, "the check ends");
    assert!(!ui.has("restore"), "the phone moved on");
    assert!(ui.has("not-now"), "the offer over another state");
    ui.click("not-now");
    assert!(!ui.has("sheet"));
    assert!(ui.has("restore-offer"));
    assert_eq!(ui.phone.sends(), 1);
}

/// Untested in round 2: Keep could not be recorded (another writer holds the lock). The app
/// asks for Check Phone, and the check brings the offer back.
#[test]
fn a_keep_that_is_not_recorded_asks_for_check_phone() {
    use tidy_core::Device as _;
    use tidy_engine::Locks as _;
    let mut ui = needs_attention();
    let udid = ui.phone.info().udid.clone();
    let lock = ui.store.try_lock(&udid).expect("the store").expect("free");
    ui.click("keep-current");
    ui.wait("the keep ends", tidy_app::state::Tidy::needs_check);
    assert!(
        ui.rt
            .state
            .notice()
            .is_some_and(|n| n.contains("Check Phone")),
        "{:?}",
        ui.rt.state.notice()
    );
    assert!(!ui.rt.state.can_review());
    drop(lock);
    ui.click("toolbar-check-phone");
    done(&mut ui, "the check ends");
    assert!(ui.has("restore"), "the journal still holds the offer");
    assert_eq!(ui.phone.sends(), 1);
}
