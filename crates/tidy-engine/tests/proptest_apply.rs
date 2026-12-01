//! Invariants 9 and 10 of O§13, on the fake SpringBoard and tokio's paused clock.
//!
//! - 9, crash enumeration: for a random plan and fault script, stop the apply after each of its
//!   effects in turn (exhaustive, not sampled), then run recovery. The phone must end in the
//!   state before, the target, or the restored backup, with recovery naming which, or recovery
//!   reports a failure for a human. Never a silent third state, never a write by recovery.
//! - 10, apply twice: the second run of an approved plan is `AlreadyApplied`, and the sim's log
//!   shows one `setIconState`.
//!
//! The oracle is the sim's own model: its log counts sends, and the expected target is the same
//! moves made on the sim's page lists, with no core code.

#![allow(clippy::many_single_char_names)]

mod common;

use common::{Bench, Shape, SimPhone, edit_move, phone, session, shape};
use proptest::prelude::*;
use tidy_core::{ApplyConfig, Ended, Outcome, Record};
use tidy_engine::{Journals, recover};
use tidy_sim::{Icon, Quirks, SimDevice, Slot};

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
fn draft(s: &mut tidy_core::Session, moves: &[Move]) -> Option<Vec<(String, usize, usize)>> {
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

#[derive(Clone, Copy, Debug)]
enum Script {
    Clean,
    /// The link drops right after the send applied (P23).
    UncertainSend,
    /// SpringBoard appends a library app: a known side effect, rolled back.
    SideEffect,
    /// The same, and the rollback's link drops too (G11).
    SideEffectUncertainRollback,
    /// The same, and the rollback is lost: it never lands and its outcome is unknown (G11).
    SideEffectLostRollback,
    /// The write is lost: it never lands and its outcome is unknown.
    LostSend,
}

fn arb_script() -> impl Strategy<Value = Script> {
    prop_oneof![
        Just(Script::Clean),
        Just(Script::UncertainSend),
        Just(Script::SideEffect),
        Just(Script::SideEffectUncertainRollback),
        Just(Script::SideEffectLostRollback),
        Just(Script::LostSend),
    ]
}

fn add_library_app(d: &mut SimDevice) {
    let page = d
        .state_mut()
        .pages
        .iter_mut()
        .rev()
        .find(|p| p.slots.iter().all(|s| !s.icon.is_widget()))
        .unwrap();
    let cell = page.slots.iter().map(|s| s.cell).max().map_or(0, |c| c + 1);
    page.slots.push(Slot {
        cell,
        icon: Icon::app("app.tidy.demo.recipes"),
    });
}

fn arm(p: &SimPhone, script: Script) {
    let mut h = p.hooks();
    match script {
        Script::Clean => {}
        Script::UncertainSend => h.uncertain.push(1),
        Script::SideEffect => h.after_send.push((1, Box::new(add_library_app))),
        Script::SideEffectUncertainRollback => {
            h.after_send.push((1, Box::new(add_library_app)));
            h.uncertain.push(2);
        }
        Script::SideEffectLostRollback => {
            h.after_send.push((1, Box::new(add_library_app)));
            h.lost.push(2);
        }
        Script::LostSend => h.lost.push(1),
    }
}

fn cfg() -> ApplyConfig {
    ApplyConfig {
        readbacks: 2,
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

/// A fresh phone with the plan drafted. `None` when the plan does not apply to the layout.
async fn setup(q: usize, moves: &[Move]) -> Option<(SimPhone, tidy_core::Session, Shape, Shape)> {
    let p = phone(profile(q));
    let before = p.shape();
    let mut s = session(&p).await;
    let done = draft(&mut s, moves)?;
    let target = expected(&before, &done);
    Some((p, s, before, target))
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
            // The run with no crash: how many effects, how many sends.
            let Some((p, mut s, _, _)) = setup(q, &moves).await else { return Ok(()) };
            arm(&p, script);
            let full = Bench::new().run_with(&p, &mut s, cfg(), None).await.unwrap();
            if matches!(full.outcome, Outcome::Aborted(tidy_core::AbortReason::Rejected(_))) {
                return Ok(());
            }
            let all_sends = p.sends();
            for k in 1..=full.effects {
                let (p, mut s, before, target) = setup(q, &moves).await.unwrap();
                arm(&p, script);
                let b = Bench::new();
                let stopped = b.run_with(&p, &mut s, cfg(), Some(k)).await;
                prop_assert!(stopped.is_err(), "k={k}: the run ended before its last effect");
                let sends = p.sends();
                let rec = recover(&p, &b.stores(), &p.udid()).await.unwrap();
                prop_assert_eq!(p.sends(), sends, "k={}: recovery wrote", k);
                prop_assert!(sends <= all_sends, "k={k}: more sends than the full run");
                let now = p.shape();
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
                        let holds = match ended {
                            None | Some(Ended::Aborted) => sends == 0 && now == before,
                            Some(Ended::Verified) => now == target,
                            Some(Ended::NotApplied | Ended::Restored) => now == before,
                            Some(Ended::Failed) => true,
                            Some(Ended::AlreadyApplied) => false,
                        };
                        prop_assert!(holds, "k={k}: journal end {ended:?}, {sends} sends, phone {now:?}");
                    }
                    [r] => {
                        let claim_holds = match &r.outcome {
                            Outcome::Verified { .. } => now == target,
                            Outcome::NotApplied | Outcome::Restored => now == before,
                            Outcome::Failed(_) => true,
                            other => {
                                prop_assert!(false, "k={k}: recovery said {other:?}");
                                false
                            }
                        };
                        prop_assert!(claim_holds, "k={k}: {:?} but the phone is {:?}", r.outcome, now);
                        prop_assert!(r.closed, "k={k}: the phone answered, so the journal closes");
                        let named = now == before || now == target;
                        prop_assert!(
                            named || matches!(r.outcome, Outcome::Failed(_)),
                            "k={k}: a silent third state"
                        );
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
            let Some((p, mut s, _, target)) = setup(q, &moves).await else { return Ok(()) };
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
            prop_assert_eq!(p.shape(), target.clone(), "the sim holds the moves");
            let second = b.run_with(&p, &mut s, cfg(), None).await.unwrap();
            prop_assert_eq!(second.outcome, Outcome::AlreadyApplied);
            prop_assert_eq!(p.sends(), sent, "at most one setIconState in the sim's log");
            prop_assert_eq!(shape(p.sim().device().state()), target);
            Ok(())
        })?;
    }
}
