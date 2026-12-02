//! Invariants 9 and 10 of O§13, on the fake SpringBoard and tokio's paused clock.
//!
//! - 9, crash enumeration: for a random plan and fault script, stop the apply after each of its
//!   effects in turn (exhaustive, not sampled), then run recovery. When the whole run ends
//!   `RecoveryRequired`, the Restore a human approves is crashed after each of its effects too.
//! - 10, apply twice: the second run of an approved plan is `AlreadyApplied`, and the sim's log
//!   shows one `setIconState`.
//!
//! The oracles never use engine or core code: the sim's own log counts sends, and the expected
//! phone is the moves made on the sim's own page lists. "Strict" compares the sim's state: the
//! dock and every page as id lists, every folder's name and nested pages read from the folder
//! itself (a folder's cached id keeps its first name, so a rename does not change it), and every
//! app's dictionary as SpringBoard keeps it, but for `iconModDate` (so a changed `bundleVersion`
//! counts).
//! Asserted:
//!
//! - never more than one send per approved apply or Restore, and none by recovery;
//! - `Verified`, `Restored`, `AlreadyApplied` and `NotApplied` only when the sim's state holds
//!   the target, the backup or the state before strictly; nothing sent means the sim's state is
//!   untouched, field for field;
//! - after `RecoveryRequired`, no send without a new approval: recovery again, or the old
//!   approval run again, sends nothing.

#![allow(clippy::many_single_char_names)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use common::{Bench, Shape, SimPhone, edit_move, session, shape, widgets_alone};
use proptest::prelude::*;
use tidy_core::{
    ApplyConfig, Backups, Device, Ended, FailKind, Outcome, Record, Recovery, Session,
};
use tidy_engine::{Journals, RestoreOffer};
use tidy_sim::{Icon, IconKind, Quirks, SbState, SimDevice, Slot};

fn profile(i: usize) -> Quirks {
    match i % 4 {
        0 => Quirks::ios26_6(),
        1 => Quirks::ios27_0(),
        2 => Quirks::ios27_2(),
        _ => Quirks::ideal(),
    }
}

/// One move: the `n`-th movable app to page `to` at `index` (see `edit_move`).
type Move = (usize, usize, usize);

fn arb_moves() -> impl Strategy<Value = Vec<Move>> {
    proptest::collection::vec((0usize..64, 0usize..8, 0usize..12), 1..3)
}

/// The moves on the session, each to another page that holds no widget (a widget stays alone
/// on its page, K8). `None` when one does not apply.
fn draft(s: &mut Session, moves: &[Move]) -> Option<Vec<(String, usize, usize)>> {
    let mut done = Vec::new();
    for &(n, to, index) in moves {
        let all = common::movable(s.layout());
        let (from, id) = all.get(n % all.len().max(1))?.clone();
        let targets: Vec<usize> = s
            .layout()
            .pages()
            .iter()
            .enumerate()
            .filter(|(i, p)| {
                *i != from
                    && p.tiles()
                        .iter()
                        .all(|t| matches!(t, tidy_core::Tile::Icon(_) | tidy_core::Tile::Folder(_)))
            })
            .map(|(i, _)| i)
            .collect();
        let to = *targets.get(to % targets.len().max(1))?;
        let at = index % (s.layout().pages()[to].tiles().len() + 1);
        if !edit_move(s, n, to, at) {
            return None;
        }
        let tidy_core::ItemId::Display(d) = id else {
            return None;
        };
        done.push((d.as_str().to_owned(), to, at));
    }
    Some(done)
}

/// The moves made on the sim's own page lists: the expected phone after the write.
fn expected(before: &Shape, moves: &[(String, usize, usize)]) -> Shape {
    let mut pages = before.pages.clone();
    for (id, to, at) in moves {
        for p in &mut pages {
            p.retain(|x| x != id);
        }
        pages[*to].insert(*at, id.clone());
    }
    Shape {
        dock: before.dock.clone(),
        pages: pages.into_iter().filter(|p| !p.is_empty()).collect(),
    }
}

/// Every app's dictionary, by id, as the sim keeps it, less `iconModDate`: the phone sets that
/// one on a write and may cut its fraction (spec, P-volatile), and no user sees it.
fn apps(s: &SbState) -> BTreeMap<String, plist::Dictionary> {
    let mut out = BTreeMap::new();
    let mut todo: Vec<&Icon> = s.dock.iter().collect();
    todo.extend(
        s.pages
            .iter()
            .flat_map(|p| p.slots.iter().map(|sl| &sl.icon)),
    );
    while let Some(i) = todo.pop() {
        match &i.kind {
            IconKind::App => {
                let mut d = i.raw.clone();
                d.remove("iconModDate");
                out.insert(i.id.clone(), d);
            }
            IconKind::Folder(pages) => todo.extend(pages.iter().flatten()),
            _ => {}
        }
    }
    out
}

/// One folder as the sim holds it: its name and its pages as id lists.
type FolderView = (Option<String>, Vec<Vec<String>>);

/// Every folder of the dock and the pages, sorted: moves of apps between pages never move a
/// folder into another, so the sorted list stays the same unless a folder changed.
fn folders(s: &SbState) -> Vec<FolderView> {
    let mut out = Vec::new();
    let mut todo: Vec<&Icon> = s.dock.iter().collect();
    todo.extend(
        s.pages
            .iter()
            .flat_map(|p| p.slots.iter().map(|sl| &sl.icon)),
    );
    while let Some(i) = todo.pop() {
        if let IconKind::Folder(pages) = &i.kind {
            let name = i
                .raw
                .get("displayName")
                .and_then(|v| v.as_string())
                .map(str::to_owned);
            let ids = pages
                .iter()
                .map(|p| p.iter().map(|c| c.id.clone()).collect())
                .collect();
            out.push((name, ids));
            todo.extend(pages.iter().flatten());
        }
    }
    out.sort();
    out
}

/// The sim holds `want` strictly: the same shape, every folder and every app as it was `before`.
fn holds(now: &SbState, want: &Shape, before: &SbState) -> bool {
    shape(now) == *want && folders(now) == folders(before) && apps(now) == apps(before)
}

#[derive(Clone, Copy, Debug)]
enum Script {
    Clean,
    /// The link drops right after the send applied (P23).
    UncertainSend,
    /// The write is lost: it never lands and its outcome is unknown.
    LostSend,
    /// The send applies and then never answers: its deadline makes it uncertain.
    StalledSend,
    /// The write shows only from the third read (P24).
    DelayedReads,
    /// SpringBoard (or the user) appends a library app right after the write.
    SideEffect,
    /// The user moves an app right after the write landed.
    UserEdit,
    /// An app updates right after the write landed: only its `bundleVersion` changes.
    AppUpdated,
    /// The user renames a folder right after the write landed. The folder's cached id stays.
    FolderRenamed,
}

fn arb_script() -> impl Strategy<Value = Script> {
    prop_oneof![
        Just(Script::Clean),
        Just(Script::UncertainSend),
        Just(Script::LostSend),
        Just(Script::StalledSend),
        Just(Script::DelayedReads),
        Just(Script::SideEffect),
        Just(Script::UserEdit),
        Just(Script::AppUpdated),
        Just(Script::FolderRenamed),
    ]
}

fn last_icon_page(d: &mut SimDevice) -> &mut tidy_sim::Page {
    d.state_mut()
        .pages
        .iter_mut()
        .rev()
        .find(|p| p.slots.iter().all(|s| !s.icon.is_widget()))
        .unwrap()
}

fn add_library_app(d: &mut SimDevice) {
    let page = last_icon_page(d);
    let cell = page.slots.iter().map(|s| s.cell).max().map_or(0, |c| c + 1);
    page.slots.push(Slot {
        cell,
        icon: Icon::app("app.tidy.demo.recipes"),
    });
}

fn user_moves_an_app(d: &mut SimDevice) {
    let slot = last_icon_page(d).slots.remove(0);
    let first = d
        .state_mut()
        .pages
        .iter_mut()
        .find(|p| p.slots.iter().all(|s| !s.icon.is_widget()))
        .unwrap();
    let cell = first
        .slots
        .iter()
        .map(|s| s.cell)
        .max()
        .map_or(0, |c| c + 1);
    first.slots.push(Slot {
        cell,
        icon: slot.icon,
    });
}

fn app_updates(d: &mut SimDevice) {
    let app = d
        .state_mut()
        .pages
        .iter_mut()
        .flat_map(|p| p.slots.iter_mut())
        .find(|s| matches!(s.icon.kind, IconKind::App))
        .unwrap();
    app.icon.raw.insert("bundleVersion".into(), "9.9.9".into());
}

fn folder_renamed(d: &mut SimDevice) {
    let folder = d
        .state_mut()
        .pages
        .iter_mut()
        .flat_map(|p| p.slots.iter_mut())
        .find(|s| s.icon.is_folder())
        .unwrap();
    folder
        .icon
        .raw
        .insert("displayName".into(), "Renamed by hand".into());
}

fn arm(p: &SimPhone, script: Script) {
    let mut h = p.hooks();
    match script {
        Script::Clean | Script::DelayedReads => {}
        Script::UncertainSend => h.uncertain.push(1),
        Script::LostSend => h.lost.push(1),
        Script::StalledSend => h.stall_sends_applied.push(1),
        Script::SideEffect => h.after_send.push((1, Box::new(add_library_app))),
        Script::UserEdit => h.after_send.push((1, Box::new(user_moves_an_app))),
        Script::AppUpdated => h.after_send.push((1, Box::new(app_updates))),
        Script::FolderRenamed => h.after_send.push((1, Box::new(folder_renamed))),
    }
}

fn cfg() -> ApplyConfig {
    ApplyConfig {
        readbacks: 3,
        ..ApplyConfig::default()
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

struct Case {
    p: SimPhone,
    s: Session,
    before: SbState,
    target: Shape,
}

/// A fresh phone with the plan drafted. `None` when the plan does not apply to the layout.
async fn setup(q: usize, script: Script, moves: &[Move]) -> Option<Case> {
    let mut quirks = profile(q);
    if matches!(script, Script::DelayedReads) {
        quirks.apply_delay_reads = 2;
    }
    let p = SimPhone::new(widgets_alone(tidy_sim::fixture::demo()), quirks);
    let before = p.sim().device().state().clone();
    let mut s = session(&p).await;
    let done = draft(&mut s, moves)?;
    let target = expected(&shape(&before), &done);
    arm(&p, script);
    Some(Case {
        p,
        s,
        before,
        target,
    })
}

/// What a claim needs of the sim, strictly. `None`: the claim never holds here.
fn claim_holds(o: &Outcome, now: &SbState, target: &Shape, before: &SbState) -> Option<bool> {
    match o {
        Outcome::Verified { .. } | Outcome::AlreadyApplied => Some(holds(now, target, before)),
        Outcome::NotApplied => Some(holds(now, &shape(before), before)),
        Outcome::Failed(_) | Outcome::Aborted(_) => Some(true),
        Outcome::Restored { .. } => None,
    }
}

fn recovery_required(o: &Outcome) -> bool {
    matches!(o, Outcome::Failed(FailKind::RecoveryRequired(_)))
}

/// After `RecoveryRequired`, nothing is sent without a new approval: recovery again sends
/// nothing, and the old approval run again (a session on the state before, the same moves)
/// sends nothing either.
async fn no_send_without_a_new_approval(
    p: &SimPhone,
    b: &Bench,
    backup: &tidy_core::BackupId,
    moves: &[Move],
) -> Result<(), TestCaseError> {
    let calls = p.send_calls();
    b.recover(p).await;
    prop_assert_eq!(p.send_calls(), calls, "recovery sent");
    let old = b.backups.load(&p.udid(), backup).unwrap();
    let grid = p.read_grid().await.unwrap();
    let (mut s, _) = Session::read(&old, Arc::new(grid), p.looks()).unwrap();
    if draft(&mut s, moves).is_some() {
        let r = b.run_with(p, &mut s, cfg(), None).await.unwrap();
        prop_assert!(
            matches!(r.outcome, Outcome::Aborted(_)),
            "the old approval ran again: {:?}",
            r.outcome
        );
        prop_assert_eq!(p.send_calls(), calls, "the old approval sent again");
    }
    Ok(())
}

/// The Restore of `offer`, whole and crashed after each of its effects. Its claims hold
/// strictly against `back_to` (the state the backup holds), and it sends at most once.
async fn restore_holds(
    make: impl AsyncFn() -> (SimPhone, Bench, RestoreOffer),
    back_to: &SbState,
) -> Result<(), TestCaseError> {
    let want = shape(back_to);
    let (p, b, offer) = make().await;
    let calls = p.send_calls();
    let full = b.restore_with(&p, offer, cfg(), None).await.unwrap();
    prop_assert!(p.send_calls() <= calls + 1, "a Restore sent twice");
    let now = p.sim().device().state().clone();
    match &full.outcome {
        Outcome::Restored { .. } => prop_assert!(holds(&now, &want, back_to), "Restored, but not"),
        Outcome::Verified { .. } | Outcome::AlreadyApplied => {
            prop_assert!(false, "{:?}", full.outcome);
        }
        _ => {}
    }
    for k in 1..=full.effects {
        let (p, b, offer) = make().await;
        let calls = p.send_calls();
        let at_offer = p.sim().device().state().clone();
        let stopped = b.restore_with(&p, offer, cfg(), Some(k)).await;
        prop_assert!(stopped.is_err(), "k={k}: ended early");
        prop_assert!(p.send_calls() <= calls + 1);
        let sent = p.send_calls();
        let rec = b.recover(&p).await;
        prop_assert_eq!(p.send_calls(), sent, "k={}: recovery sent", k);
        let now = p.sim().device().state().clone();
        for r in &rec {
            match &r.outcome {
                Outcome::Restored { .. } => {
                    prop_assert!(holds(&now, &want, back_to), "k={k}: Restored, but not");
                }
                Outcome::NotApplied => prop_assert!(
                    holds(&now, &shape(&at_offer), &at_offer),
                    "k={k}: NotApplied, but not"
                ),
                Outcome::Failed(_) => {}
                o => prop_assert!(false, "k={k}: recovery of a Restore said {o:?}"),
            }
        }
    }
    Ok(())
}

/// The shrunk case of the seed `8a4a2908...` in `proptest_apply.proptest-regressions`, as a
/// named test. A write landed and the user moved an app right after it (`UserEdit`):
/// `RecoveryRequired`. The old approval, run again on a session of the backup, must not send.
/// Drift was checked on the canonical form of the approved base, and the phone's canonical form
/// was the base's while its content was not: no drift, and the stale approval was sent a
/// second time. Drift now compares the base's raw content digest.
#[test]
fn a_stale_approval_after_recovery_required_is_drift() {
    rt().block_on(async {
        let moves = [(31, 1, 0)];
        let Case { p, mut s, .. } = setup(1, Script::UserEdit, &moves).await.unwrap();
        let b = Bench::new();
        let full = b.run_with(&p, &mut s, cfg(), None).await.unwrap();
        assert_eq!(
            full.outcome,
            Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
        );
        b.recover(&p).await;
        let calls = p.send_calls();
        let old = b
            .backups
            .load(&p.udid(), full.backup.as_ref().unwrap())
            .unwrap();
        let grid = p.read_grid().await.unwrap();
        let (mut stale, _) = Session::read(&old, Arc::new(grid), p.looks()).unwrap();
        draft(&mut stale, &moves).unwrap();
        let now = session(&p).await;
        assert_eq!(
            tidy_core::fingerprint(&tidy_core::canon(now.base())),
            tidy_core::fingerprint(&tidy_core::canon(stale.base())),
            "the phone's canonical form is the stale base's"
        );
        assert_ne!(
            now.base_reply().content_digest(),
            stale.base_reply().content_digest()
        );
        // Review of PR 17, P1 finding 3: the same approval again, with the same id and the
        // same approved layout. The first try refreshed the session's base, and the second
        // was sent. Drift needs a fresh approval.
        let approved = tidy_engine::Approval::of(&p.udid(), &stale);
        let id = common::apply_id();
        for round in 0..2 {
            let mut ids = common::uuids();
            let now = common::now;
            let r = tidy_engine::apply(
                &p,
                &b.stores(),
                tidy_engine::ApplyRequest {
                    id: id.clone(),
                    udid: p.udid(),
                    session: &mut stale,
                    approved: approved.clone(),
                    flags: tidy_core::WireFlags::default(),
                    policy: tidy_core::ReadbackPolicy::default(),
                    helpers: tidy_core::HelperList::default(),
                    config: cfg(),
                    reply_wait: std::time::Duration::from_secs(3),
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
                Outcome::Aborted(tidy_core::AbortReason::Drift),
                "try {round}"
            );
            assert_eq!(
                p.send_calls(),
                calls,
                "try {round}: the stale approval is not sent"
            );
        }
    });
}

proptest! {
    #![proptest_config(common::env::fixed_config(24, 0x7a11_0009))]

    /// Invariant 9. See the module docs.
    #[test]
    fn p9_a_crash_after_any_effect_recovers_to_a_named_state(
        q in 0usize..4,
        moves in arb_moves(),
        script in arb_script(),
    ) {
        rt().block_on(async {
            // The run with no crash.
            let Some(Case { p, mut s, before, target }) = setup(q, script, &moves).await else {
                return Ok(());
            };
            let b = Bench::new();
            let full = b.run_with(&p, &mut s, cfg(), None).await.unwrap();
            if matches!(full.outcome, Outcome::Aborted(tidy_core::AbortReason::Rejected(_))) {
                return Ok(());
            }
            prop_assert!(p.send_calls() <= 1, "more than one send: {}", p.send_calls());
            let now = p.sim().device().state().clone();
            let claim = claim_holds(&full.outcome, &now, &target, &before);
            prop_assert!(claim == Some(true), "{:?} but the sim holds {:?}", full.outcome, shape(&now));
            if recovery_required(&full.outcome)
                && let Some(backup) = &full.backup
            {
                no_send_without_a_new_approval(&p, &b, backup, &moves).await?;
            }
            // The approved Restore, when one is offered: whole, and crashed at every effect.
            if full.restore_offer().is_some() {
                prop_assert_eq!(
                    &full.outcome,
                    &Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
                );
                let moves = moves.clone();
                let make = async || {
                    let Case { p, mut s, .. } = setup(q, script, &moves).await.unwrap();
                    let b = Bench::new();
                    let mut r = b.run_with(&p, &mut s, cfg(), None).await.unwrap();
                    let offer = r.take_restore_offer().unwrap();
                    (p, b, offer)
                };
                restore_holds(make, &before).await?;
            }

            // Crash after each effect in turn.
            for k in 1..=full.effects {
                let Case { p, mut s, before, target } = setup(q, script, &moves).await.unwrap();
                let b = Bench::new();
                let stopped = b.run_with(&p, &mut s, cfg(), Some(k)).await;
                prop_assert!(stopped.is_err(), "k={k}: the run ended before its last effect");
                let calls = p.send_calls();
                prop_assert!(calls <= 1, "k={k}: {calls} sends");
                prop_assert!(p.sends() <= 1, "k={k}: the sim logged {} sends", p.sends());
                let rec = b.recover(&p).await;
                prop_assert_eq!(p.send_calls(), calls, "k={}: recovery sent", k);
                let now = p.sim().device().state().clone();
                let u = p.udid();
                let applies = b.store.applies(&u).unwrap();
                let ended = applies.first().and_then(|a| match b.store.records(&u, a).unwrap().last() {
                    Some(Record::End(e)) => Some(*e),
                    _ => None,
                });
                match rec.as_slice() {
                    // Nothing to recover: no journal (nothing left the host), or the crash came
                    // after the end line, which then names the phone's state.
                    [] => {
                        let fine = match ended {
                            None | Some(Ended::Aborted) => calls == 0 && now == before,
                            Some(Ended::Verified) => holds(&now, &target, &before),
                            Some(Ended::NotApplied) => holds(&now, &shape(&before), &before),
                            Some(Ended::Failed) => true,
                            // An apply that ended `Changed` holds an open offer: recovery
                            // returns it (review of PR 17).
                            Some(Ended::Changed | Ended::Restored | Ended::AlreadyApplied) => false,
                        };
                        prop_assert!(fine, "k={k}: journal end {ended:?}, {calls} sends, phone {:?}", shape(&now));
                    }
                    [r] => {
                        let claim = claim_holds(&r.outcome, &now, &target, &before);
                        prop_assert!(claim == Some(true), "k={k}: {:?} but the sim holds {:?}", r.outcome, shape(&now));
                        prop_assert!(r.closed, "k={k}: the phone answered, so the journal closes");
                        if recovery_required(&r.outcome) {
                            let backup = b.store.records(&u, &applies[0]).unwrap();
                            let Some(Record::Intent { backup, .. }) = backup.first() else {
                                return Err(TestCaseError::fail("no intent"));
                            };
                            no_send_without_a_new_approval(&p, &b, backup, &moves).await?;
                        }
                    }
                    more => prop_assert!(false, "k={k}: {} journals", more.len()),
                }
            }
            Ok(())
        })?;
    }

    /// Invariant 10. See the module docs.
    #[test]
    fn p10_the_second_run_of_a_plan_is_already_applied(
        q in 0usize..4,
        moves in arb_moves(),
    ) {
        rt().block_on(async {
            let Some(Case { p, mut s, before, target }) = setup(q, Script::Clean, &moves).await else {
                return Ok(());
            };
            let b = Bench::new();
            let first = b.run_with(&p, &mut s, cfg(), None).await.unwrap();
            if matches!(first.outcome, Outcome::Aborted(tidy_core::AbortReason::Rejected(_))) {
                return Ok(());
            }
            // Moves that cancel out leave the target equal to the phone: nothing to send.
            let sent = match first.outcome {
                Outcome::Verified { .. } => 1,
                Outcome::AlreadyApplied => 0,
                ref o => {
                    prop_assert!(false, "{o:?}");
                    0
                }
            };
            let now = p.sim().device().state().clone();
            prop_assert!(holds(&now, &target, &before), "the sim holds the moves");
            let second = b.run_with(&p, &mut s, cfg(), None).await.unwrap();
            prop_assert_eq!(second.outcome, Outcome::AlreadyApplied);
            prop_assert_eq!(p.sends(), sent, "at most one setIconState in the sim's log");
            prop_assert_eq!(p.send_calls(), u64::try_from(sent).unwrap());
            let now = p.sim().device().state().clone();
            prop_assert!(holds(&now, &target, &before), "AlreadyApplied, and the sim holds it");
            Ok(())
        })?;
    }
}

/// Review round 2 (non-blocking): the oracle took a folder renamed in place for the state before,
/// because the folder's cached id keeps its first name. It reads the name and the nested pages
/// from the folder now.
#[test]
fn the_oracle_sees_a_folder_renamed_in_place() {
    let before = widgets_alone(tidy_sim::fixture::demo());
    let mut d = SimDevice::new(before.clone(), Quirks::ideal());
    folder_renamed(&mut d);
    let renamed = d.state().clone();
    assert_eq!(
        shape(&renamed),
        shape(&before),
        "the cached ids do not show it"
    );
    assert!(!holds(&renamed, &shape(&before), &before));
    // A member moved between the folder's pages, ids unchanged.
    let mut d = SimDevice::new(before.clone(), Quirks::ideal());
    let folder = d
        .state_mut()
        .pages
        .iter_mut()
        .flat_map(|p| p.slots.iter_mut())
        .find(|s| s.icon.is_folder())
        .unwrap();
    let IconKind::Folder(pages) = &mut folder.icon.kind else {
        unreachable!()
    };
    let first = pages[0].remove(0);
    pages.push(vec![first]);
    assert!(!holds(d.state(), &shape(&before), &before));
    assert!(holds(&before, &shape(&before), &before));
}
