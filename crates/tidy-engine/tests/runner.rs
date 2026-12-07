//! The runner on the fake SpringBoard, on tokio's paused clock: every path of the apply machine
//! with a real payload, a real readback, and the sim's own state and log as the oracle. Each
//! sim fault script has a test: a lost or late reply, an uncertain send, another writer, an
//! inventory change during the write, a metrics refusal, a partial (failed) read, a stalled call.
//!
//! No automatic rollback (user decision 2026-12-01): a write that leaves the phone in neither
//! state ends `RecoveryRequired` with zero further sends, and only a Restore a human approved
//! sends the backup. The tests named `review_*` reproduce the findings of review round 1, and
//! those named `review2_*` the findings of review round 2.

#![allow(clippy::many_single_char_names)]

mod common;

use std::time::Duration;

use common::{
    Bench, HookedBackups, SimPhone, apply_on, edit_move, phone, phone_with_udid, profiles,
    restore_on, session,
};
use tidy_core::{
    AbortReason, ApplyConfig, CanonKey, Cell, Device, DeviceError, Ended, FailKind, JournalError,
    Op, Outcome, PinBookError, PinStatus, PitfallHint, Record, Recovery, Storage, Tolerance,
    Unproven, canon, fingerprint,
};
use tidy_engine::{Journals, Locks, PinLedger, Report, RestoreOffer, StoreError};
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

const CHANGED: Outcome = Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed));

/// The user renames the first folder on the phone.
fn someone_renames_a_folder(d: &mut SimDevice) {
    let folder = d
        .state_mut()
        .pages
        .iter_mut()
        .flat_map(|p| p.slots.iter_mut())
        .find(|s| s.icon.is_folder())
        .expect("the Demo has a folder");
    folder
        .icon
        .raw
        .insert("displayName".into(), "Renamed by hand".into());
}

/// A field no canonical key holds changes: an app's `bundleVersion`.
fn an_app_updates(d: &mut SimDevice) {
    let app = d
        .state_mut()
        .pages
        .iter_mut()
        .flat_map(|p| p.slots.iter_mut())
        .find(|s| matches!(s.icon.kind, tidy_sim::IconKind::App))
        .expect("an app");
    app.icon.raw.insert("bundleVersion".into(), "9.9.9".into());
}

/// The write is checked as `RecoveryRequired(Changed)` with no send after it, a difference to
/// show, and a Restore to offer.
fn needs_a_human(r: &Report, p: &SimPhone) {
    assert_eq!(r.outcome, CHANGED);
    assert_eq!(p.sends(), 1, "no automatic send after the write");
    assert_eq!(p.send_calls(), 1);
    assert!(!r.difference().is_empty(), "the difference is shown");
    assert!(r.restore_offer().is_some(), "a Restore is offered");
}

/// The journal of the only apply ends with `end`. An apply's `Changed` end is the line that
/// names what it saw.
fn journal_ends(b: &Bench, p: &SimPhone, end: Ended) {
    let applies = b.store.applies(&p.udid()).unwrap();
    let rec = b.store.records(&p.udid(), &applies[0]).unwrap();
    if end == Ended::Changed {
        assert!(
            matches!(rec.last(), Some(Record::Changed { .. })),
            "{rec:?}"
        );
    } else {
        assert_eq!(rec.last(), Some(&Record::End(end)));
    }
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
    assert_eq!(
        start.elapsed(),
        c.first_delay + c.interval * u32::from(c.readbacks - 1)
    );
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
    // Review round 1 (PR 15): the look's replay dropped the user's edit and the report showed
    // no conflict. Both edits touch the first page.
    assert!(!r.conflicts().is_empty(), "the lost edit is reported");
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
    assert_ne!(r.conflicts().len(), 0);
    assert!(
        !format!("{r:?}").contains("Conflict"),
        "Debug shows a count"
    );
}

#[tokio::test(start_paused = true)]
async fn a_draft_edited_after_approval_is_not_written() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let approved = tidy_engine::Approval::of(&p.udid(), &s);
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
async fn an_old_pin_book_blocks_restore_with_its_version() {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    let u = p.udid();
    let body = format!("tidy-pins-1 {}\n", u.as_str());
    let mut line = format!("{body}sum ");
    for byte in Sha256::digest(body.as_bytes()) {
        write!(line, "{byte:02x}").unwrap();
    }
    line.push('\n');
    b.store.set_pins_text(&u, &line);

    let r = b.restore(&p, offer).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::PinLedger));
    assert_eq!(
        r.store_error,
        Some(StoreError::Pins(PinBookError::UnsupportedVersion(1)))
    );
    assert_eq!(p.send_calls(), 1, "only the original apply was sent");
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
async fn another_phone_after_the_send_gets_nothing_more() {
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

/// G10, user decision 2026-12-01: P2's signature (a library app appended) carries a pitfall
/// hint, and is still not rolled back. A human approves a Restore, which lands.
#[tokio::test(start_paused = true)]
async fn a_known_side_effect_needs_a_human_and_an_approved_restore_lands() {
    let p = phone(Quirks::ios27_2());
    let before = p.sim().device().state().clone();
    let mut s = drafted(&p).await;
    p.hooks()
        .after_send
        .push((1, Box::new(library_app_appended)));
    let b = Bench::new();
    let mut r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
    needs_a_human(&r, &p);
    let offer = r.take_restore_offer().unwrap();
    assert!(
        r.difference()
            .iter()
            .any(|m| m.hint == Some(PitfallHint::LibraryAppsAppended)),
        "the hint is shown, it triggers nothing"
    );
    journal_ends(&b, &p, Ended::Changed);
    assert!(offer.pins_known());
    assert_eq!(offer.backup(), r.backup.as_ref().unwrap());
    // The human approves the Restore.
    let r = b.restore(&p, offer).await;
    assert!(
        matches!(r.outcome, Outcome::Restored { .. }),
        "{:?}",
        r.outcome
    );
    assert_eq!(p.sends(), 2, "the write and the approved Restore");
    assert_eq!(
        common::shape(p.sim().device().state()),
        common::shape(&before)
    );
    // No page went out with pins: the app claims no exact cell of any.
    assert_ne!(r.cells_not_claimed.len(), 0);
}

/// Review round 1 (PR 14 and 15): the user renames a folder after the write landed. The
/// readback names `FolderVanished`, a known hint, and the old code rolled the rename back.
#[tokio::test(start_paused = true)]
async fn review_a_folder_renamed_after_the_write_landed_is_not_rolled_back() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks()
        .after_send
        .push((1, Box::new(someone_renames_a_folder)));
    let b = Bench::new();
    let r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
    needs_a_human(&r, &p);
    assert!(
        r.difference()
            .iter()
            .any(|m| m.hint == Some(PitfallHint::FolderVanished)),
        "{:?}",
        r.difference().iter().map(|m| m.hint).collect::<Vec<_>>()
    );
    // The rename stays on the phone.
    let renamed = p
        .sim()
        .device()
        .state()
        .pages
        .iter()
        .flat_map(|pg| pg.slots.iter())
        .any(|sl| {
            sl.icon.raw.get("displayName").and_then(|v| v.as_string()) == Some("Renamed by hand")
        });
    assert!(renamed);
    // Report `Debug` shows no folder name; the editor reads the difference by its accessor.
    let shown = format!("{r:?}");
    assert!(!shown.contains("Renamed by hand"), "{shown}");
    let names: Vec<&str> = r
        .difference()
        .iter()
        .flat_map(|m| m.expected.iter().chain(&m.actual))
        .filter_map(|k| match k {
            CanonKey::Folder { name, .. } => Some(name.reveal()),
            _ => None,
        })
        .collect();
    assert_ne!(names.len(), 0);
    for n in names {
        assert!(!shown.contains(n), "{n} in {shown}");
    }
}

/// Review round 1 (PR 14 and 15): the user adds a Library app and reorders a page after the
/// write landed.
#[tokio::test(start_paused = true)]
async fn review_a_library_app_added_and_a_reorder_are_not_rolled_back() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks().after_send.push((
        1,
        Box::new(|d: &mut SimDevice| {
            library_app_appended(d);
            someone_moves_an_app(d);
        }),
    ));
    let b = Bench::new();
    let r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
    needs_a_human(&r, &p);
    journal_ends(&b, &p, Ended::Changed);
}

/// Review round 1 (PR 15): after an uncertain send, the user adds an installed Library app
/// before the first readback.
#[tokio::test(start_paused = true)]
async fn review_an_app_added_before_the_first_readback_after_an_uncertain_send_is_kept() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks().uncertain.push(1);
    // Reads: 1 the test's session, 2 the look, 3 the first readback.
    p.hooks()
        .before_read
        .push((3, Box::new(library_app_appended)));
    let b = Bench::new();
    let r = b.run_with(&p, &mut s, cfg(3), None).await.unwrap();
    needs_a_human(&r, &p);
    let has_it = p
        .sim()
        .device()
        .state()
        .pages
        .iter()
        .any(|pg| pg.ids().contains(&"app.tidy.demo.recipes"));
    assert!(has_it, "the user's app stays");
}

/// G10: an app installed during the write: the default policy tolerates it and says so; the
/// strict one leaves it to a human. Either way, one send.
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
    // Strict: the added app is a mismatch: a human decides.
    let p = SimPhone::with_faults(
        common::widgets_alone(tidy_sim::fixture::demo()),
        Quirks::ios27_2(),
        faults(),
    );
    let mut s = drafted(&p).await;
    let approved = tidy_engine::Approval::of(&p.udid(), &s);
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
    needs_a_human(&r, &p);
}

/// A Restore runs its own precheck: identity, inventory, and a read that must still be the
/// state the human saw.
#[tokio::test(start_paused = true)]
async fn a_restore_refuses_a_phone_that_changed_since_the_human_saw_it() {
    for force in [false, true] {
        let p = phone(Quirks::ios27_2());
        let b = Bench::new();
        let offer = offer_after_a_side_effect(&p, &b).await;
        someone_moves_an_app(p.sim().device_mut());
        let r = b
            .restore_with(&p, offer, ApplyConfig { force, ..cfg(2) }, None)
            .await
            .unwrap();
        assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Drift));
        assert_eq!(p.send_calls(), 1, "no Restore was sent");
    }
}

#[tokio::test(start_paused = true)]
async fn a_restore_checks_identity_and_inventory_first() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    p.hooks().identify_fail = 1;
    let r = b.restore(&p, offer).await;
    assert_eq!(
        r.outcome,
        Outcome::Aborted(AbortReason::Device(DeviceError::Timeout(Op::Identify)))
    );
    assert_eq!(p.send_calls(), 1);

    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    p.hooks().inventory_fail = 1;
    let r = b.restore(&p, offer).await;
    assert_eq!(
        r.outcome,
        Outcome::Aborted(AbortReason::Device(DeviceError::Timeout(Op::Inventory)))
    );
    assert_eq!(p.send_calls(), 1);

    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    p.sim().device_mut().state_mut().udid = "00000001-0000000000000000".to_owned();
    let r = b.restore(&p, offer).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::OtherDevice));
    assert_eq!(p.send_calls(), 1);
}

/// G11: a Restore has one send call even if it never connects or has an uncertain outcome.
#[tokio::test(start_paused = true)]
async fn g11_a_restore_is_sent_at_most_once_per_approval() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    p.hooks().not_sent_at.push(2);
    let r = b.restore(&p, offer).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::NotSent));
    assert_eq!(p.send_calls(), 2);

    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let mut r = side_effect_report(&p, &b).await;
    p.hooks().lost.push(2);
    let offer = r.take_restore_offer().unwrap();
    let seen = offer.seen();
    let restored = b.restore(&p, offer).await;
    assert_eq!(restored.outcome, Outcome::NotApplied);
    assert!(r.take_restore_offer().is_none(), "the offer is spent");
    // The offer stays open, as its journal holds it: a new approval may try again.
    assert_eq!(restored.restore_offer().map(RestoreOffer::seen), Some(seen));
    assert_eq!(p.send_calls(), 2, "one apply and one Restore attempt");
}

async fn restore_with_known_pins() -> (SimPhone, Bench, RestoreOffer) {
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
    let u = p.udid();
    assert_eq!(b.store.load(&u).unwrap().reattach(s.layout()).len(), 1);
    // A second write: an app moves from the last page; the user edits the phone after it.
    assert!(edit_move(&mut s, 3, 0, 0));
    p.hooks()
        .after_send
        .push((2, Box::new(library_app_appended)));
    let mut r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
    assert_eq!(r.outcome, CHANGED);
    let offer = r.take_restore_offer().unwrap();
    assert!(offer.pins_known());
    (p, b, offer)
}

/// Review round 1 (PR 15): a Restore marks the pin book unknown before it sends.
#[tokio::test(start_paused = true)]
async fn review_a_restore_invalidates_pins_before_its_send() {
    let (p, b, offer) = restore_with_known_pins().await;
    let u = p.udid();
    // The Restore stops right after its pin book line: lock, identify, look, backup, intent,
    // pins. Nothing went out, and the book claims no pin.
    let stopped = b
        .restore_with(&p, offer, cfg(2), Some(6))
        .await
        .unwrap_err();
    assert_eq!(stopped.effects, 6);
    assert_eq!(p.send_calls(), 2);
    let book = b.store.load(&u).unwrap();
    let phone_now = session(&p).await;
    assert_eq!(book.reattach(phone_now.layout()).len(), 0);
    let shown = format!("{book:?}");
    let counts: Vec<&str> = shown
        .split(|c: char| !c.is_ascii_digit())
        .filter(|n| !n.is_empty())
        .collect();
    assert_eq!(counts.len(), 2, "{shown}");
    assert_eq!(counts[0], counts[1], "every entry is unknown: {shown}");
    assert_ne!(counts[0], "0", "{shown}");
    // The Restore's journal closes `NotApplied`; the offer it came from stays open.
    let rec = b.recover(&p).await;
    assert_eq!(rec.len(), 2, "{rec:?}");
    let restore = rec.iter().find(|r| r.offer.is_none()).unwrap();
    assert_eq!(restore.outcome, Outcome::NotApplied);
    assert!(rec.iter().any(|r| r.offer.is_some()), "{rec:?}");
}

/// Review round 1 (PR 15): Restore sends the pins tidy knew for the backup's pages.
#[tokio::test(start_paused = true)]
async fn review_a_restore_sends_the_known_pins() {
    let (p, b, offer) = restore_with_known_pins().await;
    let u = p.udid();
    let r = b.restore(&p, offer).await;
    assert!(
        matches!(
            r.outcome,
            Outcome::Restored {
                pins: PinStatus::Sent,
                ..
            }
        ),
        "{:?}",
        r.outcome
    );
    let phone_now = session(&p).await;
    let book = b.store.load(&u).unwrap();
    let back = book.reattach(phone_now.layout());
    assert_eq!(back.len(), 1, "the pinned page has its pin again");
    assert!(
        !r.cells_not_claimed.contains(&0),
        "the pinned page's cells are known"
    );
    assert!(!r.cells_not_claimed.is_empty(), "the others are not");
}

/// Review round 1 (PR 15): the look's reply was superseded by another answer of the phone (an
/// edit someone else saw). The old runner planned from it anyway and wrote over the edit.
#[tokio::test(start_paused = true)]
async fn review_a_superseded_reply_is_read_again_and_never_planned_from() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    // Reads: 1 the test's session, 2 the look. Right after read 2, the phone changes.
    p.hooks()
        .after_read
        .push((2, Box::new(someone_moves_an_app)));
    let b = Bench::new();
    let r = b.run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Drift));
    assert_eq!(p.reads(), 3, "the look read again");
    assert_eq!(p.send_calls(), 0);
}

/// Review round 1 (PR 15): a reused apply id never sends on another apply's journal.
#[tokio::test(start_paused = true)]
async fn review_a_reused_apply_id_never_sends() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    let id = tidy_engine::ApplyId::parse("apply-reused").unwrap();
    assert!(verified(&b.run_id(&p, &mut s, id.clone()).await.outcome));
    assert!(edit_move(&mut s, 1, 0, 0));
    let r = b.run_id(&p, &mut s, id.clone()).await;
    assert_eq!(
        r.outcome,
        Outcome::Aborted(AbortReason::Storage(Storage("journal")))
    );
    assert_eq!(p.send_calls(), 1);
    let rec = b.store.records(&p.udid(), &id).unwrap();
    assert_eq!(
        rec[1..],
        [
            Record::Ending(Ended::Verified),
            Record::End(Ended::Verified)
        ]
    );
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
    // The session's read, the look and three readbacks: nothing more.
    assert_eq!(p.reads(), 5);
}

// ---- crash and recovery ------------------------------------------------------------------------

/// Recovery needs the target's content exactly, so these run on a profile whose clean write
/// leaves exactly the target (iOS 27 resets a stack's selection, P14: see the next test).
#[tokio::test(start_paused = true)]
async fn an_apply_cut_short_after_the_send_blocks_writes_until_recovered() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let limits = s.target_limits();
    let b = Bench::new();
    // Effects: lock, identify, look, backup, intent, pins, send.
    let stopped = b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    assert_eq!(stopped.effects, 7);
    assert_eq!(p.sends(), 1);
    let mut s2 = drafted(&p).await;
    let r = b.run(&p, &mut s2).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Unresolved));
    let rec = b.recover(&p).await;
    assert_eq!(rec.len(), 1);
    let Outcome::Verified { unverified, .. } = &rec[0].outcome else {
        panic!("{:?}", rec[0].outcome);
    };
    assert_eq!(unverified, &limits);
    assert!(rec[0].closed);
    assert_eq!(p.sends(), 1, "recovery never writes");
    assert_eq!(b.recover(&p).await, vec![]);
}

#[tokio::test(start_paused = true)]
async fn an_apply_cut_short_before_the_send_recovers_as_not_applied() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(6)).await.unwrap_err();
    assert_eq!(p.sends(), 0);
    let start = tokio::time::Instant::now();
    let rec = b.recover(&p).await;
    assert_eq!(rec[0].outcome, Outcome::NotApplied);
    // Every read of the settle window was the state before.
    assert_eq!(start.elapsed(), cfg(2).interval * 2);
}

#[tokio::test(start_paused = true)]
async fn recovery_waits_for_six_successful_reads_from_the_intent() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    let live = ApplyConfig {
        first_delay: Duration::from_millis(1300),
        interval: Duration::from_millis(1700),
        ..cfg(6)
    };
    b.run_with(&p, &mut s, live, Some(7)).await.unwrap_err();
    let u = p.udid();
    let a = &b.store.applies(&u).unwrap()[0];
    let pending = || tidy_core::pending(&b.store.records(&u, a).unwrap());
    assert_eq!(pending().unwrap().settle, live.settle_policy());

    let caller = ApplyConfig {
        first_delay: Duration::from_millis(4100),
        interval: Duration::from_millis(4300),
        deadline: Duration::from_millis(89),
        ..cfg(2)
    };
    let before = p.reads();
    p.hooks()
        .stall_reads
        .push(usize::try_from(before).unwrap() + 6);
    let start = tokio::time::Instant::now();
    let rec = tidy_engine::recover(&p, &b.stores(), &u, &caller)
        .await
        .unwrap();
    assert_eq!(
        p.reads() - before,
        6,
        "recovery must try all six stored reads"
    );
    assert_eq!(start.elapsed(), live.interval * 6 + caller.deadline);
    assert!(!rec[0].closed);
    assert!(pending().is_some());

    let start = tokio::time::Instant::now();
    let rec = tidy_engine::recover(&p, &b.stores(), &u, &caller)
        .await
        .unwrap();
    assert_eq!(p.reads() - before, 12);
    assert_eq!(start.elapsed(), live.interval * 6);
    assert!(rec[0].closed);
    assert!(verified(&rec[0].outcome));
    assert!(pending().is_none());
    assert_eq!(p.send_calls(), 1);
}

/// The limit of exact evidence: on a profile that resets a stack's selection on every write
/// (P14), a write that landed matches only within a tolerance, and recovery cannot run the
/// comparator without the draft. It asks a human: a false refusal, never a false `Verified`.
#[tokio::test(start_paused = true)]
async fn recovery_of_a_write_that_matched_only_within_a_tolerance_asks_a_human() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    let rec = b.recover(&p).await;
    assert_eq!(rec[0].outcome, CHANGED);
    assert!(rec[0].closed && rec[0].offer.is_some());
    assert_eq!(p.sends(), 1);
}

/// Review round 1 (PR 14 and 15): an app's `bundleVersion` changed after the write landed. The
/// canonical form is the target's, the raw content is not: recovery said `Verified`.
#[tokio::test(start_paused = true)]
async fn review_recovery_needs_the_exact_content_of_the_target() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let approved = s.layout().clone();
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    an_app_updates(p.sim().device_mut());
    // The reviewer's case: the phone's canonical form is the target's.
    let now = session(&p).await;
    assert_eq!(
        fingerprint(&canon(now.layout())),
        fingerprint(&canon(&approved))
    );
    let rec = b.recover(&p).await;
    assert_eq!(rec[0].outcome, CHANGED);
    assert!(rec[0].closed);
    let offer = rec[0].offer.as_ref().expect("a Restore is offered");
    assert!(
        !offer.pins_known(),
        "the book before the write died with the process"
    );
    assert_eq!(p.sends(), 1);
}

/// Review round 1 (PR 15): a write that landed shows late (P24). Its first read is the state
/// before; recovery closed `NotApplied` on it.
#[tokio::test(start_paused = true)]
async fn review_recovery_waits_for_a_write_that_shows_late() {
    let mut q = Quirks::ios26_6();
    q.apply_delay_reads = 2;
    let p = phone(q);
    let mut s = drafted(&p).await;
    let target = s.layout().clone();
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(3), Some(7)).await.unwrap_err();
    let rec = b.recover(&p).await;
    assert!(verified(&rec[0].outcome), "{:?}", rec[0].outcome);
    let now = session(&p).await;
    assert_eq!(canon(now.layout()), canon(&target));
}

#[tokio::test(start_paused = true)]
async fn recovery_keeps_the_journal_open_when_the_phone_does_not_answer() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    p.hooks().stall_identify = 1;
    let rec = b.recover(&p).await;
    assert!(!rec[0].closed);
    // A read that stalls mid-window keeps it open too.
    let reads = usize::try_from(p.reads()).unwrap();
    p.hooks().stall_reads.push(reads + 1);
    let rec = b.recover(&p).await;
    assert!(!rec[0].closed);
    assert!(
        b.store.try_lock(&p.udid()).unwrap().is_some(),
        "the lock is free"
    );
    assert!(verified(&b.recover(&p).await[0].outcome));
}

/// A read that fails mid-window is no evidence: one read of the state before is not a settled
/// `NotApplied`, so the journal stays open.
#[tokio::test(start_paused = true)]
async fn recovery_keeps_the_journal_open_when_a_read_fails_mid_window() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    // Cut short before the send: the phone holds the state before.
    b.run_with(&p, &mut s, cfg(2), Some(6)).await.unwrap_err();
    let reads = usize::try_from(p.reads()).unwrap();
    p.hooks().stall_reads.push(reads + 2);
    let rec = b.recover(&p).await;
    assert!(!rec[0].closed, "{rec:?}");
    assert_eq!(b.recover(&p).await[0].outcome, Outcome::NotApplied);
}

#[tokio::test(start_paused = true)]
async fn review3_recovery_checks_identity_after_the_last_read() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    let next = usize::try_from(p.reads()).unwrap() + 1;
    let last = next + usize::from(cfg(2).readbacks) - 1;
    p.hooks().before_read.push((
        last,
        Box::new(|d| d.state_mut().udid = "00000001-0000000000000000".to_owned()),
    ));
    let rec = b.recover(&p).await;
    assert_eq!(p.reads(), u64::try_from(last).unwrap());
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0].outcome, Outcome::Failed(FailKind::DeviceChanged));
    assert!(!rec[0].closed && rec[0].offer.is_none());
    let udid = p.udid();
    let journal = b.store.records(&udid, &rec[0].apply).unwrap();
    assert!(tidy_core::pending(&journal).is_some());
    assert_eq!(p.send_calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn review3_recovery_offers_the_original_backup_for_restore() {
    let p = phone(Quirks::ios26_6());
    let shape_before = p.shape();
    let name_before = first_folder_name(&p);
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    assert_ne!(p.shape(), shape_before, "the apply went out");
    someone_renames_a_folder(p.sim().device_mut());
    assert_ne!(first_folder_name(&p), name_before);
    let mut recovered = b.recover(&p).await;
    assert_eq!(recovered.len(), 1);
    let rec = recovered.pop().unwrap();
    assert_eq!(rec.outcome, CHANGED);
    assert!(rec.closed);
    assert_eq!(p.send_calls(), 1, "recovery never sends");
    let offer = rec.offer.expect("recovery offers a Restore");
    assert!(!offer.pins_known());
    let r = b.restore(&p, offer).await;
    assert!(
        matches!(r.outcome, Outcome::Restored { .. }),
        "{:?}",
        r.outcome
    );
    assert_eq!(p.shape(), shape_before);
    assert_eq!(first_folder_name(&p), name_before);
    assert_eq!(p.send_calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn recovery_reads_past_a_failure_and_a_mismatch_without_closing() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    let before = usize::try_from(p.reads()).unwrap();
    p.hooks().stall_reads.push(before + 1);
    p.hooks()
        .before_read
        .push((before + 2, Box::new(someone_renames_a_folder)));
    let rec = b.recover(&p).await;
    assert_eq!(rec[0].outcome, CHANGED);
    assert!(!rec[0].closed && rec[0].offer.is_none());
    assert_eq!(
        p.reads(),
        u64::try_from(before).unwrap() + u64::from(cfg(2).readbacks)
    );
    assert_eq!(p.send_calls(), 1);
}

/// Review round 1 (PR 15): a torn end line in the journal; recovery appended after it and the
/// journal read as corrupt from then on.
#[tokio::test(start_paused = true)]
async fn review_recovery_cuts_a_torn_tail_and_the_journal_reads_again() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    let u = p.udid();
    let a = b.store.applies(&u).unwrap()[0].clone();
    let mut bytes = b.store.journal_bytes(&u, &a).unwrap();
    bytes.extend_from_slice(&Record::End(Ended::Verified).encode().as_bytes()[..12]);
    b.store.set_journal_bytes(&u, &a, bytes);
    let rec = b.recover(&p).await;
    assert!(rec[0].closed, "{rec:?}");
    let records = b.store.records(&u, &a).unwrap();
    assert_eq!(
        records[1..],
        [
            Record::Ending(Ended::Verified),
            Record::End(Ended::Verified)
        ]
    );
    let mut s2 = drafted(&p).await;
    assert_ne!(
        b.run(&p, &mut s2).await.outcome,
        Outcome::Aborted(AbortReason::Unresolved)
    );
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
    let rec = b.recover(&p).await;
    assert!(!rec[0].closed);
    let mut s2 = drafted(&p).await;
    assert_eq!(
        b.run(&p, &mut s2).await.outcome,
        Outcome::Aborted(AbortReason::Unresolved)
    );
}

#[tokio::test(start_paused = true)]
async fn an_old_journal_blocks_a_new_apply_with_its_version() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    let u = p.udid();
    let a = common::apply_id();
    // A checksummed intent in the v4 format, which had no settle policy.
    let old = format!(
        "tidy-journal-4 intent apply b {} {} {} {} 0 hidden-pages #2abb24aa761a06ad\n",
        "07".repeat(32),
        "01".repeat(32),
        "02".repeat(32),
        "05".repeat(32)
    );
    b.store.set_journal_bytes(&u, &a, old.as_bytes().to_vec());

    let r = b.run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Unresolved));
    assert_eq!(
        r.store_error,
        Some(StoreError::Journal(JournalError::UnsupportedVersion(4)))
    );
    let rec = b.recover(&p).await;
    assert_eq!(rec.len(), 1);
    assert!(!rec[0].closed);
    assert_eq!(rec[0].store_error, r.store_error);
    assert_eq!(p.send_calls(), 0);
    assert!(b.backups.is_empty());
    assert_eq!(
        b.store.journal_bytes(&u, &a).as_deref(),
        Some(old.as_bytes())
    );
}

// ---- hardening -----------------------------------------------------------------------------------

/// A checksum-valid intent whose settle interval is decades long. Recovery slept the interval
/// before each read, with the write lock held. The journal is corrupt: recovery reads nothing,
/// keeps the journal open and returns at once.
#[tokio::test(start_paused = true)]
async fn recovery_refuses_a_settle_interval_past_the_cap() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    let u = p.udid();
    let a = b.store.applies(&u).unwrap().remove(0);
    let mut records = b.store.records(&u, &a).unwrap();
    let Record::Intent { settle, .. } = &mut records[0] else {
        panic!("{records:?}");
    };
    settle.interval = Duration::from_secs(1_000_000_000);
    let huge = records[0].encode().into_bytes();
    b.store.set_journal_bytes(&u, &a, huge.clone());

    let reads = p.reads();
    let start = tokio::time::Instant::now();
    let rec = b.recover(&p).await;
    assert!(
        start.elapsed() < Duration::from_secs(60),
        "recovery waited {:?} with the lock held",
        start.elapsed()
    );
    assert_eq!(rec.len(), 1);
    assert_eq!(
        rec[0].store_error,
        Some(StoreError::Journal(JournalError::Corrupt(1)))
    );
    assert!(!rec[0].closed);
    assert_eq!(p.reads(), reads, "recovery read nothing");
    assert_eq!(b.store.journal_bytes(&u, &a), Some(huge));
    let mut s2 = drafted(&p).await;
    let r = b.run(&p, &mut s2).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Unresolved));
}

/// A config past the settle caps would journal an intent that recovery cannot read back. It
/// sends nothing and writes no journal.
#[tokio::test(start_paused = true)]
async fn an_apply_config_past_the_settle_caps_sends_nothing() {
    use tidy_core::ConfigError as E;
    for (bad, why) in [
        (
            ApplyConfig {
                interval: Duration::from_secs(1_000_000_000),
                ..cfg(2)
            },
            E::IntervalTooLong,
        ),
        (
            ApplyConfig {
                interval: Duration::from_secs(61),
                first_delay: Duration::from_secs(61),
                ..cfg(2)
            },
            E::IntervalTooLong,
        ),
        (cfg(21), E::TooManyReadbacks),
        (
            ApplyConfig {
                first_delay: Duration::from_secs(4),
                ..cfg(2)
            },
            E::FirstDelayTooLong,
        ),
    ] {
        let p = phone(Quirks::ios26_6());
        let mut s = drafted(&p).await;
        let b = Bench::new();
        let r = b.run_with(&p, &mut s, bad, None).await.unwrap();
        assert_eq!(
            r.outcome,
            Outcome::Aborted(AbortReason::Config(why)),
            "{bad:?}"
        );
        assert_eq!(p.send_calls(), 0, "{bad:?}");
        assert_eq!(b.store.applies(&p.udid()).unwrap(), vec![], "{bad:?}");
        assert!(b.store.try_lock(&p.udid()).unwrap().is_some(), "lock free");
    }
    // The caps themselves run.
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let at_caps = ApplyConfig {
        interval: tidy_core::SettlePolicy::MAX_INTERVAL,
        first_delay: tidy_core::SettlePolicy::MAX_INTERVAL,
        ..cfg(tidy_core::SettlePolicy::MAX_READBACKS)
    };
    let r = Bench::new()
        .run_with(&p, &mut s, at_caps, None)
        .await
        .unwrap();
    assert!(verified(&r.outcome), "{:?}", r.outcome);
}

/// A store whose journal `bad` reads as a changed root, as if the root moved between two
/// journals of one recovery.
struct RootChangedAt {
    store: tidy_engine::MemStore,
    bad: tidy_engine::ApplyId,
}

impl Locks for RootChangedAt {
    fn try_lock(&self, u: &tidy_core::Udid) -> Result<Option<tidy_engine::WriteLock>, StoreError> {
        self.store.try_lock(u)
    }
}

impl Journals for RootChangedAt {
    fn begin(
        &self,
        u: &tidy_core::Udid,
        a: &tidy_engine::ApplyId,
        r: &Record,
    ) -> Result<(), StoreError> {
        self.store.begin(u, a, r)
    }

    fn append(
        &self,
        u: &tidy_core::Udid,
        a: &tidy_engine::ApplyId,
        r: &Record,
    ) -> Result<(), StoreError> {
        self.store.append(u, a, r)
    }

    fn records(
        &self,
        u: &tidy_core::Udid,
        a: &tidy_engine::ApplyId,
    ) -> Result<Vec<Record>, StoreError> {
        if *a == self.bad {
            return Err(StoreError::RootChanged);
        }
        self.store.records(u, a)
    }

    fn applies(&self, u: &tidy_core::Udid) -> Result<Vec<tidy_engine::ApplyId>, StoreError> {
        self.store.applies(u)
    }
}

impl PinLedger for RootChangedAt {
    fn load(&self, u: &tidy_core::Udid) -> Result<tidy_core::PinBook, StoreError> {
        self.store.load(u)
    }

    fn save(&self, book: &tidy_core::PinBook) -> Result<(), StoreError> {
        self.store.save(book)
    }
}

/// Journal A is pending, journal B sorts after it and reads as a changed root. Recovery closed
/// A as `Changed`, then returned the store error: A's outcome and its Restore offer were lost,
/// and A, now closed, was never offered again. Every journal gets its own entry.
#[tokio::test(start_paused = true)]
async fn a_store_error_on_a_later_journal_keeps_the_earlier_restore_offer() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    let u = p.udid();
    let a = b.store.applies(&u).unwrap().remove(0);
    let later = tidy_engine::ApplyId::parse("zz-later").unwrap();
    assert!(a < later, "A sorts first");
    let mut closed = b.store.journal_bytes(&u, &a).unwrap();
    for line in [
        Record::Ending(Ended::Verified),
        Record::End(Ended::Verified),
    ] {
        closed.extend_from_slice(line.encode().as_bytes());
    }
    b.store.set_journal_bytes(&u, &later, closed);
    let store = RootChangedAt {
        store: b.store.clone(),
        bad: later.clone(),
    };

    let rec = tidy_engine::recover(
        &p,
        &tidy_engine::Stores::new(&b.backups, &store),
        &u,
        &cfg(2),
    )
    .await
    .expect("recovery reports each journal");
    assert_eq!(rec.len(), 2);
    assert_eq!(rec[0].apply, a);
    assert_eq!(rec[0].outcome, CHANGED);
    assert!(rec[0].closed);
    assert!(
        rec[0].offer.is_some(),
        "the Restore offer reaches the caller"
    );
    assert_eq!(rec[1].apply, later);
    assert_eq!(rec[1].store_error, Some(StoreError::RootChanged));
    assert!(!rec[1].closed);
    assert!(rec[1].offer.is_none());
    assert_eq!(p.sends(), 1, "recovery never writes");
}

#[cfg(unix)]
mod root_change {
    use std::{fs, path::PathBuf};

    use super::*;
    use tidy_core::{PinBook, Udid};
    use tidy_engine::{ApplyId, FileStore, MemBackups, Stores, WriteLock};

    /// Move the configured root out of the way for the pin save just after the durable intent.
    struct MovedRoot {
        store: FileStore,
        path: PathBuf,
    }

    impl Locks for MovedRoot {
        fn try_lock(&self, u: &Udid) -> Result<Option<WriteLock>, StoreError> {
            self.store.try_lock(u)
        }
    }

    impl Journals for MovedRoot {
        fn begin(&self, u: &Udid, a: &ApplyId, r: &Record) -> Result<(), StoreError> {
            self.store.begin(u, a, r)
        }

        fn append(&self, u: &Udid, a: &ApplyId, r: &Record) -> Result<(), StoreError> {
            self.store.append(u, a, r)
        }

        fn records(&self, u: &Udid, a: &ApplyId) -> Result<Vec<Record>, StoreError> {
            self.store.records(u, a)
        }

        fn applies(&self, u: &Udid) -> Result<Vec<ApplyId>, StoreError> {
            self.store.applies(u)
        }
    }

    impl PinLedger for MovedRoot {
        fn load(&self, u: &Udid) -> Result<PinBook, StoreError> {
            self.store.load(u)
        }

        fn save(&self, book: &PinBook) -> Result<(), StoreError> {
            let path = self.path.join("store");
            let moved = self.path.join("moved");
            fs::rename(&path, &moved).unwrap();
            let result = self.store.save(book);
            // Even if the old root is accessible again, the runner must leave the intent open.
            fs::rename(&moved, &path).unwrap();
            result
        }
    }

    impl Drop for MovedRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_root_change_leaves_the_intent_pending_and_sends_nothing() {
        let p = phone(Quirks::ios26_6());
        let mut s = drafted(&p).await;
        let path = std::env::temp_dir().join(format!("tidy-runner-root-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let store = MovedRoot {
            store: FileStore::new(path.join("store")).unwrap(),
            path,
        };
        let backups = MemBackups::new();
        let stores = Stores::new(&backups, &store);

        let r = apply_on(&p, &stores, &mut s, cfg(2)).await;
        assert_eq!(p.send_calls(), 0);
        let u = p.udid();
        let applies = store.applies(&u).unwrap();
        assert_eq!(applies.len(), 1);
        assert!(
            tidy_core::pending(&store.records(&u, &applies[0]).unwrap()).is_some(),
            "a root change must leave the durable intent open"
        );
        assert_eq!(r.store_error, Some(StoreError::RootChanged));
    }
}

// ---- deadlines -----------------------------------------------------------------------------------

/// A call that never answers fails at its deadline, and the lock is released.
#[tokio::test(start_paused = true)]
async fn a_stalled_read_in_the_look_refuses_and_frees_the_lock() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks().stall_reads.push(2);
    let b = Bench::new();
    let start = tokio::time::Instant::now();
    let r = b.run(&p, &mut s).await;
    assert_eq!(
        r.outcome,
        Outcome::Aborted(AbortReason::Device(DeviceError::Timeout(Op::IconState)))
    );
    assert_eq!(start.elapsed(), ApplyConfig::default().deadline);
    assert_eq!(p.send_calls(), 0);
    assert!(b.store.try_lock(&p.udid()).unwrap().is_some());
}

#[tokio::test(start_paused = true)]
async fn review3_a_timeout_invalidates_the_last_look() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    p.hooks().silent_stall_reads.push(2);
    let b = Bench::new();
    let (r, reply) = tokio::join!(b.run(&p, &mut s), async {
        tokio::time::sleep(ApplyConfig::default().deadline / 2).await;
        assert_eq!(p.reads(), 2, "the read has stalled");
        let reply = p.peek();
        assert!(p.looks().look_of(&reply).is_some());
        reply
    });
    assert_eq!(
        r.outcome,
        Outcome::Aborted(AbortReason::Device(DeviceError::Timeout(Op::IconState)))
    );
    assert!(
        p.looks().look_of(&reply).is_none(),
        "the timeout must invalidate the last look"
    );
}

/// G11: a send past its deadline is uncertain: read back, never sent again.
#[tokio::test(start_paused = true)]
async fn a_stalled_send_is_uncertain_and_sent_once() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks().stall_sends_applied.push(1);
    let r = Bench::new().run(&p, &mut s).await;
    assert!(verified(&r.outcome), "{:?}", r.outcome);
    assert_eq!((p.send_calls(), p.sends()), (1, 1));
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    p.hooks().stall_sends_lost.push(1);
    let r = Bench::new().run(&p, &mut s).await;
    assert_eq!(r.outcome, Outcome::NotApplied);
    assert_eq!((p.send_calls(), p.sends()), (1, 0));
}

/// Readbacks that all stall leave the journal open and the lock free.
#[tokio::test(start_paused = true)]
async fn stalled_readbacks_leave_the_journal_open() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    // Reads: 1 the test's session, 2 the look, 3 and 4 the readbacks.
    p.hooks().stall_reads.extend([3, 4]);
    let b = Bench::new();
    let r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
    assert_eq!(
        r.outcome,
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable))
    );
    assert!(r.restore_offer().is_none());
    let u = p.udid();
    let a = b.store.applies(&u).unwrap()[0].clone();
    assert!(tidy_core::pending(&b.store.records(&u, &a).unwrap()).is_some());
    assert!(b.store.try_lock(&u).unwrap().is_some());
    assert_eq!(p.send_calls(), 1);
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

// ---- Review round 2 (PR 15) ---------------------------------------------------------------------

/// Rename the first folder on the phone to `name`.
fn rename_first_folder(d: &mut SimDevice, name: &str) {
    let folder = d
        .state_mut()
        .pages
        .iter_mut()
        .flat_map(|p| p.slots.iter_mut())
        .find(|s| s.icon.is_folder())
        .expect("the Demo has a folder");
    folder.icon.raw.insert("displayName".into(), name.into());
}

fn first_folder_name(p: &SimPhone) -> String {
    p.sim()
        .device()
        .state()
        .pages
        .iter()
        .flat_map(|pg| pg.slots.iter())
        .find(|s| s.icon.is_folder())
        .and_then(|s| s.icon.raw.get("displayName"))
        .and_then(|v| v.as_string())
        .expect("a named folder")
        .to_owned()
}

/// A write a known side effect turned into `RecoveryRequired`, and its Restore offer.
async fn offer_after_a_side_effect(p: &SimPhone, b: &Bench) -> RestoreOffer {
    side_effect_report(p, b).await.take_restore_offer().unwrap()
}

async fn side_effect_report(p: &SimPhone, b: &Bench) -> Report {
    let mut s = drafted(p).await;
    p.hooks()
        .after_send
        .push((1, Box::new(library_app_appended)));
    let r = b.run_with(p, &mut s, cfg(2), None).await.unwrap();
    needs_a_human(&r, p);
    r
}

/// Review round 2, finding 1: a person renamed a folder, and another client of the phone saw
/// it, while the Restore saved its backup. The Restore sent the old backup over the rename and
/// said `Restored`. The phone's answers are checked again right before the send.
#[tokio::test(start_paused = true)]
async fn review2_a_restore_refuses_an_edit_seen_while_it_saved_its_backup() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    let hooked = HookedBackups::new(b.backups.clone(), || {
        someone_renames_a_folder(p.sim().device_mut());
        p.peek();
    });
    let r = restore_on(&p, &b.stores_with(&hooked), offer, cfg(2)).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Drift));
    assert_eq!(p.sends(), 1, "the write only: the Restore sent nothing");
    assert_eq!(first_folder_name(&p), "Renamed by hand");
    let applies = b.store.applies(&p.udid()).unwrap();
    for a in &applies {
        let rec = b.store.records(&p.udid(), a).unwrap();
        assert_eq!(tidy_core::pending(&rec), None, "every journal is closed");
    }
}

/// Finding 1 for an apply: the same edit, seen while the apply saved its backup.
#[tokio::test(start_paused = true)]
async fn review2_an_apply_refuses_an_edit_seen_while_it_saved_its_backup() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let mut s = drafted(&p).await;
    let hooked = HookedBackups::new(b.backups.clone(), || {
        someone_renames_a_folder(p.sim().device_mut());
        p.peek();
    });
    let r = apply_on(&p, &b.stores_with(&hooked), &mut s, cfg(2)).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Drift));
    assert_eq!(p.sends(), 0);
    assert_eq!(first_folder_name(&p), "Renamed by hand");
}

/// Review round 2, finding 2 (live): every readback was superseded by a newer answer before it
/// was used. The apply ended `RecoveryRequired(Unreadable)`, but the session took the
/// superseded reply as its base. A base comes only from a reply that is still the last answer.
#[tokio::test(start_paused = true)]
async fn review2_a_superseded_readback_never_becomes_the_session_base() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let before = fingerprint(&canon(s.base()));
    // Reads: 1 the session, 2 the look, 3 and 4 the readbacks.
    for n in [3, 4] {
        p.hooks().after_read.push((
            n,
            Box::new(|d: &mut SimDevice| rename_first_folder(d, "Seen elsewhere")),
        ));
    }
    let r = Bench::new()
        .run_with(&p, &mut s, cfg(2), None)
        .await
        .unwrap();
    assert_eq!(
        r.outcome,
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable))
    );
    assert_eq!(p.sends(), 1);
    assert_eq!(
        fingerprint(&canon(s.base())),
        before,
        "the base is still the look's read"
    );
}

/// Review round 2, finding 2 (recovery): after a crash, the read of the target was superseded by
/// a newer edit before recovery used it, and recovery closed `Verified`.
#[tokio::test(start_paused = true)]
async fn review2_recovery_never_closes_on_a_superseded_read() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    let next = usize::try_from(p.reads()).unwrap() + 1;
    p.hooks().after_read.push((
        next,
        Box::new(|d: &mut SimDevice| rename_first_folder(d, "Seen elsewhere")),
    ));
    let rec = b.recover(&p).await;
    // The later reads see the rename. The first, superseded read still blocks closing.
    assert_eq!(rec[0].outcome, CHANGED);
    assert!(!rec[0].closed, "the journal stays open");
    assert_eq!(p.sends(), 1);
}

/// Review round 2, finding 3: two phones with the same content and the same backup id. An offer
/// made on the first phone restored the second one.
#[tokio::test(start_paused = true)]
async fn review2_a_restore_offer_only_restores_its_own_phone() {
    let one = phone_with_udid(Quirks::ios27_2(), "00000001-0000000000000001");
    let two = phone_with_udid(Quirks::ios27_2(), "00000002-0000000000000002");
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&one, &b).await;
    let theirs = offer_after_a_side_effect(&two, &b).await;
    assert_eq!(offer.backup(), theirs.backup(), "the same backup id");
    assert_eq!(offer.seen(), theirs.seen(), "the same content");
    let r = b.restore(&two, offer).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::OtherDevice));
    assert_eq!(two.sends(), 1, "the second phone's write only");
}

/// Finding 3: the backup the offer names now holds other content (a store set up again, say).
#[tokio::test(start_paused = true)]
async fn review2_a_restore_offer_only_sends_the_backup_it_showed() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    // Another state of this phone.
    let kept = p.sim().device().state().clone();
    someone_moves_an_app(p.sim().device_mut());
    let other = p.peek();
    *p.sim().device_mut().state_mut() = kept;
    let fresh = Bench {
        store: b.store.clone(),
        backups: tidy_engine::MemBackups::new(),
    };
    let id = tidy_core::Backups::save(&fresh.backups, &p.udid(), &other, common::now()).unwrap();
    assert_eq!(&id, offer.backup(), "the id the offer names");
    let r = fresh.restore(&p, offer).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::PlanChanged));
    assert_eq!(r.backup, None, "refused at the look: no backup, no intent");
    assert_eq!(p.sends(), 1, "the write only");
}

/// Review round 2, finding 4: the phone's reply has a top-level entry tidy does not model, so it
/// decodes view-only (G3). The Restore wrote over it.
#[tokio::test(start_paused = true)]
async fn review2_a_restore_refuses_a_view_only_phone() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let mut s = drafted(&p).await;
    p.hooks()
        .after_send
        .push((1, Box::new(library_app_appended)));
    // Reads: 1 the session, 2 the look; the readbacks and every read after are view-only.
    p.hooks().unknown_top_level_from = Some(3);
    let mut r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
    needs_a_human(&r, &p);
    let offer = r.take_restore_offer().unwrap();
    let r = b.restore(&p, offer).await;
    assert_eq!(
        r.outcome,
        Outcome::Aborted(AbortReason::ViewOnly(tidy_core::ReadOnly::UnknownTopLevel))
    );
    assert_eq!(p.sends(), 1, "the write only");
}

/// Review round 2, finding 5: a mismatch, then the state before again for the rest of the
/// window. The old step looked at the last read only and said `NotApplied`; the write may have
/// landed and been changed back. Fixed by PR 14's window rule; this proves it at the runner.
#[tokio::test(start_paused = true)]
async fn review2_a_mismatch_in_the_window_is_never_not_applied() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let name = first_folder_name(&p);
    p.hooks().lost.push(1);
    // Reads: 1 the session, 2 the look, 3 to 5 the readbacks.
    p.hooks().before_read.push((
        3,
        Box::new(|d: &mut SimDevice| rename_first_folder(d, "Briefly else")),
    ));
    p.hooks().before_read.push((
        4,
        Box::new(move |d: &mut SimDevice| rename_first_folder(d, &name)),
    ));
    let r = Bench::new()
        .run_with(&p, &mut s, cfg(3), None)
        .await
        .unwrap();
    assert_eq!(r.outcome, CHANGED);
    assert_eq!(p.sends(), 1, "no automatic send");
}

#[tokio::test(start_paused = true)]
async fn review3_the_difference_and_restore_offer_describe_the_same_read() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let name = first_folder_name(&p);
    p.hooks().lost.push(1);
    // Reads 3 and 4 are the two readbacks after the lost send.
    p.hooks()
        .before_read
        .push((3, Box::new(someone_renames_a_folder)));
    p.hooks()
        .before_read
        .push((4, Box::new(move |d| rename_first_folder(d, &name))));
    let r = Bench::new()
        .run_with(&p, &mut s, cfg(2), None)
        .await
        .unwrap();
    assert_eq!(r.outcome, CHANGED);
    assert!(r.difference().is_empty(), "the final read saw the old name");
    assert_eq!(
        r.restore_offer().unwrap().seen().content,
        p.peek().content_digest()
    );
    assert_eq!(p.send_calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_match_followed_by_the_state_before_keeps_the_draft() {
    let p = phone(Quirks::ios26_6());
    let state_before = p.sim().device().state().clone();
    let mut s = drafted(&p).await;
    let base_before = canon(s.base());
    let draft = canon(s.layout());
    p.hooks()
        .before_read
        .push((4, Box::new(move |d| *d.state_mut() = state_before.clone())));
    let r = Bench::new()
        .run_with(&p, &mut s, cfg(2), None)
        .await
        .unwrap();
    assert_eq!(r.outcome, CHANGED);
    assert_eq!(canon(s.base()), base_before);
    assert_eq!(canon(s.layout()), draft);
    assert_eq!(p.send_calls(), 1);
}

/// Review round 2, finding 6: a pin moves from cell 10 to 20 with the order unchanged, and the
/// send is lost. The readback cannot show pins, so the outcome is `Verified` with unknown pins;
/// the page still claimed its cells because the draft pinned it.
#[tokio::test(start_paused = true)]
async fn review2_a_page_with_unknown_pins_claims_no_cells() {
    let p = phone(Quirks::ideal());
    let mut s = session(&p).await;
    let first = common::movable(s.layout())
        .into_iter()
        .find(|(page, _)| *page == 0)
        .unwrap()
        .1;
    s.pin(&first, Cell::new(10).unwrap()).unwrap();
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
    s.pin(&first, Cell::new(20).unwrap()).unwrap();
    p.hooks().lost.push(2);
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
    assert!(
        r.cells_not_claimed.contains(&0),
        "{:?}",
        r.cells_not_claimed
    );
}

// ---- review of PR 17 -------------------------------------------------------------------------

/// A store with faults on chosen journals: `ghost` is listed but has no file (it vanished
/// between the listing and the read), the append of `append_fails` fails before it writes, and
/// the append of `append_then_fails` writes the line and then reports an error.
struct Faulty {
    store: tidy_engine::MemStore,
    ghost: Option<tidy_engine::ApplyId>,
    append_fails: Option<tidy_engine::ApplyId>,
    append_then_fails: Option<tidy_engine::ApplyId>,
}

impl Faulty {
    fn new(store: &tidy_engine::MemStore) -> Self {
        Self {
            store: store.clone(),
            ghost: None,
            append_fails: None,
            append_then_fails: None,
        }
    }
}

impl Locks for Faulty {
    fn try_lock(&self, u: &tidy_core::Udid) -> Result<Option<tidy_engine::WriteLock>, StoreError> {
        self.store.try_lock(u)
    }
}

impl Journals for Faulty {
    fn begin(
        &self,
        u: &tidy_core::Udid,
        a: &tidy_engine::ApplyId,
        r: &Record,
    ) -> Result<(), StoreError> {
        self.store.begin(u, a, r)
    }

    fn append(
        &self,
        u: &tidy_core::Udid,
        a: &tidy_engine::ApplyId,
        r: &Record,
    ) -> Result<(), StoreError> {
        if self.append_fails.as_ref() == Some(a) {
            return Err(StoreError::Io(std::io::ErrorKind::Other));
        }
        self.store.append(u, a, r)?;
        if self.append_then_fails.as_ref() == Some(a) {
            return Err(StoreError::Unconfirmed);
        }
        Ok(())
    }

    fn records(
        &self,
        u: &tidy_core::Udid,
        a: &tidy_engine::ApplyId,
    ) -> Result<Vec<Record>, StoreError> {
        self.store.records(u, a)
    }

    fn applies(&self, u: &tidy_core::Udid) -> Result<Vec<tidy_engine::ApplyId>, StoreError> {
        let mut out = self.store.applies(u)?;
        out.extend(self.ghost.clone());
        out.sort();
        Ok(out)
    }
}

impl PinLedger for Faulty {
    fn load(&self, u: &tidy_core::Udid) -> Result<tidy_core::PinBook, StoreError> {
        self.store.load(u)
    }

    fn save(&self, book: &tidy_core::PinBook) -> Result<(), StoreError> {
        self.store.save(book)
    }
}

/// An apply cut short right after its send, on a phone where a stray web clip shows up after a
/// write: recovery finds a third state (`Changed`).
async fn crashed_into_a_third_state(p: &SimPhone, b: &Bench) -> tidy_engine::ApplyId {
    let mut s = drafted(p).await;
    b.run_with(p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    b.store.applies(&p.udid()).unwrap().remove(0)
}

/// Review of PR 17, P1 finding 1: the live Restore offer lived only in the report. A caller
/// that dropped it (a crash, a closed window) never saw it again: recovery returned nothing.
#[tokio::test(start_paused = true)]
async fn p17_a_dropped_live_restore_offer_comes_back_from_recovery() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    drop(side_effect_report(&p, &b).await);
    for round in 0..2 {
        let rec = b.recover(&p).await;
        assert_eq!(rec.len(), 1, "round {round}: {rec:?}");
        assert_eq!(rec[0].outcome, CHANGED, "round {round}");
        assert!(
            rec[0].offer.is_some(),
            "round {round}: the offer is durable"
        );
    }
    assert_eq!(p.sends(), 1, "recovery never writes");
}

/// Review of PR 17, P1 finding 1: recovery closed a journal as `Changed` and returned the
/// offer once. The next recovery returned nothing.
#[tokio::test(start_paused = true)]
async fn p17_a_dropped_recovery_offer_comes_back() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let a = crashed_into_a_third_state(&p, &b).await;
    for round in 0..2 {
        let rec = b.recover(&p).await;
        assert_eq!(rec.len(), 1, "round {round}: {rec:?}");
        assert_eq!(rec[0].apply, a);
        assert_eq!(rec[0].outcome, CHANGED, "round {round}");
        assert!(
            rec[0].offer.is_some(),
            "round {round}: the offer is durable"
        );
    }
}

/// Review of PR 17, P1 finding 1: the end line was written, then the store reported an error.
/// Recovery gave no offer, and the next one skipped the ended journal: the offer was lost.
#[tokio::test(start_paused = true)]
async fn p17_an_error_after_the_end_line_keeps_the_offer() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let a = crashed_into_a_third_state(&p, &b).await;
    let mut store = Faulty::new(&b.store);
    store.append_then_fails = Some(a.clone());
    let rec = tidy_engine::recover(
        &p,
        &tidy_engine::Stores::new(&b.backups, &store),
        &p.udid(),
        &cfg(2),
    )
    .await
    .unwrap();
    assert_eq!(rec[0].store_error, Some(StoreError::Unconfirmed));
    let rec = b.recover(&p).await;
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert_eq!(rec[0].apply, a);
    assert!(rec[0].offer.is_some(), "the offer is not lost");
}

/// Review of PR 17, mutation (d): the end line of a later journal fails to append. The earlier
/// journal's offer still reaches the caller, and the later journal gets its own entry.
#[tokio::test(start_paused = true)]
async fn p17_a_failed_end_line_on_a_later_journal_keeps_the_earlier_offer() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let a = crashed_into_a_third_state(&p, &b).await;
    let u = p.udid();
    let later = tidy_engine::ApplyId::parse("zz-later").unwrap();
    b.store
        .set_journal_bytes(&u, &later, b.store.journal_bytes(&u, &a).unwrap());
    let mut store = Faulty::new(&b.store);
    store.append_fails = Some(later.clone());
    let rec = tidy_engine::recover(
        &p,
        &tidy_engine::Stores::new(&b.backups, &store),
        &u,
        &cfg(2),
    )
    .await
    .expect("recovery reports each journal");
    assert_eq!(rec.len(), 2, "{rec:?}");
    assert_eq!(rec[0].apply, a);
    assert_eq!(rec[0].outcome, CHANGED);
    assert!(rec[0].closed);
    assert!(rec[0].offer.is_some(), "the earlier offer is kept");
    assert_eq!(rec[1].apply, later);
    assert_eq!(
        rec[1].store_error,
        Some(StoreError::Io(std::io::ErrorKind::Other))
    );
    assert!(!rec[1].closed);
    assert!(rec[1].offer.is_none());
    assert!(tidy_core::pending(&b.store.records(&u, &later).unwrap()).is_some());
}

/// Review of PR 17, P1 finding 2: a window of one read with no wait passed the config check.
/// A write SpringBoard shows one read late was then judged on one old reply.
#[tokio::test(start_paused = true)]
async fn p17_a_window_below_the_floor_sends_nothing() {
    for (readbacks, first_delay, interval) in [
        (1, Duration::ZERO, Duration::ZERO),
        (0, Duration::ZERO, Duration::ZERO),
        (1, Duration::from_secs(3), Duration::from_secs(3)),
        (2, Duration::ZERO, Duration::from_secs(1)),
    ] {
        let p = phone(Quirks::ios26_6());
        let mut s = drafted(&p).await;
        let b = Bench::new();
        let bad = ApplyConfig {
            readbacks,
            first_delay,
            interval,
            ..cfg(2)
        };
        let r = b.run_with(&p, &mut s, bad, None).await.unwrap();
        assert!(
            matches!(r.outcome, Outcome::Aborted(AbortReason::Config(_))),
            "{bad:?}: {:?}",
            r.outcome
        );
        assert_eq!(p.send_calls(), 0, "{bad:?}");
        assert_eq!(b.store.applies(&p.udid()).unwrap(), vec![], "{bad:?}");
    }
}

/// Review of PR 17, P1 finding 2: a journal whose window is one read with no wait. The write
/// landed but shows one read late; recovery saw one old reply and closed `NotApplied`.
#[tokio::test(start_paused = true)]
async fn p17_recovery_refuses_a_journal_below_the_floor() {
    let mut q = Quirks::ios26_6();
    q.apply_delay_reads = 1;
    let p = phone(q);
    let mut s = drafted(&p).await;
    let b = Bench::new();
    b.run_with(&p, &mut s, cfg(2), Some(7)).await.unwrap_err();
    let u = p.udid();
    let a = b.store.applies(&u).unwrap().remove(0);
    let mut intent = b.store.records(&u, &a).unwrap().remove(0);
    if let Record::Intent { settle, .. } = &mut intent {
        *settle = tidy_core::SettlePolicy {
            readbacks: std::num::NonZeroU8::MIN,
            interval: Duration::ZERO,
        };
    }
    b.store
        .set_journal_bytes(&u, &a, intent.encode().into_bytes());
    let rec = b.recover(&p).await;
    assert_ne!(rec[0].outcome, Outcome::NotApplied, "the write landed");
    assert!(!rec[0].closed, "{rec:?}");
    assert!(matches!(
        rec[0].store_error,
        Some(StoreError::Journal(JournalError::Corrupt(1)))
    ));
}

/// Review of PR 17, P2 finding 4: a journal that vanished between the listing and the read
/// read as no records. Recovery dropped it silently, and an apply went ahead.
#[tokio::test(start_paused = true)]
async fn p17_a_journal_that_vanished_after_the_listing_needs_attention() {
    let p = phone(Quirks::ios26_6());
    let b = Bench::new();
    let mut store = Faulty::new(&b.store);
    store.ghost = Some(tidy_engine::ApplyId::parse("ghost").unwrap());
    let stores = tidy_engine::Stores::new(&b.backups, &store);
    let rec = tidy_engine::recover(&p, &stores, &p.udid(), &cfg(2))
        .await
        .unwrap();
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert_eq!(rec[0].apply.as_str(), "ghost");
    assert!(rec[0].store_error.is_some());
    assert!(!rec[0].closed);
    let mut s = drafted(&p).await;
    let r = apply_on(&p, &stores, &mut s, cfg(2)).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Unresolved));
    assert_eq!(p.send_calls(), 0);
}

/// Review of PR 17, P2 finding 5: the per-call deadline had no cap. A config with an hour per
/// call held the write lock for hours on a phone that stalls.
#[tokio::test(start_paused = true)]
async fn p17_a_deadline_past_the_cap_takes_no_lock() {
    let long = ApplyConfig {
        deadline: Duration::from_secs(3600),
        ..cfg(2)
    };
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let mut s = drafted(&p).await;
    let r = b.run_with(&p, &mut s, long, None).await.unwrap();
    assert!(
        matches!(r.outcome, Outcome::Aborted(AbortReason::Config(_))),
        "{:?}",
        r.outcome
    );
    assert_eq!(p.send_calls(), 0);
    let offer = offer_after_a_side_effect(&p, &b).await;
    let r = b.restore_with(&p, offer, long, None).await.unwrap();
    assert!(
        matches!(r.outcome, Outcome::Aborted(AbortReason::Config(_))),
        "{:?}",
        r.outcome
    );
    assert_eq!(p.send_calls(), 1, "only the write");
    let start = tokio::time::Instant::now();
    let reads = p.reads();
    let rec = tidy_engine::recover(&p, &b.stores(), &p.udid(), &long).await;
    assert!(rec.is_err(), "{rec:?}");
    assert_eq!(p.reads(), reads);
    assert_eq!(start.elapsed(), Duration::ZERO);
}

/// Review of PR 17, P2 finding 5: one recovery read every pending journal in one run, each for
/// its whole window, all under one lock: three journals at the caps held it for an hour.
#[tokio::test(start_paused = true)]
async fn p17_one_recovery_holds_the_lock_for_a_bounded_time() {
    let p = phone(Quirks::ios26_6());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    let at_caps = ApplyConfig {
        interval: tidy_core::SettlePolicy::MAX_INTERVAL,
        first_delay: tidy_core::SettlePolicy::MAX_INTERVAL,
        ..cfg(tidy_core::SettlePolicy::MAX_READBACKS)
    };
    b.run_with(&p, &mut s, at_caps, Some(7)).await.unwrap_err();
    let u = p.udid();
    let a = b.store.applies(&u).unwrap().remove(0);
    let bytes = b.store.journal_bytes(&u, &a).unwrap();
    for id in ["zz-1", "zz-2"] {
        let id = tidy_engine::ApplyId::parse(id).unwrap();
        b.store.set_journal_bytes(&u, &id, bytes.clone());
    }
    let start = tokio::time::Instant::now();
    let rec = b.recover(&p).await;
    let held = start.elapsed();
    assert_eq!(rec.len(), 3, "every journal has an entry");
    assert!(
        held <= tidy_core::SettlePolicy::MAX_HOLD,
        "held the lock {held:?}"
    );
    let open = rec.iter().filter(|r| !r.closed).count();
    assert!(open >= 1, "the rest waits for the next recovery: {rec:?}");
    // The next recoveries close the rest, one budget each.
    for _ in 0..3 {
        b.recover(&p).await;
    }
    assert!(b.recover(&p).await.iter().all(|r| r.closed));
}

/// The offer of `source`'s journal is closed by `d`.
fn decided(b: &Bench, p: &SimPhone, source: &tidy_engine::ApplyId, d: tidy_core::Decision) {
    let records = b.store.records(&p.udid(), source).unwrap();
    assert_eq!(
        tidy_core::OfferState::of(&records),
        tidy_core::OfferState::Decided(d),
        "{records:?}"
    );
    assert!(
        matches!(records.last(), Some(Record::Decided { decision, .. }) if *decision == d),
        "{records:?}"
    );
}

/// Review of PR 17, P1 finding 1: "keep the phone as it is" is a recorded decision. Recovery
/// offers it no more, and an older copy of the offer can neither be kept again nor restored.
#[tokio::test(start_paused = true)]
async fn p17_keeping_the_phone_as_it_is_closes_the_offer() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    let source = offer.source().clone();
    let again = b.recover(&p).await.remove(0).offer.unwrap();
    assert_eq!(again.source(), &source);
    tidy_engine::keep_current(&b.stores(), offer).unwrap();
    decided(&b, &p, &source, tidy_core::Decision::Kept);
    assert_eq!(b.recover(&p).await, vec![]);
    let reads = p.reads();
    let r = b.restore(&p, again).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::OfferClosed));
    assert_eq!(p.send_calls(), 1, "only the write");
    assert_eq!(p.reads(), reads, "refused before any read of the phone");
    let again = side_effect_offer_from_recovery(&p, &b).await;
    tidy_engine::keep_current(&b.stores(), again).unwrap();
}

/// A new write that ends `Changed` on `p`, its report dropped: the offer as recovery gives it.
async fn side_effect_offer_from_recovery(p: &SimPhone, b: &Bench) -> RestoreOffer {
    let mut s = drafted(p).await;
    p.hooks().after_send.push((
        usize::try_from(p.send_calls()).unwrap() + 1,
        Box::new(library_app_appended),
    ));
    let r = b.run_with(p, &mut s, cfg(2), None).await.unwrap();
    assert_eq!(r.outcome, CHANGED);
    let mut offers: Vec<RestoreOffer> = b
        .recover(p)
        .await
        .into_iter()
        .filter_map(|r| r.offer)
        .collect();
    assert_eq!(offers.len(), 1);
    offers.remove(0)
}

/// Review of PR 17, P1 finding 1: a Restore that lands closes its offer.
#[tokio::test(start_paused = true)]
async fn p17_a_restore_that_lands_closes_the_offer() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    let source = offer.source().clone();
    let r = b.restore(&p, offer).await;
    assert!(matches!(r.outcome, Outcome::Restored { .. }), "{r:?}");
    assert_eq!(r.store_error, None);
    decided(&b, &p, &source, tidy_core::Decision::Restored);
    assert_eq!(b.recover(&p).await, vec![]);
    assert_eq!(p.sends(), 2);
}

/// A Restore refused because the phone changed keeps the offer open. Recovery offers it again
/// as the journal holds it: `seen` is the state the apply saw, never refreshed (second review of
/// PR 17, P1-2), so a new Restore of it is refused too. The human keeps the phone as it is.
#[tokio::test(start_paused = true)]
async fn p17_a_refused_restore_keeps_the_offer_and_never_refreshes_it() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    let seen = offer.seen();
    someone_moves_an_app(p.sim().device_mut());
    let r = b.restore(&p, offer).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Drift));
    let rec = b.recover(&p).await;
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert!(rec[0].closed, "an open offer blocks no write");
    let offer = rec.into_iter().next().unwrap().offer.unwrap();
    assert_eq!(offer.seen(), seen, "the state shown with the offer");
    assert_ne!(seen, session(&p).await.observed());
    assert!(!offer.pins_known());
    let r = b.restore(&p, offer).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Drift));
    assert_eq!(p.sends(), 1, "only the write");
    let offer = b.recover(&p).await.remove(0).offer.unwrap();
    tidy_engine::keep_current(&b.stores(), offer).unwrap();
    assert_eq!(b.recover(&p).await, vec![]);
}

/// An open offer needs no read of the phone: recovery offers it also when the phone does not
/// answer, and reads nothing for it.
#[tokio::test(start_paused = true)]
async fn p17_an_open_offer_comes_back_without_a_read_of_the_phone() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    drop(side_effect_report(&p, &b).await);
    p.hooks().identify_fail = 1;
    let reads = p.reads();
    let rec = b.recover(&p).await;
    assert_eq!(rec[0].outcome, CHANGED);
    assert!(rec[0].offer.is_some());
    assert_eq!(p.reads(), reads);
}

/// An open offer blocks no new write. A later apply that verifies supersedes it (second review
/// of PR 17, P1-2): restoring the old backup would undo the later write.
#[tokio::test(start_paused = true)]
async fn p17_an_open_offer_blocks_no_new_write_and_a_verified_one_supersedes_it() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let mut first = side_effect_report(&p, &b).await;
    let offer = first.take_restore_offer().unwrap();
    let source = offer.source().clone();
    let mut s = drafted(&p).await;
    let r = b.run_with(&p, &mut s, cfg(2), None).await.unwrap();
    assert!(verified(&r.outcome), "{:?}", r.outcome);
    decided(&b, &p, &source, tidy_core::Decision::Superseded);
    assert_eq!(b.recover(&p).await, vec![]);
    let r = b.restore(&p, offer).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::OfferClosed));
    assert!(matches!(
        tidy_engine::keep_current(&b.stores(), side_effect_offer_from_recovery(&p, &b).await),
        Ok(())
    ));
}

/// Review of PR 17, P2 finding 5: the reply wait of a send adds to the lock time. Past its cap
/// nothing runs.
#[tokio::test(start_paused = true)]
async fn p17_a_reply_wait_past_the_cap_takes_no_lock() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let b = Bench::new();
    let mut ids = common::uuids();
    let now = common::now;
    let r = tidy_engine::apply(
        &p,
        &b.stores(),
        tidy_engine::ApplyRequest {
            id: common::apply_id(),
            udid: p.udid(),
            approved: tidy_engine::Approval::of(&p.udid(), &s),
            session: &mut s,
            flags: tidy_core::WireFlags::default(),
            policy: tidy_core::ReadbackPolicy::default(),
            helpers: tidy_core::HelperList::default(),
            config: cfg(2),
            reply_wait: ApplyConfig::MAX_REPLY_WAIT + Duration::from_nanos(1),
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
        Outcome::Aborted(AbortReason::Config(
            tidy_core::ConfigError::ReplyWaitTooLong
        ))
    );
    assert_eq!((r.effects, p.send_calls(), p.reads()), (0, 0, 1));
}

/// A Restore cut short after its send: recovery closes its journal `Restored`, and closes the
/// offer its intent names, before that end line (second review of PR 17, P1-2).
#[tokio::test(start_paused = true)]
async fn p17_a_recovered_restore_closes_its_offer() {
    // No stray web clip after the Restore's write (ios27_2 adds one).
    let p = phone(Quirks::ios26_6());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    let source = offer.source().clone();
    b.restore_with(&p, offer, cfg(2), Some(7))
        .await
        .unwrap_err();
    let rec = b.recover(&p).await;
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert!(
        matches!(rec[0].outcome, Outcome::Restored { .. }),
        "{rec:?}"
    );
    assert!(rec[0].offer.is_none());
    decided(&b, &p, &source, tidy_core::Decision::Restored);
    assert_eq!(b.recover(&p).await, vec![]);
}

/// The phone's grid turns between 4 and 5 columns; the icon lists stay.
fn the_grid_turns(d: &mut SimDevice) {
    let g = d.state().grid;
    let cols = if g.cols() == 4 { 5 } else { 4 };
    d.state_mut().grid =
        tidy_sim::model::Grid::new(cols, g.rows(), g.dock(), g.folder_cols(), g.folder_rows())
            .unwrap();
}

/// Review r3 of PR 16, P1-1: the offer showed the phone on 4 columns. The phone goes to 5
/// columns with the same icon lists: another state. The Restore sends nothing.
#[tokio::test(start_paused = true)]
async fn p16r3_a_restore_refuses_a_grid_only_change() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let offer = offer_after_a_side_effect(&p, &b).await;
    let seen = offer.seen();
    the_grid_turns(p.sim().device_mut());
    assert_eq!(
        p.peek().content_digest(),
        seen.content,
        "the same icon lists"
    );
    let sends = p.send_calls();
    let r = b.restore(&p, offer).await;
    assert_eq!(r.outcome, Outcome::Aborted(AbortReason::Drift));
    assert_eq!(p.send_calls(), sends);
    let offer = b.recover(&p).await.into_iter().find_map(|r| r.offer);
    assert_eq!(offer.map(|o| o.seen()), Some(seen), "the offer stays");
}

/// Review r3 of PR 16: an approval binds the grid it was planned on. The phone goes to 5
/// columns after the approval; nothing is sent.
#[tokio::test(start_paused = true)]
async fn p16r3_an_approval_binds_its_grid() {
    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let approved = tidy_engine::Approval::of(&p.udid(), &s);
    assert_eq!(approved.base(), s.observed());
    the_grid_turns(p.sim().device_mut());
    let r = Bench::new().run(&p, &mut s).await;
    assert!(matches!(r.outcome, Outcome::Aborted(_)), "{:?}", r.outcome);
    assert_eq!(p.send_calls(), 0);
}

/// Review r3 of PR 16, P2-3: the report names how each read of the window was judged, so the
/// app can describe the read history behind `Changed`.
#[tokio::test(start_paused = true)]
async fn p16r3_the_report_names_each_read_of_the_window() {
    let p = phone(Quirks::ios27_2());
    let b = Bench::new();
    let r = side_effect_report(&p, &b).await;
    assert_eq!(r.reads().len(), 2, "{:?}", r.reads());
    assert!(
        r.reads().iter().all(|s| *s == tidy_core::Seen::Mismatch),
        "{:?}",
        r.reads()
    );
    let last = r.last_read().expect("the window's last read");
    assert_eq!(last, r.restore_offer().unwrap().seen());

    let p = phone(Quirks::ios27_2());
    let mut s = drafted(&p).await;
    let r = Bench::new().run(&p, &mut s).await;
    assert!(
        matches!(r.outcome, Outcome::Verified { .. }),
        "{:?}",
        r.outcome
    );
    assert!(
        r.reads()
            .iter()
            .all(|s| matches!(s, tidy_core::Seen::Match { .. })),
        "{:?}",
        r.reads()
    );
    assert_eq!(
        r.last_read(),
        Some(s.observed()),
        "the session took the last read"
    );
}
