//! The Restore-offer lifecycle on the fake SpringBoard (second review of PR 17).

#![allow(clippy::many_single_char_names)]

mod common;

use std::time::Duration;

use common::{
    Bench, Dying, HookedBackups, Hooks, SimPhone, edit_move, phone, phone_with_udid, session,
};
use tidy_core::{ApplyConfig, Decision, Ended, FailKind, OfferState, Outcome, Record, Recovery};
use tidy_engine::{ApplyId, Journals, RecoverError, RestoreOffer, Stores};
use tidy_sim::{Icon, Quirks, SimDevice, Slot};

const CHANGED: Outcome = Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed));

fn cfg(readbacks: u8) -> ApplyConfig {
    ApplyConfig {
        readbacks,
        ..ApplyConfig::default()
    }
}

/// Move one app to another page: a write every profile takes.
async fn drafted(p: &SimPhone) -> tidy_core::Session {
    let mut s = session(p).await;
    assert!(edit_move(&mut s, 0, 2, 0), "the edit applies");
    s
}

/// P2's signature: an App Library app appended to the last page of icons by SpringBoard.
fn library_app_appended(d: &mut SimDevice) {
    app_appended(d, "app.tidy.demo.recipes");
}

fn app_appended(d: &mut SimDevice, bundle: &str) {
    let page = d
        .state_mut()
        .pages
        .iter_mut()
        .rev()
        .find(|p| p.slots.iter().all(|s| !s.icon.is_widget()))
        .expect("a page of icons");
    let cell = page.slots.iter().map(|s| s.cell).max().map_or(0, |c| c + 1);
    page.slots.push(Slot {
        cell,
        icon: Icon::app(bundle),
    });
}

/// A write that ends `Changed`: SpringBoard appends `bundle` after the send.
async fn side_effect(p: &SimPhone, b: &Bench, bundle: &'static str) -> tidy_engine::Report {
    let n = usize::try_from(p.send_calls()).unwrap() + 1;
    p.hooks().after_send.push((
        n,
        Box::new(move |d: &mut SimDevice| app_appended(d, bundle)),
    ));
    let mut s = drafted(p).await;
    let r = b.run_with(p, &mut s, cfg(2), None).await.unwrap();
    assert_eq!(r.outcome, CHANGED);
    r
}

fn offers(rec: Vec<tidy_engine::Recovered>) -> Vec<RestoreOffer> {
    rec.into_iter().filter_map(|r| r.offer).collect()
}

/// P1-1: the live window saw a mismatch, then a read timed out. The journal stays pending, so
/// the offer is not durable: the report must not show it.
#[tokio::test(start_paused = true)]
async fn p17b_a_pending_journal_exposes_no_offer() {
    let p = phone(Quirks::ios26_6());
    let before = p.sim().device().state().clone();
    let b = Bench::new();
    p.hooks()
        .after_send
        .push((1, Box::new(library_app_appended)));
    // Read 1 is the look; 2 and 3 are the window. The second readback never answers.
    p.hooks().stall_reads.push(3);
    let mut s = drafted(&p).await;
    let r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
    let a = b.store.applies(&p.udid()).unwrap().remove(0);
    assert!(
        tidy_core::pending(&b.store.records(&p.udid(), &a).unwrap()).is_some(),
        "the journal stays pending"
    );
    assert!(
        r.restore_offer().is_none(),
        "an offer from a pending journal: {r:?}"
    );
    // The phone goes back to the layout before; recovery closes the journal `NotApplied`.
    *p.sim().device_mut().state_mut() = before;
    let rec = b.recover(&p).await;
    assert_eq!(rec[0].outcome, Outcome::NotApplied, "{rec:?}");
}

/// P1-2: a Restore cut short after its send recovers `Restored`. The offer it restored must
/// close; a later verified apply must never be undone by that offer.
#[tokio::test(start_paused = true)]
async fn p17b_a_recovered_restore_closes_its_offer_and_a_later_apply_is_kept() {
    let p = phone(Quirks::ios26_6());
    let b = Bench::new();
    let offer = side_effect(&p, &b, "app.tidy.demo.recipes")
        .await
        .take_restore_offer()
        .expect("an offer");
    // Effects: lock, identify, look, backup, intent, pins, send.
    b.restore_with(&p, offer, cfg(2), Some(7))
        .await
        .unwrap_err();
    let rec = b.recover(&p).await;
    assert!(
        rec.iter()
            .any(|r| matches!(r.outcome, Outcome::Restored { .. })),
        "{rec:?}"
    );
    let left = offers(rec);
    // A later apply the human approved lands.
    let mut s = drafted(&p).await;
    let r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
    assert!(matches!(r.outcome, Outcome::Verified { .. }), "{r:?}");
    let later = common::shape(p.sim().device().state());
    let sends = p.sends();
    // Every offer the human was ever shown, and every offer recovery shows now, is accepted.
    for offer in left.into_iter().chain(offers(b.recover(&p).await)) {
        b.restore(&p, offer).await;
    }
    assert_eq!(p.sends(), sends, "a Restore undid the later apply");
    assert_eq!(common::shape(p.sim().device().state()), later);
}

/// P1-3: an approval made on phone A does not authorize a write to phone B, even when B holds
/// the same content.
#[tokio::test(start_paused = true)]
async fn p17b_an_approval_for_one_phone_does_not_write_another() {
    let a = phone_with_udid(Quirks::ios26_6(), "00000000-000000000000000a");
    let other = phone_with_udid(Quirks::ios26_6(), "00000000-000000000000000b");
    let b = Bench::new();
    let s_a = drafted(&a).await;
    let approved = tidy_engine::Approval::of(&a.udid(), &s_a);
    let mut s_b = drafted(&other).await;
    let mut ids = common::uuids();
    let now = common::now;
    let r = tidy_engine::apply(
        &other,
        &b.stores(),
        tidy_engine::ApplyRequest {
            id: common::apply_id(),
            udid: other.udid(),
            session: &mut s_b,
            approved,
            flags: tidy_core::WireFlags::default(),
            policy: tidy_core::ReadbackPolicy::default(),
            helpers: tidy_core::HelperList::default(),
            config: cfg(2),
            reply_wait: Duration::from_secs(3),
        },
        tidy_engine::Host {
            page_ids: &mut ids,
            now: &now,
            stop_after: None,
        },
    )
    .await
    .unwrap();
    assert!(matches!(r.outcome, Outcome::Aborted(_)), "{:?}", r.outcome);
    assert_eq!(other.send_calls(), 0);
}

/// An apply with `id` and `cfg`, stopped after `stop_after` effects.
async fn run_as(
    p: &SimPhone,
    b: &Bench,
    id: &str,
    cfg: ApplyConfig,
    stop_after: Option<usize>,
) -> Result<tidy_engine::Report, tidy_engine::Stopped> {
    let mut s = drafted(p).await;
    let mut ids = common::uuids();
    let now = common::now;
    tidy_engine::apply(
        p,
        &b.stores(),
        tidy_engine::ApplyRequest {
            id: ApplyId::parse(id).unwrap(),
            udid: p.udid(),
            approved: tidy_engine::Approval::of(&p.udid(), &s),
            session: &mut s,
            flags: tidy_core::WireFlags::default(),
            policy: tidy_core::ReadbackPolicy::default(),
            helpers: tidy_core::HelperList::default(),
            config: cfg,
            reply_wait: Duration::from_secs(3),
        },
        tidy_engine::Host {
            page_ids: &mut ids,
            now: &now,
            stop_after,
        },
    )
    .await
}

/// P2-4: an open offer that sorts first took budget, and a pending journal at the caps never
/// fit: every recovery left it open, and writes stayed blocked.
#[tokio::test(start_paused = true)]
async fn p17b_an_open_offer_never_starves_a_pending_journal() {
    let p = phone(Quirks::ios26_6());
    let b = Bench::new();
    p.hooks()
        .after_send
        .push((1, Box::new(library_app_appended)));
    let r = run_as(&p, &b, "a-offer", cfg(2), None).await.unwrap();
    assert_eq!(r.outcome, CHANGED);
    let at_caps = ApplyConfig {
        interval: tidy_core::SettlePolicy::MAX_INTERVAL,
        first_delay: tidy_core::SettlePolicy::MAX_INTERVAL,
        ..cfg(tidy_core::SettlePolicy::MAX_READBACKS)
    };
    run_as(&p, &b, "z-pending", at_caps, Some(7))
        .await
        .unwrap_err();
    let slow = ApplyConfig {
        deadline: ApplyConfig::MAX_DEADLINE,
        ..cfg(2)
    };
    let rec = tidy_engine::recover(&p, &b.stores(), &p.udid(), &slow)
        .await
        .unwrap();
    let pending = rec
        .iter()
        .find(|r| r.apply.as_str() == "z-pending")
        .unwrap();
    assert!(pending.closed, "{rec:?}");
}

/// P2-5: the offer's journal was replaced by another one (a rename from outside) while its
/// Restore ran. The decision must not close the other journal's offer.
#[tokio::test(start_paused = true)]
async fn p17b_a_decision_never_lands_on_a_replaced_journal() {
    for after_send in [false, true] {
        let p = phone(Quirks::ios26_6());
        let b = Bench::new();
        let first = side_effect(&p, &b, "app.tidy.demo.recipes").await;
        let mut second = side_effect(&p, &b, "app.tidy.demo.archive").await;
        let offer = second.take_restore_offer().unwrap();
        let u = p.udid();
        let source = offer.source().clone();
        let other = first.restore_offer().unwrap().source().clone();
        let other_bytes = b.store.journal_bytes(&u, &other).unwrap();
        let store = b.store.clone();
        let (swap_u, swap_source) = (u.clone(), source.clone());
        let mut swap = Some(move || store.set_journal_bytes(&swap_u, &swap_source, other_bytes));
        let backups = if after_send {
            // The Restore is the third send.
            p.hooks()
                .after_send
                .push((3, Box::new(move |_: &mut SimDevice| swap.take().unwrap()())));
            HookedBackups::new(b.backups.clone(), || {})
        } else {
            HookedBackups::new(b.backups.clone(), move || swap.take().unwrap()())
        };
        let r = common::restore_on(&p, &b.stores_with(&backups), offer, cfg(2)).await;
        if after_send {
            assert!(matches!(r.outcome, Outcome::Restored { .. }), "{r:?}");
        } else {
            assert_eq!(
                r.outcome,
                Outcome::Aborted(tidy_core::AbortReason::OfferClosed),
                "checked again right before the send"
            );
            assert_eq!(p.send_calls(), 2, "the Restore sent nothing");
        }
        let records = b.store.records(&u, &source).unwrap();
        assert!(
            tidy_core::OfferState::of(&records).open().is_some(),
            "after_send {after_send}: the replacement journal's offer was closed: {records:?}"
        );
        assert_eq!(records.len(), 2, "no decision line: {records:?}");
    }
}

/// Review mutation F: "keep the phone as it is" records the decision and nothing else. It does
/// not read or write the phone, and it does not touch the pin book.
#[tokio::test(start_paused = true)]
async fn p17b_keep_touches_neither_the_pin_book_nor_the_phone() {
    let p = phone(Quirks::ios26_6());
    let b = Bench::new();
    let offer = side_effect(&p, &b, "app.tidy.demo.recipes")
        .await
        .take_restore_offer()
        .unwrap();
    let source = offer.source().clone();
    let u = p.udid();
    let pins = b.store.pins_text(&u);
    assert!(pins.is_some(), "the write left a pin book");
    let phone_before = p.sim().device().state().clone();
    let (reads, sends) = (p.reads(), p.send_calls());
    tidy_engine::keep_current(&b.stores(), offer).unwrap();
    assert_eq!(b.store.pins_text(&u), pins, "the pin book is untouched");
    assert_eq!((p.reads(), p.send_calls()), (reads, sends));
    assert_eq!(p.sim().device().state(), &phone_before);
    assert_eq!(
        tidy_core::OfferState::of(&b.store.records(&u, &source).unwrap()),
        tidy_core::OfferState::Decided(tidy_core::Decision::Kept)
    );
}

/// Review mutation H: a Restore that does not land leaves the offer it tried open, as it was:
/// no decision line, the same `seen`, and recovery offers it again.
#[tokio::test(start_paused = true)]
async fn p17b_a_failed_restore_keeps_the_original_offer_open() {
    // Lost: nothing landed (`NotApplied`). Side effect: the Restore landed with a stray app
    // (`Changed`). Not sent: the connection never opened (`Aborted`).
    for how in ["lost", "side effect", "not sent"] {
        let p = phone(Quirks::ios26_6());
        let b = Bench::new();
        let offer = side_effect(&p, &b, "app.tidy.demo.recipes")
            .await
            .take_restore_offer()
            .unwrap();
        let (source, seen) = (offer.source().clone(), offer.seen());
        match how {
            "lost" => p.hooks().lost.push(2),
            "side effect" => p.hooks().after_send.push((
                2,
                Box::new(|d: &mut SimDevice| app_appended(d, "app.tidy.demo.archive")),
            )),
            _ => p.hooks().not_sent_at.push(2),
        }
        let r = b.restore_with(&p, offer, cfg(2), None).await.unwrap();
        assert!(
            !matches!(
                r.outcome,
                Outcome::Restored { .. } | Outcome::AlreadyApplied
            ),
            "{how}: {r:?}"
        );
        let records = b.store.records(&p.udid(), &source).unwrap();
        let state = tidy_core::OfferState::of(&records);
        assert_eq!(
            state.open().map(|o| o.key.seen),
            Some(seen),
            "{how}: {records:?}"
        );
        let again = offers(b.recover(&p).await);
        assert_eq!(again.len(), 1, "{how}");
        assert_eq!(
            (again[0].source(), again[0].seen()),
            (&source, seen),
            "{how}"
        );
    }
}

/// How `by`'s journal ended, `None` while it is pending or has no journal.
fn ended(b: &Bench, p: &SimPhone, by: &ApplyId) -> Option<Ended> {
    let records = b.store.records(&p.udid(), by).unwrap();
    records.iter().rev().find_map(|r| match r {
        Record::End(e) => Some(*e),
        Record::Changed { .. } => Some(Ended::Changed),
        _ => None,
    })
}

/// Issue 19: the offer of `a` holds the decision that `by`'s end causes, and only then. `by` is
/// a later apply (its `verified` end supersedes the offer) or a Restore of the offer (its
/// `restored` end closes it). Any other end, or no journal, leaves the offer open.
fn decision_matches_end(b: &Bench, p: &SimPhone, a: &ApplyId, by: &ApplyId, restore: bool) {
    let records = b.store.records(&p.udid(), a).unwrap();
    let state = OfferState::of(&records);
    let end = ended(b, p, by);
    let by_records = b.store.records(&p.udid(), by).unwrap();
    match (end, restore) {
        (Some(Ended::Verified), false) => assert_eq!(
            state,
            OfferState::Decided(Decision::Superseded),
            "{by:?} verified: {records:?}"
        ),
        (Some(Ended::Restored), true) => assert_eq!(
            state,
            OfferState::Decided(Decision::Restored),
            "{by:?} restored: {records:?}"
        ),
        _ => assert!(
            state.open().is_some(),
            "{by:?} ended {end:?} ({by_records:?}), yet {a:?} holds {records:?}"
        ),
    }
}

/// The second readback of the next write never answers: its journal stays pending.
fn stall_the_window(p: &SimPhone) {
    let n = usize::try_from(p.reads()).unwrap() + 3;
    p.hooks().stall_reads.push(n);
}

/// The journal of `p` other than `a`.
fn other_journal(b: &Bench, p: &SimPhone, a: &ApplyId) -> Option<ApplyId> {
    b.store
        .applies(&p.udid())
        .unwrap()
        .into_iter()
        .find(|x| x != a)
}

/// Issue 19 (P2-1): apply A ends `Changed` and its offer is open. Write B (a later apply, or a
/// Restore of A's offer) stalls, pending. Recovery reads B's target and stops after `lines`
/// journal lines; the phone changes; the next recovery closes B. A decision line on A must
/// stand for the end B really has: a stop between any two lines.
#[tokio::test(start_paused = true)]
async fn i19_a_decision_line_never_outlives_a_changed_end() {
    for restore in [false, true] {
        for lines in 0..4 {
            let p = phone(Quirks::ios26_6());
            let b = Bench::new();
            let offer = side_effect(&p, &b, "app.tidy.demo.recipes")
                .await
                .take_restore_offer()
                .expect("an offer");
            let a = offer.source().clone();
            if restore {
                stall_the_window(&p);
                b.restore_with(&p, offer, cfg(2), None).await.unwrap();
            } else {
                let mut s = drafted(&p).await;
                stall_the_window(&p);
                b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
            }
            let by = other_journal(&b, &p, &a).expect("B has a journal");
            assert_eq!(ended(&b, &p, &by), None, "B stays pending");
            *p.hooks() = Hooks::default();
            let dying = Dying::new(&b.store, lines);
            let _lost =
                tidy_engine::recover(&p, &Stores::new(&b.backups, &dying), &p.udid(), &cfg(2))
                    .await;
            app_appended(p.sim().device_mut(), "app.tidy.demo.archive");
            let rec = b.recover(&p).await;
            assert!(
                rec.iter().all(|r| r.closed),
                "restore {restore}, lines {lines}: {rec:?}"
            );
            decision_matches_end(&b, &p, &a, &by, restore);
        }
    }
}

/// Issue 19 (P2-4): the live end of a later apply, or of a Restore, stops after any journal
/// line; then recovery runs. The decision line it causes on the offer's journal must be there
/// exactly when its end is: never an end line without its decision, never the reverse.
#[tokio::test(start_paused = true)]
async fn i19_a_live_end_stopped_after_any_line_keeps_its_decision() {
    for restore in [false, true] {
        for lines in 0..6 {
            let p = phone(Quirks::ios26_6());
            let b = Bench::new();
            let offer = side_effect(&p, &b, "app.tidy.demo.recipes")
                .await
                .take_restore_offer()
                .expect("an offer");
            let a = offer.source().clone();
            let dying = Dying::new(&b.store, lines);
            let stores = Stores::new(&b.backups, &dying);
            if restore {
                common::restore_on(&p, &stores, offer, cfg(2)).await;
            } else {
                let mut s = drafted(&p).await;
                common::apply_on(&p, &stores, &mut s, cfg(2)).await;
            }
            let rec = b.recover(&p).await;
            assert!(
                rec.iter().all(|r| r.closed),
                "restore {restore}, lines {lines}: {rec:?}"
            );
            if let Some(by) = other_journal(&b, &p, &a) {
                decision_matches_end(&b, &p, &a, &by, restore);
            } else {
                assert!(
                    OfferState::of(&b.store.records(&p.udid(), &a).unwrap())
                        .open()
                        .is_some(),
                    "restore {restore}, lines {lines}: no write began, yet the offer closed"
                );
            }
        }
    }
}

/// Issue 19 (P2-4): "keep the phone as it is" reads the offer's journal again under the lock.
/// The offer the human holds may have closed since it was shown (kept, restored, or
/// superseded): a keep of it is `OfferClosed`, and adds no line.
#[tokio::test(start_paused = true)]
async fn i19_keep_reads_the_journal_again() {
    for closed_by in ["kept", "restored", "superseded"] {
        let p = phone(Quirks::ios26_6());
        let b = Bench::new();
        let shown = side_effect(&p, &b, "app.tidy.demo.recipes")
            .await
            .take_restore_offer()
            .expect("an offer");
        let a = shown.source().clone();
        // The same offer, as recovery shows it again: the human holds two copies.
        let held = offers(b.recover(&p).await).pop().expect("offered again");
        match closed_by {
            "kept" => tidy_engine::keep_current(&b.stores(), shown).unwrap(),
            "restored" => {
                let r = b.restore_with(&p, shown, cfg(2), None).await.unwrap();
                assert!(matches!(r.outcome, Outcome::Restored { .. }), "{r:?}");
            }
            _ => {
                let mut s = drafted(&p).await;
                let r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
                assert!(matches!(r.outcome, Outcome::Verified { .. }), "{r:?}");
            }
        }
        let before = b.store.journal_bytes(&p.udid(), &a);
        let got = tidy_engine::keep_current(&b.stores(), held);
        assert!(
            matches!(got, Err(RecoverError::OfferClosed)),
            "{closed_by}: {got:?}"
        );
        assert_eq!(b.store.journal_bytes(&p.udid(), &a), before, "{closed_by}");
    }
}

/// Issue 19 (P2-3): a Restore's intent copies the key of the offer it restores, as the source
/// journal holds it, and its landing closes that offer: one key, never built twice.
#[tokio::test(start_paused = true)]
async fn i19_a_restore_names_the_key_of_its_offer() {
    let p = phone(Quirks::ios26_6());
    let b = Bench::new();
    let offer = side_effect(&p, &b, "app.tidy.demo.recipes")
        .await
        .take_restore_offer()
        .expect("an offer");
    let u = p.udid();
    let a = offer.source().clone();
    let shown = OfferState::of(&b.store.records(&u, &a).unwrap())
        .open()
        .expect("open")
        .key;
    let r = b.restore_with(&p, offer, cfg(2), None).await.unwrap();
    assert!(matches!(r.outcome, Outcome::Restored { .. }), "{r:?}");
    let by = other_journal(&b, &p, &a).expect("the Restore's journal");
    let Some(Record::Intent {
        source: Some(source),
        ..
    }) = b.store.records(&u, &by).unwrap().first().cloned()
    else {
        panic!("a Restore's intent names its source");
    };
    assert_eq!((source.apply, source.key), (a.clone(), shown));
    assert_eq!(
        OfferState::of(&b.store.records(&u, &a).unwrap()),
        OfferState::Decided(Decision::Restored)
    );
}
