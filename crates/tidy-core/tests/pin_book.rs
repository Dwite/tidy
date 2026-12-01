//! The pin book on real layouts (G12, G13): which pins count as on the phone, how a write
//! updates the book, and when a read gets pins back. Synthetic ids only.

mod common;

use std::sync::Arc;

use common::xml::{Spec, apps};
use tidy_core::{Cell, DisplayId, Grid, ItemId, Layout, Looks, PinBook, Session, Udid};

fn udid() -> Udid {
    Udid::parse("00000000-0000000000000000").unwrap()
}

fn id(n: &str) -> ItemId {
    ItemId::Display(DisplayId::parse(&format!("com.example.{n}")).unwrap())
}

fn cell(n: u8) -> Cell {
    Cell::new(n).unwrap()
}

fn session(spec: &Spec) -> Session {
    Session::read(&spec.reply(), Arc::new(Grid::default()), &Looks::new())
        .unwrap()
        .0
}

fn phone() -> Spec {
    Spec::new(
        apps(&["d1"]),
        vec![apps(&["a1", "a2", "a3"]), apps(&["b1"])],
    )
}

/// The draft pins `a3` to cell 5 of the first page.
fn pinned() -> Session {
    let mut s = session(&phone());
    s.pin(&id("a3"), cell(5)).unwrap();
    s
}

fn read(spec: &Spec) -> Layout {
    session(spec).layout().clone()
}

#[test]
fn a_page_without_pins_needs_no_entry() {
    let book = PinBook::new(udid());
    assert!(book.settled(&read(&phone())));
}

#[test]
fn a_draft_pin_is_settled_only_once_a_write_lands_known() {
    let draft = pinned().layout().clone();
    let mut book = PinBook::new(udid());
    assert!(!book.settled(&draft), "nothing sent yet");
    book.mark_pending(&draft);
    assert!(!book.settled(&draft), "pending is not on the phone");
    book.settle(&draft, false);
    assert!(!book.settled(&draft), "unknown is not on the phone (G13)");
    book.settle(&draft, true);
    assert!(book.settled(&draft));
    // The same items without the pin: unpinning is a change too.
    assert!(!book.settled(&read(&phone())));
}

#[test]
fn a_read_of_the_pinned_page_gets_its_pins_back() {
    let draft = pinned().layout().clone();
    let mut book = PinBook::new(udid());
    book.settle(&draft, true);
    // The phone lists a pinned page in cell order (P19): `a3` at cell 5 still comes last here.
    let after = read(&phone());
    let got = book.reattach(&after);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, after.pages()[0].key());
    assert_eq!(
        got[0].1,
        vec![(DisplayId::parse("com.example.a3").unwrap(), cell(5))]
    );
    // Unknown pins are never given back.
    book.settle(&draft, false);
    assert_eq!(book.reattach(&after), vec![]);
}

#[test]
fn an_ambiguous_signature_gets_no_pins() {
    let spec = Spec::new(apps(&["d1"]), vec![apps(&["a1"]), apps(&["a2"])]);
    let mut s = session(&spec);
    s.pin(&id("a1"), cell(3)).unwrap();
    let mut book = PinBook::new(udid());
    book.settle(s.layout(), true);
    // Two pages with the same content as the pinned one cannot be told apart.
    let twice = Spec::new(
        apps(&["d1"]),
        vec![apps(&["a1"]), apps(&["a1"]), apps(&["a2"])],
    );
    let l = read(&twice);
    assert_eq!(book.reattach(&l), vec![]);
    assert_eq!(book.reattach(&read(&spec)).len(), 1);
}

#[test]
fn a_changed_page_loses_its_pins_and_settle_drops_gone_pages() {
    let draft = pinned().layout().clone();
    let mut book = PinBook::new(udid());
    book.settle(&draft, true);
    let moved = Spec::new(
        apps(&["d1"]),
        vec![apps(&["a1", "a3"]), apps(&["a2", "b1"])],
    );
    assert_eq!(book.reattach(&read(&moved)), vec![]);
    book.settle(&read(&moved), true);
    assert!(book.is_empty(), "a write without pins leaves no entry");
}

#[test]
fn pending_makes_every_entry_unknown() {
    let spec = Spec::new(
        apps(&["d1"]),
        vec![apps(&["a1", "a2"]), apps(&["b1", "b2"])],
    );
    let mut s = session(&spec);
    s.pin(&id("b2"), cell(4)).unwrap();
    let mut book = PinBook::new(udid());
    book.settle(s.layout(), true);
    // A draft that moves `a1` within page 1 and keeps page 2 as read (no pins: a read has none).
    let other = Spec::new(
        apps(&["d1"]),
        vec![apps(&["a2", "a1"]), apps(&["b1", "b2"])],
    );
    book.mark_pending(&read(&other));
    // Page 2 of the draft has no pins but an entry: unpinning it is pending, so it is unknown.
    assert_eq!(book.reattach(&read(&spec)), vec![]);
    assert!(!book.settled(&read(&other)));
}

/// Review round 1 (PR 14): an unpin whose send was uncertain left no entry, so the book said
/// the page was settled and a retry was `AlreadyApplied` while the pin may still be there.
#[test]
fn an_unpin_with_an_uncertain_send_stays_unknown_across_a_reload() {
    let mut book = PinBook::new(udid());
    book.settle(pinned().layout(), true);
    let unpinned = read(&phone());
    assert!(!book.settled(&unpinned), "unpinning is a change");
    book.mark_pending(&unpinned);
    // G13: the readback matched, the send was uncertain.
    book.settle(&unpinned, false);
    let back = PinBook::decode(&udid(), &book.encode()).unwrap();
    assert!(
        !back.settled(&unpinned),
        "the unpin may not have landed: not settled"
    );
    assert_eq!(back.reattach(&unpinned), vec![]);
}

/// Review round 1 (PR 14): a full-layout write may close the gaps of any page. A page the write
/// removed and that later comes back with its old signature must not get its old pins.
#[test]
fn an_old_signature_that_comes_back_gets_no_pins_after_a_write() {
    let mut book = PinBook::new(udid());
    book.settle(pinned().layout(), true);
    // A write that moves `a3` off the pinned page, cut short before its readback.
    let moved = Spec::new(
        apps(&["d1"]),
        vec![apps(&["a1", "a2"]), apps(&["b1", "a3"])],
    );
    book.mark_pending(&read(&moved));
    // The phone shows the old page again (the write never landed, or someone moved `a3` back).
    assert_eq!(book.reattach(&read(&phone())), vec![]);
    assert!(!book.settled(pinned().layout()));
}

#[test]
fn the_book_survives_its_text() {
    let mut book = PinBook::new(udid());
    book.settle(pinned().layout(), true);
    let back = PinBook::decode(&udid(), &book.encode()).unwrap();
    assert_eq!(back, book);
    assert!(back.settled(pinned().layout()));
}

fn five_columns() -> Arc<Grid> {
    Arc::new(Grid {
        cols: 5,
        ..Grid::default()
    })
}

fn session_on(spec: &Spec, grid: Arc<Grid>) -> Session {
    Session::read(&spec.reply(), grid, &Looks::new()).unwrap().0
}

/// Review round 3 (PR 14), finding 3: a pin saved on a 4-column grid came back on a 5-column
/// grid with the same page order, and the book called the old cell settled.
#[test]
fn r3_pins_of_another_grid_are_not_on_this_one() {
    let mut book = PinBook::new(udid());
    book.settle(pinned().layout(), true);
    let mut wide = session_on(&phone(), five_columns());
    assert_eq!(book.reattach(wide.layout()), vec![]);
    wide.pin(&id("a3"), cell(5)).unwrap();
    assert!(
        !book.settled(wide.layout()),
        "a pin of another grid is not known here"
    );
}

/// Review round 3 (PR 14), finding 3: a draft that moves an item and unpins makes a page
/// signature with no pins. `mark_pending` left it out, so after a crash and a reload the book
/// called the page settled although the write may have landed.
#[test]
fn r3_every_target_page_is_unknown_before_a_send() {
    let mut book = PinBook::new(udid());
    book.settle(pinned().layout(), true);
    let moved = read(&Spec::new(
        apps(&["d1"]),
        vec![apps(&["a1", "a3", "a2"]), apps(&["b1"])],
    ));
    book.mark_pending(&moved);
    let back = PinBook::decode(&udid(), &book.encode()).unwrap();
    assert!(!back.settled(&moved), "the write may have landed: unknown");
}

/// How an apply of the draft went, for the pin book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Run {
    /// The process died before the send: the book is as the last write left it.
    CrashBeforeSend,
    /// The process died after the book went pending: the write may have landed.
    CrashAfterSend,
    /// The write landed and its pins went with it.
    LandedKnown,
    /// The write landed; whether its pins did is unknown (G13).
    LandedUnknown,
}

/// Which page of the phone the draft changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Moved {
    No,
    /// `b1` goes to the pinned page: both pages change.
    PinnedPage,
    /// `b1` and `b2` swap on the other page: the pinned page stays.
    OtherPage,
}

fn wide_phone(moved: Moved) -> Spec {
    let pages = match moved {
        Moved::No => vec![apps(&["a1", "a2", "a3"]), apps(&["b1", "b2"])],
        // Listed in cell order, as the phone lists a pinned page (P19): `a3` sits at cell 5.
        Moved::PinnedPage => vec![apps(&["a1", "a2", "b1", "a3"]), apps(&["b2"])],
        Moved::OtherPage => vec![apps(&["a1", "a2", "a3"]), apps(&["b2", "b1"])],
    };
    Spec::new(apps(&["d1"]), pages)
}

/// The pin-book spec, in plain terms. The last write that landed was on the 4-column grid and
/// pinned `a3` to cell 5, or pinned nothing. The phone holds exactly the draft's pins only when
/// the book knows it:
///
/// - after a write that landed known: yes; landed unknown or cut short after the send: no;
/// - else (cut short before the send) the book is the last write's: no pin ever sent means
///   settled exactly when the draft pins nothing; a pin sent means settled exactly when the
///   grid is the same, the draft keeps the pin, and its page is unchanged.
fn settled_spec(run: Run, last_pinned: bool, same_grid: bool, pinned: bool, moved: Moved) -> bool {
    match run {
        Run::LandedKnown => true,
        Run::LandedUnknown | Run::CrashAfterSend => false,
        Run::CrashBeforeSend if !last_pinned => !pinned,
        Run::CrashBeforeSend => same_grid && pinned && moved != Moved::PinnedPage,
    }
}

/// Review round 3 (PR 14), finding 3: `settled` over every combination of the grid (same or
/// not), the draft's pin (kept or dropped), a moved item (none, on the pinned page, on the
/// other) and the run (cut short before or after the send, landed known or unknown), after a
/// reload of the book from its text. `reattach` gives the pin back only where the book knows
/// it on this grid.
#[test]
fn settled_agrees_with_the_spec_on_every_case() {
    for last_pinned in [false, true] {
        for same_grid in [true, false] {
            for pinned in [false, true] {
                for moved in [Moved::No, Moved::PinnedPage, Moved::OtherPage] {
                    for run in [
                        Run::CrashBeforeSend,
                        Run::CrashAfterSend,
                        Run::LandedKnown,
                        Run::LandedUnknown,
                    ] {
                        let mut last = session(&wide_phone(Moved::No));
                        if last_pinned {
                            last.pin(&id("a3"), cell(5)).unwrap();
                        }
                        let mut book = PinBook::new(udid());
                        book.settle(last.layout(), true);
                        let grid = if same_grid {
                            Arc::new(Grid::default())
                        } else {
                            five_columns()
                        };
                        let mut draft = session_on(&wide_phone(moved), grid.clone());
                        if pinned {
                            draft.pin(&id("a3"), cell(5)).unwrap();
                        }
                        let draft = draft.layout();
                        match run {
                            Run::CrashBeforeSend => {}
                            Run::CrashAfterSend => book.mark_pending(draft),
                            Run::LandedKnown | Run::LandedUnknown => {
                                book.mark_pending(draft);
                                book.settle(draft, run == Run::LandedKnown);
                            }
                        }
                        let book = PinBook::decode(&udid(), &book.encode()).unwrap();
                        let case = format!(
                            "last_pinned={last_pinned} same_grid={same_grid} pinned={pinned} \
                             {moved:?} {run:?}"
                        );
                        assert_eq!(
                            book.settled(draft),
                            settled_spec(run, last_pinned, same_grid, pinned, moved),
                            "{case}"
                        );
                        // A read of the phone shows no pins (P18). The book gives the pin back
                        // only when it knows it on this grid, for this page.
                        let read = session_on(&wide_phone(moved), grid).layout().clone();
                        let knows = match run {
                            Run::CrashBeforeSend => {
                                last_pinned && same_grid && moved != Moved::PinnedPage
                            }
                            Run::LandedKnown => pinned,
                            Run::CrashAfterSend | Run::LandedUnknown => false,
                        };
                        assert_eq!(book.reattach(&read).len(), usize::from(knows), "{case}");
                    }
                }
            }
        }
    }
}

/// A book of the first format names no grid: it does not decode, so writes stay blocked for a
/// human.
#[test]
fn a_book_of_the_first_format_is_corrupt() {
    let mut book = PinBook::new(udid());
    book.settle(pinned().layout(), true);
    let text = book.encode().replace("tidy-pins-2", "tidy-pins-1");
    assert!(PinBook::decode(&udid(), &text).is_err());
}
