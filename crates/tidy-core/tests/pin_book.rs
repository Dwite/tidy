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
fn pending_keeps_entries_of_pages_the_write_does_not_touch() {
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

#[test]
fn the_book_survives_its_text() {
    let mut book = PinBook::new(udid());
    book.settle(pinned().layout(), true);
    let back = PinBook::decode(&udid(), &book.encode()).unwrap();
    assert_eq!(back, book);
    assert!(back.settled(pinned().layout()));
}
