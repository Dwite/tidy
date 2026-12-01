//! The runner on the fake SpringBoard, on tokio's paused clock: every path of the apply machine
//! with a real payload, a real readback, and the sim's own state and log as the oracle. Each
//! sim fault script has a test: a lost or late reply, an uncertain send, another writer, an
//! inventory change during the write, a metrics refusal, a partial (failed) read.

#![allow(clippy::many_single_char_names)]

mod common;

use std::time::Duration;

use common::{Bench, SimPhone, edit_move, phone, profiles, session};
use tidy_core::{
    AbortReason, ApplyConfig, Cell, DeviceError, FailKind, Op, Outcome, PinStatus, Recovery,
    Tolerance, Unproven, canon, fingerprint,
};
use tidy_engine::{Journals, Locks, PinLedger, recover};
use tidy_sim::{Faults, Icon, Quirks, SimDevice, Slot, WireEvent};

/// Move one app to another page: a write every profile takes.
async fn drafted(p: &SimPhone) -> tidy_core::Session {
    let mut s = session(p).await;
    assert!(edit_move(&mut s, 0, 2, 0), "the edit applies");
    s
}

fn cfg(readbacks: u8) -> ApplyConfig {
    ApplyConfig {
        readbacks,
        ..ApplyConfig::default()
    }
}

/// Put `icon` after the last item of the last page that holds no widget.
fn add_to_last_page(d: &mut SimDevice, icon: Icon) {
    let page = d
        .state_mut()
        .pages
        .iter_mut()
        .rev()
        .find(|p| p.slots.iter().all(|s| !s.icon.is_widget()))
        .expect("a page of icons");
    let cell = page.slots.iter().map(|s| s.cell).max().map_or(0, |c| c + 1);
    page.slots.push(Slot { cell, icon });
}

/// Another writer: an app moves from the last page of icons to the first page.
fn someone_moves_an_app(d: &mut SimDevice) {
    let st = d.state_mut();
    let from = st
        .pages
        .iter()
        .rposition(|p| p.slots.iter().all(|s| !s.icon.is_widget()))
        .unwrap();
    let slot = st.pages[from].slots.pop().unwrap();
    add_to_last_page_index(d, 0, slot.icon);
}

fn add_to_last_page_index(d: &mut SimDevice, page: usize, icon: Icon) {
    let p = &mut d.state_mut().pages[page];
    let cell = p.slots.iter().map(|s| s.cell).max().map_or(0, |c| c + 1);
    p.slots.push(Slot { cell, icon });
}

/// P2's signature: an App Library app appended to a page by SpringBoard.
fn library_app_appended(d: &mut SimDevice) {
    add_to_last_page(d, Icon::app("app.tidy.demo.recipes"));
}

fn verified(o: &Outcome) -> bool {
    matches!(o, Outcome::Verified { .. })
}

#[tokio::test(start_paused = true)]
async fn a_plain_write_is_verified_on_every_profile() {
    for (name, q) in profiles() {
        let p = phone(q);
        let mut s = drafted(&p).await;
        let b = Bench::new();
        let r = b.run(&p, &mut s).await;
        assert!(
            matches!(
                r.outcome,
                Outcome::Verified {
                    pins: PinStatus::Unchanged,
                    ..
                }
            ),
            "{name}: {:?}",
            r.outcome
        );
        assert_eq!(p.sends(), 1, "{name}");
        assert!(!p.sim().reused_after_send(), "{name}: P22");
        assert_eq!(b.backups.len(), 1, "{name}");
        // The session took the phone's read as its base, keeping the draft's keys.
        assert_eq!(
            fingerprint(&canon(s.base())),
            fingerprint(&canon(s.layout()))
        );
        // The journal is closed and the lock free.
        let u = p.udid();
        let applies = b.store.applies(&u).unwrap();
        assert_eq!(applies.len(), 1);
        let rec = b.store.records(&u, &applies[0]).unwrap();
        assert_eq!(tidy_core::pending(&rec), None);
        assert!(b.store.try_lock(&u).unwrap().is_some());
    }
}

#[tokio::test(start_paused = true)]
async fn unchanged_pages_without_pins_do_not_claim_cells() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let r = Bench::new().run(&p, &mut s).await;
    assert!(verified(&r.outcome));
    // Page 0 lost an app and page 2 gained one; the widget pages and the last page are as read.
    assert_ne!(r.cells_not_claimed, Vec::<usize>::new());
    assert!(!r.cells_not_claimed.contains(&0));
    assert!(!r.cells_not_claimed.contains(&2));
}

#[tokio::test(start_paused = true)]
async fn a_second_run_of_the_same_plan_is_already_applied() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    assert!(verified(&b.run(&p, &mut s).await.outcome));
    let r = b.run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::AlreadyApplied);
    assert_eq!(p.sends(), 1);
    assert_eq!(b.backups.len(), 1, "no backup without a write");
}

#[tokio::test(start_paused = true)]
async fn a_tolerated_stray_web_clip_is_shown_in_the_outcome() {
    let p = phone(Quirks::ios27_0());
    let (_, raw) = tidy_sim::fixture::web_clip("C0FFEE0000000001", "Stray", "https://x.invalid");
    p.sim().device_mut().state_mut().unreported_web.push(raw);
    let mut s = drafted(&p).await;
    let r = Bench::new().run(&p, &mut s).await;
    match r.outcome {
        Outcome::Verified { tolerated, .. } => {
            assert!(
                tolerated
                    .iter()
                    .any(|t| matches!(t, Tolerance::WebClipsAdded(_))),
                "{tolerated:?}"
            );
        }
        o => panic!("{o:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn readbacks_wait_on_the_virtual_clock_until_the_write_shows() {
    let mut q = Quirks::ios27_2();
    q.apply_delay_reads = 2;
    let p = phone(q);
    let mut s = drafted(&p).await;
    let start = tokio::time::Instant::now();
    let r = Bench::new().run(&p, &mut s).await;
    assert!(verified(&r.outcome), "{:?}", r.outcome);
    let c = ApplyConfig::default();
    assert_eq!(start.elapsed(), c.first_delay + c.interval * 2);
}

#[tokio::test(start_paused = true)]
async fn a_write_that_never_shows_is_not_applied() {
    let p = phone(Quirks::ios27_2());
    let before = p.sim().device().state().clone();
    let mut s = drafted(&p).await;
    let approved = s.layout().clone();
    p.hooks().after_send.push((
        1,
        Box::new(move |d: &mut SimDevice| *d.state_mut() = before.clone()),
    ));
    let start = tokio::time::Instant::now();
    let r = Bench::new().run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::NotApplied);
    assert_eq!(p.sends(), 1, "no second send");
    let c = ApplyConfig::default();
    assert_eq!(start.elapsed(), c.first_delay + c.interval * 5);
    // The session reads the phone again and keeps the user's edits.
    assert_eq!(canon(s.layout()), canon(&approved));
}

#[tokio::test(start_paused = true)]
async fn the_lock_keeps_a_second_writer_out() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    let held = b.store.try_lock(&p.udid()).unwrap().unwrap();
    let r = b.run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::LockBusy));
    drop(held);
    assert_eq!(p.sends(), 0);
    assert!(verified(&b.run(&p, &mut s).await.outcome));
}

#[tokio::test(start_paused = true)]
async fn another_phone_or_no_answer_aborts_before_any_read() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.sim().device_mut().state_mut().udid = "00000001-0000000000000000".to_owned();
    let r = Bench::new().run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::OtherDevice));
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks().identify_fail = 1;
    let r = Bench::new().run(&p, &mut s).await;
    assert_eq!(
        r.outcome,
        Outcome::Aborted(AbortReason::Device(DeviceError::Timeout(Op::Identify)))
    );
    assert_eq!(p.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_metrics_failure_refuses_the_write() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks().metrics_fail = 1;
    let b = Bench::new();
    let r = b.run(&p, &mut s).await;
    assert_eq!(
        r.outcome,
        Outcome::Aborted(AbortReason::Device(DeviceError::Timeout(Op::Metrics)))
    );
    assert_eq!((p.sends(), b.backups.len()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_failed_inventory_read_refuses_the_write() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks().inventory_fail = 1;
    let r = Bench::new().run(&p, &mut s).await;
    assert_eq!(
        r.outcome,
        Outcome::Aborted(AbortReason::Device(DeviceError::Timeout(Op::Inventory)))
    );
    // A scripted read failure in the sim (a partial reply) refuses it the same way.
    let p = SimPhone::with_faults(
        common::widgets_alone(tidy_sim::fixture::demo()),
        Quirks::ios27_2(),
        Faults::none(),
    );
    let mut s = drafted(&p).await;
    p.sim().faults_mut().fail_reads = 1;
    let r = Bench::new().run(&p, &mut s).await;
    assert!(
        matches!(r.outcome, Outcome::Aborted(AbortReason::Device(_))),
        "{:?}",
        r.outcome
    );
    assert_eq!(p.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_edit_on_the_phone_since_the_read_is_drift() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    someone_moves_an_app(p.sim().device_mut());
    let b = Bench::new();
    let r = b.run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Drift));
    assert_eq!(p.sends(), 0);
    // `force` writes only the approved draft: the merged draft is not it, so no write.
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    someone_moves_an_app(p.sim().device_mut());
    let forced = ApplyConfig {
        force: true,
        ..ApplyConfig::default()
    };
    let r = b.run_with(&p, &mut s, forced, None).await.unwrap();
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::PlanChanged));
    assert_eq!(p.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_draft_edited_after_approval_is_not_written() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let approved = s.layout().clone();
    assert!(edit_move(&mut s, 1, 0, 0));
    let b = Bench::new();
    let mut ids = common::uuids();
    let now = common::now;
    let r = tidy_engine::apply(
        &p,
        &b.stores(),
        tidy_engine::ApplyRequest {
            id: common::apply_id(),
            udid: p.udid(),
            session: &mut s,
            approved,
            flags: tidy_core::WireFlags::default(),
            policy: tidy_core::ReadbackPolicy::default(),
            helpers: tidy_core::HelperList::default(),
            config: ApplyConfig::default(),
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
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::PlanChanged));
    assert_eq!(p.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_corrupt_pin_ledger_blocks_writes() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.store.set_pins_text(&p.udid(), "tidy-pins-1 garbage\n");
    let r = b.run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::PinLedger));
    assert_eq!(p.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_send_that_never_connects_writes_nothing() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks().not_sent = 1;
    let b = Bench::new();
    let r = b.run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::NotSent));
    assert_eq!(p.sends(), 0);
    let applies = b.store.applies(&p.udid()).unwrap();
    let rec = b.store.records(&p.udid(), &applies[0]).unwrap();
    assert_eq!(
        rec.last(),
        Some(&tidy_core::Record::End(tidy_core::Ended::Aborted))
    );
}

#[tokio::test(start_paused = true)]
async fn an_uncertain_send_is_read_back_and_never_sent_again() {
    // The tunnel drops right after the send applied (P23).
    let p = SimPhone::with_faults(
        common::widgets_alone(tidy_sim::fixture::demo()),
        Quirks::ios27_2(),
        Faults {
            drop_tunnel_on_send: true,
            ..Faults::none()
        },
    );
    let mut s = drafted(&p).await;
    let r = Bench::new().run(&p, &mut s).await;
    assert!(verified(&r.outcome), "{:?}", r.outcome);
    assert_eq!(p.sends(), 1);
    // The reply is lost: the same, with the write never landing.
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks().lost.push(1);
    let r = Bench::new().run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::NotApplied);
    assert_eq!(p.sends(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_late_reply_on_the_send_connection_is_never_read() {
    let mut q = Quirks::ios27_2();
    q.reply = tidy_sim::ReplyMode::Late(10);
    let p = phone(q);
    let mut s = drafted(&p).await;
    let r = Bench::new().run(&p, &mut s).await;
    assert!(verified(&r.outcome), "{:?}", r.outcome);
    assert!(!p.sim().reused_after_send(), "P22");
}

#[tokio::test(start_paused = true)]
async fn another_phone_after_the_send_gets_no_rollback() {
    let p = SimPhone::with_faults(
        common::widgets_alone(tidy_sim::fixture::demo()),
        Quirks::ios27_2(),
        Faults {
            swap_udid_on_reopen: true,
            ..Faults::none()
        },
    );
    let mut s = drafted(&p).await;
    let r = Bench::new().run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::Failed(FailKind::DeviceChanged));
    assert_eq!(p.sends(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_known_side_effect_is_rolled_back_and_restored() {
    let p = phone(Quirks::ios27_2());
    let before = p.shape();
    let mut s = drafted(&p).await;
    let approved = s.layout().clone();
    p.hooks()
        .after_send
        .push((1, Box::new(library_app_appended)));
    let b = Bench::new();
    let r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
    assert_eq!(r.outcome, Outcome::Restored);
    assert_eq!(p.sends(), 2, "the write and one rollback");
    assert_eq!(p.shape(), before, "the phone holds the backup again");
    assert_eq!(canon(s.layout()), canon(&approved), "edits kept");
    let applies = b.store.applies(&p.udid()).unwrap();
    let rec = b.store.records(&p.udid(), &applies[0]).unwrap();
    assert!(
        rec.iter()
            .any(|r| matches!(r, tidy_core::Record::RollbackIntent { .. }))
    );
}

/// G10: a mismatch that changed again before the rollback may be someone else's edit.
#[tokio::test(start_paused = true)]
async fn g10_another_writer_before_the_rollback_needs_a_human() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks()
        .after_send
        .push((1, Box::new(library_app_appended)));
    // Reads: 1 the test's session, 2 the look, 3 and 4 the readbacks, 5 the precheck.
    p.hooks()
        .before_read
        .push((5, Box::new(someone_moves_an_app)));
    let r = Bench::new()
        .run_with(&p, &mut s, cfg(2), None)
        .await
        .unwrap();
    assert_eq!(
        r.outcome,
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
    );
    assert_eq!(p.sends(), 1, "no automatic rollback");
}

/// G10: an app installed during the write changes the inventory: no automatic rollback.
#[tokio::test(start_paused = true)]
async fn an_app_installed_during_the_write_is_tolerated_or_left_to_a_human() {
    let faults = || Faults {
        install_app_during_write: Some("app.tidy.demo.fresh".to_owned()),
        ..Faults::none()
    };
    let p = SimPhone::with_faults(
        common::widgets_alone(tidy_sim::fixture::demo()),
        Quirks::ios27_2(),
        faults(),
    );
    let mut s = drafted(&p).await;
    let r = Bench::new().run(&p, &mut s).await;
    match &r.outcome {
        Outcome::Verified { tolerated, .. } => assert!(
            tolerated
                .iter()
                .any(|t| matches!(t, Tolerance::AppInstalledDuringWrite(_))),
            "{tolerated:?}"
        ),
        o => panic!("{o:?}"),
    }
    // Strict: the added app is a mismatch, and the inventory changed: a human decides.
    let p = SimPhone::with_faults(
        common::widgets_alone(tidy_sim::fixture::demo()),
        Quirks::ios27_2(),
        faults(),
    );
    let mut s = drafted(&p).await;
    let approved = s.layout().clone();
    let b = Bench::new();
    let mut ids = common::uuids();
    let now = common::now;
    let r = tidy_engine::apply(
        &p,
        &b.stores(),
        tidy_engine::ApplyRequest {
            id: common::apply_id(),
            udid: p.udid(),
            session: &mut s,
            approved,
            flags: tidy_core::WireFlags::default(),
            policy: tidy_core::ReadbackPolicy::strict(),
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
    assert_eq!(
        r.outcome,
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
    );
    assert_eq!(p.sends(), 1);
}

/// G11: a rollback whose outcome is unknown is read back, and never sent again.
#[tokio::test(start_paused = true)]
async fn g11_an_uncertain_rollback_is_sent_once() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks()
        .after_send
        .push((1, Box::new(library_app_appended)));
    // The rollback is lost: it never lands and its outcome is unknown.
    p.hooks().lost.push(2);
    let r = Bench::new()
        .run_with(&p, &mut s, cfg(2), None)
        .await
        .unwrap();
    assert_eq!(r.outcome, Outcome::Failed(FailKind::RollbackUnverified));
    assert_eq!(p.sends(), 2, "the write and one rollback, no more");
}

#[tokio::test(start_paused = true)]
async fn a_rollback_that_never_connects_is_tried_once_more() {
    let p = phone(Quirks::ios27_2());
    let before = p.shape();
    let mut s = drafted(&p).await;
    p.hooks()
        .after_send
        .push((1, Box::new(library_app_appended)));
    // Send call 2 (the first rollback try) never connects; call 3 goes out.
    p.hooks().not_sent_at.push(2);
    let r = Bench::new()
        .run_with(&p, &mut s, cfg(2), None)
        .await
        .unwrap();
    assert_eq!(r.outcome, Outcome::Restored);
    assert_eq!(p.sends(), 2, "the write and the rollback that left");
    assert_eq!(p.shape(), before);
}

/// G13: a pin-only change is a write; its pins count as sent only after a clean send. On a
/// profile that resets a stack's selection, a pin-only readback is inconclusive (G9: the state
/// before meets the same tolerance), so these run on the profile with no quirk.
#[tokio::test(start_paused = true)]
async fn g13_a_pin_only_change_is_written_and_its_pins_tracked() {
    let p = phone(Quirks::ideal());
    let mut s = session(&p).await;
    let first = common::movable(s.layout())
        .into_iter()
        .find(|(page, _)| *page == 0)
        .unwrap()
        .1;
    s.pin(&first, Cell::new(0).unwrap()).unwrap();
    let b = Bench::new();
    let r = b.run(&p, &mut s).await;
    assert!(
        matches!(
            r.outcome,
            Outcome::Verified {
                pins: PinStatus::Sent,
                ..
            }
        ),
        "{:?}",
        r.outcome
    );
    assert_eq!(
        p.sends(),
        1,
        "a pin-only change is sent, not already applied"
    );
    // A read shows no pins (P18): the session's new base has none, and the book gives them back.
    let book = b.store.load(&p.udid()).unwrap();
    assert_eq!(book.reattach(s.layout()).len(), 1);
    s.pin(&first, Cell::new(0).unwrap()).unwrap();
    assert!(book.settled(s.layout()));
    assert_eq!(b.run(&p, &mut s).await.outcome, Outcome::AlreadyApplied);
    assert_eq!(p.sends(), 1);
}

#[tokio::test(start_paused = true)]
async fn g13_an_uncertain_pin_only_send_leaves_pins_unknown_and_is_sent_again() {
    let p = phone(Quirks::ideal());
    let mut s = session(&p).await;
    let first = common::movable(s.layout())
        .into_iter()
        .find(|(page, _)| *page == 0)
        .unwrap()
        .1;
    s.pin(&first, Cell::new(0).unwrap()).unwrap();
    p.hooks().uncertain.push(1);
    let b = Bench::new();
    let r = b.run(&p, &mut s).await;
    assert!(
        matches!(
            r.outcome,
            Outcome::Verified {
                pins: PinStatus::Unknown,
                ..
            }
        ),
        "{:?}",
        r.outcome
    );
    s.pin(&first, Cell::new(0).unwrap()).unwrap();
    let r = b.run(&p, &mut s).await;
    assert!(
        matches!(
            r.outcome,
            Outcome::Verified {
                pins: PinStatus::Sent,
                ..
            }
        ),
        "{:?}",
        r.outcome
    );
    assert_eq!(p.sends(), 2, "unknown pins are written again");
}

/// G9: a stray web clip on a pin-only change: the state before meets the same tolerance, so
/// the readback proves nothing. No verify, no rollback.
#[tokio::test(start_paused = true)]
async fn g9_a_tolerance_the_state_before_meets_too_is_inconclusive() {
    let p = phone(Quirks::ideal());
    let mut s = session(&p).await;
    let first = common::movable(s.layout())
        .into_iter()
        .find(|(page, _)| *page == 0)
        .unwrap()
        .1;
    s.pin(&first, Cell::new(0).unwrap()).unwrap();
    p.hooks().after_send.push((
        1,
        Box::new(|d: &mut SimDevice| {
            let (clip, raw) =
                tidy_sim::fixture::web_clip("C0FFEE0000000002", "Stray", "https://y.invalid");
            d.state_mut().web_items.insert(clip.id.clone(), raw);
            add_to_last_page(d, clip);
        }),
    ));
    let r = Bench::new()
        .run_with(&p, &mut s, cfg(3), None)
        .await
        .unwrap();
    assert_eq!(
        r.outcome,
        Outcome::Failed(FailKind::Inconclusive(Unproven::BeforeToo))
    );
    assert_eq!(p.sends(), 1, "no rollback on an inconclusive readback");
    // The session's read, the look and three readbacks: no precheck for a rollback.
    assert_eq!(p.reads(), 5);
}

// ---- crash and recovery ------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn an_apply_cut_short_after_the_send_blocks_writes_until_recovered() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    // Effects: lock, identify, look, backup, intent, pins, send.
    let stopped = b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    assert_eq!(stopped.effects, 7);
    assert_eq!(p.sends(), 1);
    let mut s2 = drafted(&p).await;
    let r = b.run(&p, &mut s2).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Unresolved));
    let rec = recover(&p, &b.stores(), &p.udid()).await.unwrap();
    assert_eq!(rec.len(), 1);
    assert!(verified(&rec[0].outcome), "{:?}", rec[0].outcome);
    assert!(rec[0].closed);
    assert_eq!(p.sends(), 1, "recovery never writes");
    assert_eq!(recover(&p, &b.stores(), &p.udid()).await.unwrap(), vec![]);
}

#[tokio::test(start_paused = true)]
async fn an_apply_cut_short_before_the_send_recovers_as_not_applied() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(6)).await.unwrap_err();
    assert_eq!(p.sends(), 0);
    let rec = recover(&p, &b.stores(), &p.udid()).await.unwrap();
    assert_eq!(rec[0].outcome, Outcome::NotApplied);
}

#[tokio::test(start_paused = true)]
async fn a_corrupt_journal_blocks_writes_and_stays_open() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    let u = p.udid();
    let a = b.store.applies(&u).unwrap()[0].clone();
    let mut bytes = b.store.journal_bytes(&u, &a).unwrap();
    bytes[5] ^= 1;
    b.store.set_journal_bytes(&u, &a, bytes);
    let rec = recover(&p, &b.stores(), &u).await.unwrap();
    assert!(!rec[0].closed);
    let mut s2 = drafted(&p).await;
    assert_eq!(
        b.run(&p, &mut s2).await.outcome,
        Outcome::Aborted(AbortReason::Unresolved)
    );
}

#[tokio::test(start_paused = true)]
async fn the_sim_log_shows_each_send_on_its_own_connection() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    Bench::new().run(&p, &mut s).await;
    let ev = p.sim().events().to_vec();
    let send_conn = ev.iter().find_map(|e| match e {
        WireEvent::SetIconState { conn, .. } => Some(*conn),
        _ => None,
    });
    let conn = send_conn.unwrap();
    assert!(ev.contains(&WireEvent::Close { conn }));
    assert_eq!(
        ev.iter()
            .filter(|e| matches!(e, WireEvent::GetIconState { conn: c } if *c == conn))
            .count(),
        0
    );
}
