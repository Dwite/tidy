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
    assert_ne!(
        f.differences.len(),
        0,
        "the offer lists what Restore Backup changes back"
    );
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

/// Visual (r6 P2): a refused review counts its blockers in the fixed footer, next to the
/// disabled Apply, so the count shows whole at the smallest window with 23 changes.
#[test]
fn a_refused_review_counts_its_blockers_next_to_apply() {
    let mut ui = Ui::sized(
        common::phone_missing_apps(),
        false,
        1.0,
        common::instant(),
        tidy_app::view::MIN_WINDOW,
    );
    common::long_draft(&mut ui, 23);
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
    assert!(ui.fully_visible("problems-summary"), "{:?}", summary.rect);
    let apply = ui.element("apply").expect("Apply").rect;
    let (top, bottom) = (summary.rect[1], summary.rect[1] + summary.rect[3]);
    assert!(
        top < apply[1] + apply[3] && apply[1] < bottom && summary.rect[0] < apply[0],
        "the count sits on Apply's row, left of it: {:?} / {apply:?}",
        summary.rect
    );
}

/// Visual (r6 P2): a Restore offer lists the moves Restore Backup makes, from what the phone
/// shows now to the backup, not the moves toward the approved draft.
#[test]
fn a_restore_offer_lists_the_moves_back_to_the_backup() {
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    let backup = ui.rt.state.base().clone();
    ui.phone.interfere_after_send(reverse_first_page);
    ui.click("review");
    ui.click("apply");
    done(&mut ui, "the apply ends");
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    let state = &ui.rt.state;
    let want: Vec<String> = tidy_app::changes::lines(state.base(), &backup, state.names())
        .into_iter()
        .map(|l| l.text)
        .collect();
    assert_ne!(want.len(), 0, "Restore Backup moves something");
    let Sheet::Done(f) = state.sheet() else {
        unreachable!()
    };
    assert_eq!(f.differences[..want.len()], want[..]);
    ui.settle();
    let words = drawn_words(&ui);
    assert!(
        words.contains("restore backup would make these changes:"),
        "{words}"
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

// ---- review r4 ----------------------------------------------------------------------------

/// Every label of the window and the ended sheet's words, in lower case.
fn words(ui: &Ui) -> String {
    let mut out: Vec<String> = ui
        .rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.label)
        .collect();
    if let Sheet::Done(f) = ui.rt.state.sheet() {
        out.extend([f.title.clone(), f.detail.clone()]);
        out.extend(f.notes.iter().cloned());
        out.extend(f.latest.iter().cloned());
    }
    out.join("\n").to_lowercase()
}

/// The phone hides page `i` (from 0): a read shows it as before.
fn hide_page(i: usize) -> impl FnOnce(&mut tidy_sim::SimDevice) {
    move |d| d.state_mut().pages[i].hidden = true
}

/// The page that holds the lone widget stack moves it from its first cell to cell 4: a read
/// shows the same list.
fn move_stack(d: &mut tidy_sim::SimDevice) {
    let page = d
        .state_mut()
        .pages
        .iter_mut()
        .find(|p| {
            p.slots.len() == 1
                && matches!(&p.slots[0].icon.kind, tidy_sim::model::IconKind::Widget(w) if w.stack)
        })
        .expect("the stack page");
    page.slots[0].cell = 4;
}

/// P1 (r4): the offer is open; on the phone a page is hidden and the stack moves to cell 4.
/// The read is the same, so tidy cannot see either change: the offer names both before the
/// click, and the Restore's result claims only what its reads checked.
#[test]
fn a_restore_offer_names_what_a_read_cannot_check() {
    let mut ui = needs_attention();
    let shown = ui.phone.observe();
    ui.phone.edit(hide_page(1));
    ui.phone.edit(move_stack);
    assert_eq!(ui.phone.observe(), shown, "a read shows neither change");
    let before = words(&ui);
    for part in ["show any hidden pages", "move icons to the backup’s spots"] {
        assert!(
            before.contains(part),
            "the offer does not name {part}:\n{before}"
        );
    }
    ui.click("restore");
    done(&mut ui, "the restore ends");
    assert_eq!(
        ui.phone.sends(),
        2,
        "the Restore sent over the read it showed"
    );
    let after = words(&ui);
    for part in ["hidden pages", "where icons sit"] {
        assert!(
            after.contains(part),
            "the result does not name {part}:\n{after}"
        );
    }
}

/// P1 (r4): recovery's reads match the target, then a page is hidden before the check's own
/// read. The read cannot show it: the sheet names what it did not check, and its "Phone now"
/// line claims only what the result says, which a read shows.
#[test]
fn a_check_names_what_its_read_cannot_show() {
    let mut ui = unconfirmed(exact_phone());
    ui.phone.speak_again();
    ui.phone.interfere_after_reads(2, hide_page(1));
    ui.click("check-phone");
    done(&mut ui, "the check ends");
    assert_eq!(verdict(&ui), Some(Verdict::Verified));
    let w = words(&ui);
    for part in ["hidden pages", "where icons sit"] {
        assert!(w.contains(part), "the check does not name {part}:\n{w}");
    }
    let latest = ui.element("fact-latest").and_then(|e| e.label);
    assert!(
        latest
            .as_deref()
            .is_some_and(|l| l.contains("what the result says")),
        "{latest:?}"
    );
}

/// The journal of the newest apply, cut back to its intent and an `ending <word>` line: an apply
/// stopped after it fixed its end and before it wrote it.
fn stop_at_ending(ui: &Ui, ended: tidy_core::Ended) {
    use tidy_core::Device as _;
    use tidy_engine::Journals as _;
    let udid = ui.phone.info().udid.clone();
    let id = ui
        .store
        .applies(&udid)
        .expect("the store")
        .into_iter()
        .max_by_key(|a| {
            a.as_str()
                .trim_start_matches("apply-")
                .parse::<u64>()
                .unwrap_or(0)
        })
        .expect("an apply");
    let records = ui.store.records(&udid, &id).expect("the journal");
    let bytes = format!(
        "{}{}",
        records[0].encode(),
        tidy_core::Record::Ending(ended).encode()
    );
    ui.store.set_journal_bytes(&udid, &id, bytes.into_bytes());
    let cut = ui.store.records(&udid, &id).expect("the cut journal");
    assert!(tidy_core::closing(&cut).is_some(), "{cut:?}");
}

/// P2-a (r4): a verified apply stops at `ending verified`; the phone changes; Check Phone
/// finishes the journal with its fixed outcome. The sheet shows that result and that the phone
/// shows another Home Screen now, not a bare "Phone checked".
#[test]
fn a_check_that_finishes_a_closing_journal_shows_its_result() {
    let mut ui = Ui::on(exact_phone(), false);
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    ui.click("apply");
    done(&mut ui, "the apply ends");
    assert_eq!(verdict(&ui), Some(Verdict::Verified));
    ui.escape();
    stop_at_ending(&ui, tidy_core::Ended::Verified);
    ui.phone.edit(swap_first_two);
    ui.edit(tidy_app::state::Tidy::check_phone);
    done(&mut ui, "the check ends");
    let result = ui.element("fact-result").and_then(|e| e.label);
    assert!(
        result.as_deref().is_some_and(|r| r.contains("Verified")),
        "{}: {result:?}",
        headline(&ui)
    );
    assert_eq!(verdict(&ui), Some(Verdict::MovedOn), "{}", headline(&ui));
    assert_eq!(ui.phone.sends(), 1);
}

/// P2-a (r4): an offer is open and the check's own read fails. The sheet keeps the failed
/// read's headline: what the phone shows is not known, so it shows no offer over it.
#[test]
fn a_failed_check_read_keeps_its_headline_over_an_open_offer() {
    let mut ui = needs_attention();
    ui.escape();
    ui.phone.fail_read(1);
    ui.edit(tidy_app::state::Tidy::check_phone);
    done(&mut ui, "the check ends");
    assert_eq!(
        verdict(&ui),
        Some(Verdict::Unconfirmed),
        "{}",
        headline(&ui)
    );
    assert!(
        headline(&ui).contains("could not read"),
        "{}",
        headline(&ui)
    );
    assert!(!ui.has("restore") && !ui.has("keep-current"));
    assert_eq!(ui.phone.sends(), 1);
}

/// P2-b (r4): one move, then a dock app's `bundleVersion` changes before both readbacks. Both
/// reads show the same mismatch. The offer lists that difference and never says the reads
/// disagreed.
#[test]
fn an_offer_over_a_metadata_change_names_it() {
    let mut ui = Ui::on(exact_phone(), false);
    ui.edit(|t| common::move_many(t, 1));
    ui.phone.interfere_after_send(|d| {
        d.state_mut().dock[0]
            .raw
            .insert("bundleVersion".to_owned(), "99.9".into());
    });
    ui.click("review");
    ui.click("apply");
    done(&mut ui, "the apply ends");
    assert_eq!(
        verdict(&ui),
        Some(Verdict::NeedsAttention),
        "{}",
        headline(&ui)
    );
    let Sheet::Done(f) = ui.rt.state.sheet() else {
        unreachable!()
    };
    let note = f.differences_note.clone().unwrap_or_default();
    assert!(!note.contains("did not agree"), "{note}");
    assert!(
        f.differences
            .iter()
            .any(|l| l == "Calls’ app version changed."),
        "{:?} / {note}",
        f.differences
    );
}

/// Visual (r4): a refusal names the app as the person knows it; the raw id and the rule code
/// follow on a smaller line.
#[test]
fn a_refusal_names_the_app_and_keeps_the_code_secondary() {
    let mut ui = Ui::on(common::phone_missing_apps(), false);
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    ui.settle();
    let line = ui
        .element("problem-0")
        .and_then(|e| e.label)
        .unwrap_or_default();
    assert!(!line.contains("app.tidy.demo"), "{line}");
    assert!(line.contains("is not installed on the phone"), "{line}");
    let Sheet::Review(r) = ui.rt.state.sheet() else {
        panic!("the review is open")
    };
    let code = &r.problems[0].code;
    assert!(
        code.contains("app.tidy.demo") && code.contains("(P4)"),
        "{code}"
    );
    assert!(ui.has("problem-0-code"));
    assert!(ui.has("more-below"), "the footer holds the scroll cue");
}

/// Every text and label the sheet draws, in lower case.
fn drawn_words(ui: &Ui) -> String {
    ui.rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text.or(e.label))
        .collect::<Vec<_>>()
        .join(" | ")
        .to_lowercase()
}

/// The words of a result that may claim a state: title, detail and the result fact.
fn claim_words(ui: &Ui) -> String {
    match ui.rt.state.sheet() {
        Sheet::Done(f) => format!(
            "{} {} {}",
            f.title,
            f.detail,
            f.result.clone().unwrap_or_default()
        )
        .to_lowercase(),
        _ => String::new(),
    }
}

/// P1-2 (r6): a web clip appears on page 3 after the send and before both reads. The reads
/// tolerate it (P25), but the result never says the phone matches the approved layout: it
/// names the clip and where it is.
#[test]
fn an_apply_that_tolerated_a_web_clip_names_it() {
    let mut ui = Ui::on(exact_phone(), false);
    ui.edit(|t| common::move_many(t, 1));
    ui.phone
        .interfere_after_send(common::add_web_clip_on_page_3);
    ui.click("review");
    ui.click("apply");
    done(&mut ui, "the apply ends");
    assert_eq!(ui.phone.sends(), 1);
    ui.settle();
    let claim = claim_words(&ui);
    assert!(!claim.contains("match"), "{claim}");
    assert!(!claim.contains("showed your new layout"), "{claim}");
    let words = drawn_words(&ui);
    assert!(
        words.contains(
            "also on the phone: a web clip on page 3 that was not in the approved layout."
        ),
        "{words}"
    );
}

/// P1-2 (r6), Restore: the same web clip after a Restore's send is named, and the result never
/// says the phone matches the backup.
#[test]
fn a_restore_that_tolerated_a_web_clip_names_it() {
    let mut ui = needs_attention();
    ui.phone
        .interfere_after_send(common::add_web_clip_on_page_3);
    ui.click("restore");
    done(&mut ui, "the restore ends");
    assert_eq!(ui.phone.sends(), 2);
    ui.settle();
    let claim = claim_words(&ui);
    assert!(!claim.contains("match"), "{claim}");
    assert!(!claim.contains("showed the backup"), "{claim}");
    let words = drawn_words(&ui);
    assert!(
        words.contains("also on the phone: a web clip on page 3 that was not in the backup."),
        "{words}"
    );
}
