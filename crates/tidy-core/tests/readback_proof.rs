//! The `TargetHeld` proof binds the exact inputs of one match (O§2.5, O§6): the reply bytes, the
//! grid, the session and the draft revision. Every other use is `NotVerified` and changes
//! nothing, the key allocator included. Synthetic ids only.

mod common;

use std::sync::Arc;

use bytes::Bytes;
use plist::Value;
use tidy_core::{
    Cell, Container, DecodeError, DisplayId, Grid, ItemId, Layout, PageKey, Place, RawReply,
    ReadbackPolicy, Session, Site, TargetHeld, Verdict, WriteFacts,
};

use common::xml::{Spec, app, apps, dict, s, value};

fn id(n: &str) -> ItemId {
    ItemId::Display(DisplayId::parse(&format!("com.example.{n}")).unwrap())
}

fn grid() -> Arc<Grid> {
    Arc::new(Grid::default())
}

fn base() -> Spec {
    Spec::new(apps(&["d1"]), vec![apps(&["a1", "a2", "a3"])])
}

/// What the phone holds after the write: `a3` on a page of its own.
fn written() -> Spec {
    Spec::new(apps(&["d1"]), vec![apps(&["a1", "a2"]), apps(&["a3"])])
}

/// A session on `base` whose draft moved `a3` to a new page.
fn drafted() -> Session {
    let (mut s, _) = Session::read(&base().reply(), grid()).unwrap();
    s.move_to_new_page(&id("a3"), 1).unwrap();
    s
}

fn readback(s: &mut Session, reply: &RawReply) -> Verdict {
    s.compare_readback(
        reply,
        grid(),
        &base().reply(),
        &WriteFacts::default(),
        &ReadbackPolicy::default(),
    )
    .unwrap()
}

fn held(s: &mut Session, reply: &RawReply) -> TargetHeld {
    readback(s, reply).held().cloned().expect("a match")
}

fn keys(l: &Layout) -> Vec<PageKey> {
    l.pages().iter().map(|p| p.key()).collect()
}

/// `spec` in the legacy dictionary form, with one more top-level key.
fn legacy_with(spec: &Spec, key: &str, extra: Value) -> RawReply {
    let list = |items: &[common::xml::It]| Value::Array(items.iter().map(value).collect());
    let root = dict(vec![
        ("buttonBar", list(&spec.dock)),
        (
            "iconLists",
            Value::Array(spec.pages.iter().map(|p| list(p)).collect()),
        ),
        (key, extra),
    ]);
    let mut bytes = Vec::new();
    root.to_writer_binary(&mut bytes).unwrap();
    RawReply::parse(Bytes::from(bytes)).unwrap()
}

#[test]
fn a_match_takes_the_draft_keys() {
    let mut s = drafted();
    let draft = keys(s.layout());
    let r = written().reply();
    let h = held(&mut s, &r);
    s.readback_after_apply(&r, grid(), &h).unwrap();
    assert_eq!(keys(s.layout()), draft);
    // A proof works once: the read changed the revision.
    assert_eq!(
        s.readback_after_apply(&r, grid(), &h),
        Err(DecodeError::NotVerified)
    );
}

#[test]
fn a_proof_does_not_fit_another_reply() {
    let mut sess = drafted();
    let h = held(&mut sess, &written().reply());
    let today = dict(vec![("displayIdentifier", s("com.example.today"))]);
    let other = legacy_with(&written(), "today", Value::Array(vec![today]));
    let draft = sess.layout().clone();
    assert_eq!(
        sess.readback_after_apply(&other, grid(), &h),
        Err(DecodeError::NotVerified)
    );
    assert_eq!(sess.layout(), &draft);
    assert!(sess.base().read_only().is_none());
    // That reply is no match on its own either: the top-level key it adds is exact.
    match readback(&mut sess, &other) {
        Verdict::Mismatch(m) => assert_eq!(m[0].at, Site::TopLevel),
        v => panic!("{v:?}"),
    }
}

#[test]
fn a_proof_does_not_fit_another_grid() {
    let mut s = drafted();
    let r = written().reply();
    let h = held(&mut s, &r);
    let wide = Arc::new(Grid {
        cols: 5,
        ..Grid::default()
    });
    assert_eq!(
        s.readback_after_apply(&r, wide, &h),
        Err(DecodeError::NotVerified)
    );
}

#[test]
fn a_proof_does_not_fit_another_session() {
    let r = written().reply();
    let h = held(&mut drafted(), &r);
    let mut twin = drafted();
    assert_eq!(
        twin.readback_after_apply(&r, grid(), &h),
        Err(DecodeError::NotVerified)
    );
}

#[test]
fn a_proof_dies_with_an_edit_the_canonical_form_does_not_see() {
    let mut s = drafted();
    let r = written().reply();
    let h = held(&mut s, &r);
    // A pin leaves the canonical form as it was (P18).
    s.pin(&id("a1"), Cell::new(0).unwrap()).unwrap();
    assert_eq!(
        s.readback_after_apply(&r, grid(), &h),
        Err(DecodeError::NotVerified)
    );
}

#[test]
fn a_proof_dies_with_undo_and_the_same_edit_again() {
    let mut s = drafted();
    let r = written().reply();
    let h = held(&mut s, &r);
    let old = keys(s.layout());
    assert!(s.undo());
    s.move_to_new_page(&id("a3"), 1).unwrap();
    assert_ne!(keys(s.layout()), old, "the new page has a new key");
    assert_eq!(
        s.readback_after_apply(&r, grid(), &h),
        Err(DecodeError::NotVerified)
    );
    // Redo after undo is another revision too.
    let h = held(&mut s, &r);
    assert!(s.undo());
    assert!(s.redo());
    assert_eq!(
        s.readback_after_apply(&r, grid(), &h),
        Err(DecodeError::NotVerified)
    );
}

#[test]
fn a_rejected_reply_takes_no_key() {
    let r = written().reply();
    let mut extra = written();
    extra.pages.push(vec![app("x1")]);
    let mut tried = drafted();
    let h = held(&mut tried, &r);
    assert_eq!(
        tried.readback_after_apply(&extra.reply(), grid(), &h),
        Err(DecodeError::NotVerified)
    );
    let mut fresh = drafted();
    tried.move_to_new_page(&id("a1"), 2).unwrap();
    fresh.move_to_new_page(&id("a1"), 2).unwrap();
    assert_eq!(keys(tried.layout()), keys(fresh.layout()));
}

#[test]
fn the_pure_compare_gives_no_proof() {
    let s = drafted();
    let v = tidy_core::compare(
        &written().reply(),
        s.layout(),
        &base().reply(),
        &WriteFacts::default(),
        &ReadbackPolicy::default(),
    );
    assert!(v.holds_target());
    assert_eq!(v.held(), None);
}

/// Review round 7, finding 1: a proof is for the last look at the phone. A later readback that
/// does not match shows the phone moved on, so the older match proves nothing any more.
#[test]
fn a_later_readback_voids_an_older_proof_whatever_its_verdict() {
    let ab = Spec::new(Vec::new(), vec![apps(&["a", "b"])]);
    let ba = Spec::new(Vec::new(), vec![apps(&["b", "a"])]);
    let ac = Spec::new(Vec::new(), vec![apps(&["a", "c"])]);
    let (mut s, _) = Session::read(&ab.reply(), grid()).unwrap();
    let page = s.layout().pages()[0].key();
    s.move_item(
        &id("b"),
        Place {
            container: Container::Page(page),
            index: 0,
        },
    )
    .unwrap();
    let compare = |s: &mut Session, r: &RawReply| {
        s.compare_readback(
            r,
            grid(),
            &ab.reply(),
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        )
        .unwrap()
    };
    let h = compare(&mut s, &ba.reply())
        .held()
        .cloned()
        .expect("a match");
    assert!(matches!(compare(&mut s, &ac.reply()), Verdict::Mismatch(_)));
    let draft = s.layout().clone();
    assert_eq!(
        s.readback_after_apply(&ba.reply(), grid(), &h),
        Err(DecodeError::NotVerified)
    );
    assert_eq!(s.layout(), &draft);
    assert!(s.can_undo(), "the history stays");
}
