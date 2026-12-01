//! The `TargetHeld` proof binds the exact inputs of one match (O§2.5, O§6): the reply bytes, the
//! grid, the session, the draft revision and the phone's last answer in `Looks`. Every other use
//! is `NotVerified` and changes nothing, the key allocator included. Synthetic ids only.
//!
//! Here no device runs: a test records each answer of the phone in `Looks` itself, as the
//! device does in its one place for every request.

mod common;

use std::sync::Arc;

use bytes::Bytes;
use plist::Value;
use tidy_core::{
    Cell, Container, DecodeError, DisplayId, Grid, ItemId, Layout, Looks, PageKey, Place, RawReply,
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

/// A session on `base` whose draft moved `a3` to a new page, and its phone's answers.
fn drafted() -> (Session, Looks) {
    let looks = Looks::new();
    let (mut s, _) = Session::read(&base().reply(), grid(), &looks).unwrap();
    s.move_to_new_page(&id("a3"), 1).unwrap();
    (s, looks)
}

/// The phone answered with `reply`, and the session judges it.
fn readback(s: &mut Session, looks: &Looks, reply: &RawReply) -> Verdict {
    looks.saw(reply);
    s.compare_readback(
        reply,
        grid(),
        &base().reply(),
        &WriteFacts::default(),
        &ReadbackPolicy::default(),
    )
    .unwrap()
}

fn held(s: &mut Session, looks: &Looks, reply: &RawReply) -> TargetHeld {
    readback(s, looks, reply).held().cloned().expect("a match")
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
    let (mut s, looks) = drafted();
    let draft = keys(s.layout());
    let r = written().reply();
    let h = held(&mut s, &looks, &r);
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
    let (mut sess, looks) = drafted();
    let h = held(&mut sess, &looks, &written().reply());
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
    match readback(&mut sess, &looks, &other) {
        Verdict::Mismatch(m) => assert_eq!(m[0].at, Site::TopLevel),
        v => panic!("{v:?}"),
    }
}

#[test]
fn a_proof_does_not_fit_another_grid() {
    let (mut s, looks) = drafted();
    let r = written().reply();
    let h = held(&mut s, &looks, &r);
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
    let (mut first, looks) = drafted();
    let h = held(&mut first, &looks, &r);
    let (mut twin, _) = drafted();
    assert_eq!(
        twin.readback_after_apply(&r, grid(), &h),
        Err(DecodeError::NotVerified)
    );
}

#[test]
fn a_proof_dies_with_an_edit_the_canonical_form_does_not_see() {
    let (mut s, looks) = drafted();
    let r = written().reply();
    let h = held(&mut s, &looks, &r);
    // A pin leaves the canonical form as it was (P18).
    s.pin(&id("a1"), Cell::new(0).unwrap()).unwrap();
    assert_eq!(
        s.readback_after_apply(&r, grid(), &h),
        Err(DecodeError::NotVerified)
    );
}

#[test]
fn a_proof_dies_with_undo_and_the_same_edit_again() {
    let (mut s, looks) = drafted();
    let r = written().reply();
    let h = held(&mut s, &looks, &r);
    let old = keys(s.layout());
    assert!(s.undo());
    s.move_to_new_page(&id("a3"), 1).unwrap();
    assert_ne!(keys(s.layout()), old, "the new page has a new key");
    assert_eq!(
        s.readback_after_apply(&r, grid(), &h),
        Err(DecodeError::NotVerified)
    );
    // Redo after undo is another revision too.
    let h = held(&mut s, &looks, &r);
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
    let (mut tried, looks) = drafted();
    let h = held(&mut tried, &looks, &r);
    assert_eq!(
        tried.readback_after_apply(&extra.reply(), grid(), &h),
        Err(DecodeError::NotVerified)
    );
    let (mut fresh, _) = drafted();
    tried.move_to_new_page(&id("a1"), 2).unwrap();
    fresh.move_to_new_page(&id("a1"), 2).unwrap();
    assert_eq!(keys(tried.layout()), keys(fresh.layout()));
}

/// Review round 7, finding 1: a proof is for the last look at the phone. A later readback that
/// does not match shows the phone moved on, so the older match proves nothing any more.
#[test]
fn a_later_readback_voids_an_older_proof_whatever_its_verdict() {
    let ab = Spec::new(Vec::new(), vec![apps(&["a", "b"])]);
    let ba = Spec::new(Vec::new(), vec![apps(&["b", "a"])]);
    let ac = Spec::new(Vec::new(), vec![apps(&["a", "c"])]);
    let looks = Looks::new();
    let (mut s, _) = Session::read(&ab.reply(), grid(), &looks).unwrap();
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
        looks.saw(r);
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

/// The case of review rounds 7 and 8: `[A, B]` read, the draft is `[B, A]`, and a readback of
/// `[B, A]` made a proof. Returns the session, its phone's answers, the proof and its reply.
fn swapped() -> (Session, Looks, TargetHeld, RawReply) {
    let ab = Spec::new(Vec::new(), vec![apps(&["a", "b"])]);
    let ba = Spec::new(Vec::new(), vec![apps(&["b", "a"])]).reply();
    let looks = Looks::new();
    let (mut s, _) = Session::read(&ab.reply(), grid(), &looks).unwrap();
    let page = s.layout().pages()[0].key();
    let front = Place {
        container: Container::Page(page),
        index: 0,
    };
    s.move_item(&id("b"), front).unwrap();
    looks.saw(&ba);
    let h = s
        .compare_readback(
            &ba,
            grid(),
            &ab.reply(),
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        )
        .unwrap()
        .held()
        .cloned()
        .expect("a match");
    (s, looks, h, ba)
}

/// Review round 8, finding 1a: the phone answered `[A, C]` after the proof, and the app judged
/// it outside the session (the free `compare`, now crate-private). The session never saw that
/// look, so the older proof applied and installed `[B, A]`. The device records every answer in
/// `Looks`, so the proof dies whoever judges the newer reply, or nobody.
#[test]
fn round_8_a_newer_answer_the_session_never_saw_voids_the_proof() {
    let (mut s, looks, h, ba) = swapped();
    looks.saw(&Spec::new(Vec::new(), vec![apps(&["a", "c"])]).reply());
    let draft = s.layout().clone();
    assert_eq!(
        s.readback_after_apply(&ba, grid(), &h),
        Err(DecodeError::NotVerified)
    );
    assert_eq!(s.layout(), &draft);
    assert!(s.can_undo(), "the history stays");
}

/// Review round 8, finding 1b: the phone answered with an error envelope (or the transport
/// failed once the request went out). No reply reaches the session, and the older proof dies.
#[test]
fn round_8_an_error_answer_voids_the_proof() {
    let (mut s, looks, h, ba) = swapped();
    looks.saw_other();
    assert_eq!(
        s.readback_after_apply(&ba, grid(), &h),
        Err(DecodeError::NotVerified)
    );
    // The same reply again is a new look: it is judged again, and that proof applies.
    looks.saw(&ba);
    let v = s
        .compare_readback(
            &ba,
            grid(),
            &Spec::new(Vec::new(), vec![apps(&["a", "b"])]).reply(),
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        )
        .unwrap();
    s.readback_after_apply(&ba, grid(), v.held().unwrap())
        .unwrap();
}

/// A reply that is not the phone's last answer is not judged: the phone may hold another state.
#[test]
fn round_8_only_the_last_answer_is_judged() {
    let (mut s, looks) = drafted();
    let r = written().reply();
    let judge = |s: &mut Session| {
        s.compare_readback(
            &r,
            grid(),
            &base().reply(),
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        )
    };
    assert_eq!(
        judge(&mut s),
        Err(DecodeError::NotTheLastLook),
        "no answer yet"
    );
    looks.saw(&r);
    looks.saw(&base().reply());
    assert_eq!(
        judge(&mut s),
        Err(DecodeError::NotTheLastLook),
        "a later answer"
    );
    looks.saw(&r);
    looks.saw_other();
    assert_eq!(
        judge(&mut s),
        Err(DecodeError::NotTheLastLook),
        "a later error"
    );
    looks.saw(&r);
    assert!(judge(&mut s).unwrap().holds_target());
}

/// A session on another phone's answers takes no proof from this phone's.
#[test]
fn round_8_a_proof_needs_the_looks_of_its_own_phone() {
    let (mut s, _) = drafted();
    let r = written().reply();
    Looks::new().saw(&r);
    assert_eq!(
        s.compare_readback(
            &r,
            grid(),
            &base().reply(),
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        ),
        Err(DecodeError::NotTheLastLook)
    );
}
