//! The pure apply machine (O§7): every transition, the safety guards (G9, G10, G11, G13), and a
//! property over random event streams: a write is sent at most once, never before its backup,
//! journal intent and pin book, and nothing is sent after it on any path (no automatic rollback,
//! user decision 2026-12-01).

mod common;

use std::time::Duration;

use proptest::prelude::*;
use tidy_core::{
    AbortReason, ApplyConfig, ApplyState, DeviceError, Effect, Ended, Event, FailKind, Identity,
    Lock, Looked, Mark, Outcome, PinChange, PinMark, PinStatus, Plan, Recovery, Seen, Sent,
    Storage, Tolerance, Unproven, Unverifiable, WriteKind, step,
};

fn cfg() -> ApplyConfig {
    ApplyConfig {
        readbacks: 3,
        ..ApplyConfig::default()
    }
}

/// Feed `events` after `Start` and collect the effects. Stops at `Done`.
fn run_with(cfg: &ApplyConfig, events: Vec<Event>) -> (Vec<Effect>, ApplyState) {
    let mut s = ApplyState::Approved;
    let mut effects = Vec::new();
    for e in std::iter::once(Event::Start).chain(events) {
        let (next, eff) = step(s, e, cfg);
        s = next;
        let done = matches!(eff, Effect::Done(_));
        effects.push(eff);
        if done {
            break;
        }
    }
    (effects, s)
}

fn run(events: Vec<Event>) -> (Vec<Effect>, ApplyState) {
    run_with(&cfg(), events)
}

fn outcome(effects: &[Effect]) -> &Outcome {
    match effects.last() {
        Some(Effect::Done(o)) => o,
        other => panic!("not done: {other:?}"),
    }
}

fn sends(effects: &[Effect]) -> usize {
    effects.iter().filter(|e| matches!(e, Effect::Send)).count()
}

/// What no read can check about the targets of these tests.
fn limits() -> Vec<Unverifiable> {
    vec![Unverifiable::HiddenPages]
}

fn plan(pins: PinChange) -> Plan {
    plan_of(pins, WriteKind::Apply)
}

fn plan_of(pins: PinChange, kind: WriteKind) -> Plan {
    Plan {
        pins,
        kind,
        limits: limits(),
    }
}

fn ready_of(p: Plan) -> Event {
    Event::Looked(Looked {
        already: false,
        drift: false,
        plan: Ok(p),
    })
}

/// Lock, identify, look (ready), backup, journal, pins: up to the send.
fn to_send(pins: PinChange) -> Vec<Event> {
    to_send_of(plan(pins))
}

fn to_send_of(p: Plan) -> Vec<Event> {
    vec![
        Event::Lock(Lock::Taken),
        Event::Identity(Identity::Same),
        ready_of(p),
        Event::BackupSaved(Ok(())),
        Event::Journaled(Ok(())),
        Event::PinsSaved(Ok(())),
    ]
}

fn matched() -> Seen {
    Seen::Match { tolerated: vec![] }
}

/// A whole window of matches.
fn all_matched() -> Vec<Seen> {
    vec![matched(); usize::from(cfg().readbacks)]
}

/// After the send: reopen, then readbacks.
fn after_send(sent: Sent, readbacks: Vec<Seen>) -> Vec<Event> {
    let mut v = vec![Event::Sent(sent), Event::Reopened(Identity::Same)];
    v.extend(readbacks.into_iter().map(Event::ReadBack));
    v
}

fn closing() -> Vec<Event> {
    vec![Event::Journaled(Ok(())), Event::Released]
}

fn script(parts: &[Vec<Event>]) -> Vec<Event> {
    parts.concat()
}

#[test]
fn the_happy_path_has_one_send_and_the_effects_in_order() {
    let (eff, _) = run(script(&[
        to_send(PinChange::None),
        after_send(Sent::Flushed, all_matched()),
        vec![Event::PinsSaved(Ok(()))],
        closing(),
    ]));
    let c = cfg();
    assert_eq!(
        eff,
        vec![
            Effect::TakeLock,
            Effect::Identify,
            Effect::Look,
            Effect::SaveBackup,
            Effect::Journal(Mark::Intent),
            Effect::MarkPins(PinMark::Pending),
            Effect::Send,
            Effect::Reopen {
                after: Duration::ZERO
            },
            Effect::ReadBack {
                after: c.first_delay
            },
            Effect::ReadBack { after: c.interval },
            Effect::ReadBack { after: c.interval },
            Effect::MarkPins(PinMark::Known),
            Effect::Journal(Mark::End(Ended::Verified)),
            Effect::ReleaseLock,
            Effect::Done(Outcome::Verified {
                tolerated: vec![],
                unverified: limits(),
                pins: PinStatus::Unchanged,
            }),
        ]
    );
}

#[test]
fn a_match_carries_its_tolerances_to_the_outcome() {
    let seen = Seen::Match {
        tolerated: vec![Tolerance::EmptyPagesDropped(1)],
    };
    let (eff, _) = run(script(&[
        to_send(PinChange::None),
        after_send(Sent::Flushed, vec![Seen::Unchanged, seen, matched()]),
        vec![Event::PinsSaved(Ok(()))],
        closing(),
    ]));
    assert_eq!(
        outcome(&eff),
        &Outcome::Verified {
            tolerated: vec![Tolerance::EmptyPagesDropped(1)],
            unverified: vec![Unverifiable::HiddenPages],
            pins: PinStatus::Unchanged,
        }
    );
}

#[test]
fn the_lock_comes_first_and_a_busy_lock_ends_with_nothing_else() {
    let (eff, _) = run(vec![Event::Lock(Lock::Busy)]);
    assert_eq!(
        eff,
        vec![
            Effect::TakeLock,
            Effect::Done(Outcome::Aborted(AbortReason::LockBusy))
        ]
    );
    let (eff, _) = run(vec![Event::Lock(Lock::Failed)]);
    assert_eq!(
        outcome(&eff),
        &Outcome::Aborted(AbortReason::Storage(Storage("lock")))
    );
}

#[test]
fn another_phone_or_none_aborts_before_any_read() {
    for (id, why) in [
        (Identity::Other, AbortReason::OtherDevice),
        (
            Identity::Failed(DeviceError::Gone),
            AbortReason::Device(DeviceError::Gone),
        ),
    ] {
        let (eff, _) = run(vec![
            Event::Lock(Lock::Taken),
            Event::Identity(id),
            Event::Released,
        ]);
        assert!(!eff.contains(&Effect::Look));
        assert!(eff.contains(&Effect::ReleaseLock));
        assert_eq!(outcome(&eff), &Outcome::Aborted(why));
    }
}

fn look(already: bool, drift: bool, plan: Result<Plan, AbortReason>) -> Vec<Event> {
    vec![
        Event::Lock(Lock::Taken),
        Event::Identity(Identity::Same),
        Event::Looked(Looked {
            already,
            drift,
            plan,
        }),
        Event::Released,
    ]
}

#[test]
fn the_look_decides_already_applied_then_drift_then_the_plan() {
    let ok = Ok(plan(PinChange::None));
    let (eff, _) = run(look(true, true, Err(AbortReason::PlanChanged)));
    assert_eq!(outcome(&eff), &Outcome::AlreadyApplied);
    assert!(!eff.contains(&Effect::SaveBackup));
    let (eff, _) = run(look(false, true, ok.clone()));
    assert_eq!(outcome(&eff), &Outcome::Aborted(AbortReason::Drift));
    let (eff, _) = run(look(false, false, Err(AbortReason::PinLedger)));
    assert_eq!(outcome(&eff), &Outcome::Aborted(AbortReason::PinLedger));
    // `force` writes over drift, never over a refused plan.
    let forced = ApplyConfig {
        force: true,
        ..cfg()
    };
    let (eff, _) = run_with(
        &forced,
        vec![
            Event::Lock(Lock::Taken),
            Event::Identity(Identity::Same),
            Event::Looked(Looked {
                already: false,
                drift: true,
                plan: ok,
            }),
        ],
    );
    assert_eq!(eff.last(), Some(&Effect::SaveBackup));
    let (eff, _) = run_with(&forced, look(false, true, Err(AbortReason::PlanChanged)));
    assert_eq!(outcome(&eff), &Outcome::Aborted(AbortReason::PlanChanged));
}

#[test]
fn nothing_is_sent_before_the_backup_the_journal_and_the_pin_book() {
    let st = Storage("x");
    // Backup and journal fail before the intent is synced: no end line, just release.
    for at in 3..5 {
        let mut ev = to_send(PinChange::None)[..at].to_vec();
        ev.push(match at {
            3 => Event::BackupSaved(Err(st)),
            _ => Event::Journaled(Err(st)),
        });
        ev.push(Event::Released);
        let (eff, _) = run(ev);
        assert_eq!(sends(&eff), 0);
        assert!(
            !eff.iter()
                .any(|e| matches!(e, Effect::Journal(Mark::End(_))))
        );
        assert_eq!(outcome(&eff), &Outcome::Aborted(AbortReason::Storage(st)));
    }
    // The pin book fails after the intent: the journal gets its end line.
    let mut ev = to_send(PinChange::None)[..5].to_vec();
    ev.push(Event::PinsSaved(Err(st)));
    ev.extend(closing());
    let (eff, _) = run(ev);
    assert_eq!(sends(&eff), 0);
    assert!(eff.contains(&Effect::Journal(Mark::End(Ended::Aborted))));
}

#[test]
fn a_send_that_never_left_ends_the_apply() {
    let (eff, _) = run(script(&[
        to_send(PinChange::None),
        vec![Event::Sent(Sent::NotSent)],
        closing(),
    ]));
    assert_eq!(sends(&eff), 1);
    assert_eq!(outcome(&eff), &Outcome::Aborted(AbortReason::NotSent));
}

/// Review round 2 (PR 15), finding 1: the runner checks the look again right before the send.
/// A failed check is no send: the apply ends `Aborted` with the reason, and the intent gets its
/// end line.
#[test]
fn a_withheld_send_ends_the_apply_with_its_reason() {
    for why in [AbortReason::Drift, AbortReason::PlanChanged] {
        let (eff, _) = run(script(&[
            to_send(PinChange::WithLayout),
            vec![Event::Withheld(why.clone())],
            closing(),
        ]));
        assert_eq!(outcome(&eff), &Outcome::Aborted(why));
        assert!(eff.contains(&Effect::Journal(Mark::End(Ended::Aborted))));
        assert!(
            !eff.iter()
                .any(|e| matches!(e, Effect::Reopen { .. } | Effect::ReadBack { .. }))
        );
    }
}

#[test]
fn an_uncertain_send_is_read_back_and_never_sent_again() {
    let (eff, _) = run(script(&[
        to_send(PinChange::None),
        after_send(
            Sent::Uncertain,
            vec![Seen::Unchanged, Seen::Unchanged, Seen::Unchanged],
        ),
        closing(),
    ]));
    assert_eq!(sends(&eff), 1);
    assert_eq!(outcome(&eff), &Outcome::NotApplied);
}

#[test]
fn readbacks_are_spaced_by_the_interval_and_counted() {
    let c = cfg();
    let (eff, _) = run(script(&[
        to_send(PinChange::None),
        after_send(
            Sent::Flushed,
            vec![Seen::Unchanged, Seen::Unchanged, Seen::Unchanged],
        ),
        closing(),
    ]));
    let reads: Vec<&Effect> = eff
        .iter()
        .filter(|e| matches!(e, Effect::ReadBack { .. }))
        .collect();
    assert_eq!(
        reads,
        vec![
            &Effect::ReadBack {
                after: c.first_delay
            },
            &Effect::ReadBack { after: c.interval },
            &Effect::ReadBack { after: c.interval },
        ]
    );
    assert_eq!(outcome(&eff), &Outcome::NotApplied);
}

fn end_lines(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|e| matches!(e, Effect::Journal(Mark::End(_))))
        .count()
}

/// A phone that cannot be read after the send leaves the journal open: recovery reads it later.
#[test]
fn reconnect_failures_retry_then_leave_the_journal_open() {
    let mut ev = to_send(PinChange::None);
    ev.push(Event::Sent(Sent::Flushed));
    ev.extend((0..3).map(|_| Event::Reopened(Identity::Failed(DeviceError::Gone))));
    ev.push(Event::Released);
    let (eff, _) = run(ev);
    assert_eq!(
        eff.iter()
            .filter(|e| matches!(e, Effect::Reopen { .. }))
            .count(),
        3
    );
    assert_eq!(
        outcome(&eff),
        &Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable))
    );
    assert_eq!(end_lines(&eff), 0, "the journal stays pending");
    assert_eq!(sends(&eff), 1);
    let mut ev = to_send(PinChange::None);
    ev.extend([Event::Sent(Sent::Flushed), Event::Reopened(Identity::Other)]);
    ev.push(Event::Released);
    let (eff, _) = run(ev);
    assert_eq!(outcome(&eff), &Outcome::Failed(FailKind::DeviceChanged));
    assert_eq!(sends(&eff), 1, "nothing to an unknown phone");
    assert_eq!(end_lines(&eff), 0, "the first phone's intent stays pending");
}

#[test]
fn readbacks_that_all_fail_leave_the_journal_open() {
    let (eff, _) = run(script(&[
        to_send(PinChange::None),
        after_send(
            Sent::Uncertain,
            vec![Seen::Unreadable, Seen::Unchanged, Seen::Unreadable],
        ),
        vec![Event::Released],
    ]));
    assert_eq!(
        outcome(&eff),
        &Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable))
    );
    assert_eq!(end_lines(&eff), 0);
}

/// G9: a tolerance that `before` meets too is no evidence. Polling goes on; at the end the
/// apply is neither verified nor rolled back.
#[test]
fn g9_inconclusive_keeps_polling_and_never_verifies() {
    let inc = Seen::Inconclusive(Unproven::BeforeToo);
    let (eff, _) = run(script(&[
        to_send(PinChange::None),
        after_send(Sent::Flushed, vec![inc.clone(), inc.clone(), inc]),
        closing(),
    ]));
    assert_eq!(
        eff.iter()
            .filter(|e| matches!(e, Effect::ReadBack { .. }))
            .count(),
        3
    );
    assert_eq!(
        outcome(&eff),
        &Outcome::Failed(FailKind::Inconclusive(Unproven::BeforeToo))
    );
    assert_eq!(sends(&eff), 1);
}

/// G10, user decision 2026-12-01: a write that leaves the phone in neither state is never
/// rolled back on its own. It ends `RecoveryRequired(Changed)` with its end line, and nothing is
/// sent after the write, whatever the mismatch looks like and however the send went.
#[test]
fn g10_a_mismatch_is_never_rolled_back_automatically() {
    for sent in [Sent::Flushed, Sent::Uncertain] {
        for last in [Seen::Mismatch, Seen::Unchanged] {
            let (eff, _) = run(script(&[
                to_send(PinChange::None),
                after_send(sent, vec![Seen::Mismatch, Seen::Mismatch, last.clone()]),
                closing(),
            ]));
            assert_eq!(sends(&eff), 1, "{sent:?} {last:?}");
            let after_send = eff
                .iter()
                .skip_while(|e| **e != Effect::Send)
                .skip(1)
                .collect::<Vec<_>>();
            assert!(
                after_send.iter().all(|e| !matches!(e, Effect::Send)),
                "a second send"
            );
            // A mismatch anywhere in the window rules out `NotApplied` (review round 2).
            let want = Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed));
            assert_eq!(outcome(&eff), &want);
            assert!(eff.contains(&Effect::Journal(Mark::End(Ended::of(&want)))));
        }
    }
}

/// A Restore is a write like any other: its own look, backup, intent, one send, readbacks. A
/// match ends `Restored`, with its tolerances and what no read can check.
#[test]
fn a_restore_runs_the_same_machine_and_ends_restored() {
    let seen = Seen::Match {
        tolerated: vec![Tolerance::EmptyPagesDropped(1)],
    };
    let restore = plan_of(PinChange::WithLayout, WriteKind::Restore);
    let (eff, _) = run(script(&[
        to_send_of(restore.clone()),
        after_send(Sent::Flushed, vec![Seen::Unchanged, seen.clone(), seen]),
        vec![Event::PinsSaved(Ok(()))],
        closing(),
    ]));
    assert_eq!(sends(&eff), 1);
    assert!(eff.contains(&Effect::Journal(Mark::End(Ended::Restored))));
    assert_eq!(
        outcome(&eff),
        &Outcome::Restored {
            tolerated: vec![Tolerance::EmptyPagesDropped(1)],
            unverified: vec![Unverifiable::HiddenPages],
            pins: PinStatus::Sent,
        }
    );
    // A pin book that fails after the restore leaves its pins unknown, the details kept.
    let (eff, _) = run(script(&[
        to_send_of(restore.clone()),
        after_send(Sent::Flushed, all_matched()),
        vec![Event::PinsSaved(Err(Storage("pins")))],
        closing(),
    ]));
    assert!(matches!(
        outcome(&eff),
        Outcome::Restored {
            pins: PinStatus::Unknown,
            ..
        }
    ));
    // A restore that does not match is never sent again either.
    let (eff, _) = run(script(&[
        to_send_of(restore),
        after_send(Sent::Uncertain, vec![Seen::Mismatch; 3]),
        closing(),
    ]));
    assert_eq!(sends(&eff), 1);
    assert_eq!(
        outcome(&eff),
        &Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
    );
}

/// A Restore must not write over a phone that changed since the human saw it: `force` does not
/// apply to it.
#[test]
fn a_restore_never_forces_over_drift() {
    let forced = ApplyConfig {
        force: true,
        ..cfg()
    };
    let restore = plan_of(PinChange::None, WriteKind::Restore);
    let (eff, _) = run_with(
        &forced,
        vec![
            Event::Lock(Lock::Taken),
            Event::Identity(Identity::Same),
            Event::Looked(Looked {
                already: false,
                drift: true,
                plan: Ok(restore),
            }),
            Event::Released,
        ],
    );
    assert_eq!(outcome(&eff), &Outcome::Aborted(AbortReason::Drift));
    assert_eq!(sends(&eff), 0);
}

/// G13: a pin-only change proves its pins by a clean send only.
#[test]
fn g13_pins_of_a_pin_only_change_with_an_uncertain_send_are_unknown() {
    let cases = [
        (
            PinChange::Only,
            Sent::Uncertain,
            PinMark::Unknown,
            PinStatus::Unknown,
        ),
        (
            PinChange::Only,
            Sent::Flushed,
            PinMark::Known,
            PinStatus::Sent,
        ),
        (
            PinChange::WithLayout,
            Sent::Uncertain,
            PinMark::Known,
            PinStatus::Sent,
        ),
        (
            PinChange::None,
            Sent::Uncertain,
            PinMark::Known,
            PinStatus::Unchanged,
        ),
    ];
    for (pins, sent, mark, status) in cases {
        let (eff, _) = run(script(&[
            to_send(pins),
            after_send(sent, all_matched()),
            vec![Event::PinsSaved(Ok(()))],
            closing(),
        ]));
        assert!(eff.contains(&Effect::MarkPins(mark)), "{pins:?} {sent:?}");
        assert_eq!(
            outcome(&eff),
            &Outcome::Verified {
                tolerated: vec![],
                unverified: limits(),
                pins: status,
            }
        );
    }
}

#[test]
fn a_pin_book_that_fails_after_a_verified_write_leaves_pins_unknown() {
    let (eff, _) = run(script(&[
        to_send(PinChange::WithLayout),
        after_send(Sent::Flushed, all_matched()),
        vec![Event::PinsSaved(Err(Storage("pins")))],
        closing(),
    ]));
    assert_eq!(
        outcome(&eff),
        &Outcome::Verified {
            tolerated: vec![],
            unverified: limits(),
            pins: PinStatus::Unknown,
        }
    );
}

#[test]
fn an_unexpected_event_sends_nothing_and_writes_no_end_line() {
    let (eff, _) = run(vec![
        Event::Lock(Lock::Taken),
        Event::Sent(Sent::Flushed),
        Event::Released,
    ]);
    assert_eq!(sends(&eff), 0);
    assert!(!eff.iter().any(|e| matches!(e, Effect::Journal(_))));
    assert!(matches!(outcome(&eff), Outcome::Failed(_)));
}

// ---- random event streams -------------------------------------------------------------------

fn arb_seen() -> impl Strategy<Value = Seen> {
    prop_oneof![
        Just(matched()),
        Just(Seen::Unchanged),
        Just(Seen::Inconclusive(Unproven::BeforeToo)),
        Just(Seen::Mismatch),
        Just(Seen::Unreadable),
    ]
}

fn arb_sent() -> impl Strategy<Value = Sent> {
    prop_oneof![
        Just(Sent::Flushed),
        Just(Sent::NotSent),
        Just(Sent::Uncertain)
    ]
}

fn arb_identity() -> impl Strategy<Value = Identity> {
    prop_oneof![
        Just(Identity::Same),
        Just(Identity::Other),
        Just(Identity::Failed(DeviceError::Gone))
    ]
}

fn arb_event() -> impl Strategy<Value = Event> {
    let st = || prop_oneof![Just(Ok(())), Just(Err(Storage("x")))];
    prop_oneof![
        prop_oneof![Just(Lock::Taken), Just(Lock::Busy), Just(Lock::Failed)].prop_map(Event::Lock),
        arb_identity().prop_map(Event::Identity),
        (
            any::<bool>(),
            any::<bool>(),
            prop_oneof![
                Just(Ok(plan(PinChange::None))),
                Just(Ok(plan(PinChange::Only))),
                Just(Ok(plan_of(PinChange::WithLayout, WriteKind::Restore))),
                Just(Err(AbortReason::PlanChanged)),
            ]
        )
            .prop_map(|(already, drift, plan)| Event::Looked(Looked {
                already,
                drift,
                plan
            })),
        st().prop_map(Event::BackupSaved),
        st().prop_map(Event::Journaled),
        st().prop_map(Event::PinsSaved),
        arb_sent().prop_map(Event::Sent),
        prop_oneof![Just(AbortReason::Drift), Just(AbortReason::PlanChanged)]
            .prop_map(Event::Withheld),
        arb_identity().prop_map(Event::Reopened),
        arb_seen().prop_map(Event::ReadBack),
        Just(Event::Released),
    ]
}

/// The event a well-behaved runner would feed for `eff`, from the random pool `pick`.
fn answer(eff: &Effect, pick: &Event) -> Option<Event> {
    let fits = match eff {
        Effect::TakeLock => matches!(pick, Event::Lock(_)),
        Effect::Identify => matches!(pick, Event::Identity(_)),
        Effect::Look => matches!(pick, Event::Looked(_)),
        Effect::SaveBackup => matches!(pick, Event::BackupSaved(_)),
        Effect::Journal(_) => matches!(pick, Event::Journaled(_)),
        Effect::MarkPins(_) => matches!(pick, Event::PinsSaved(_)),
        Effect::Send => matches!(pick, Event::Sent(_) | Event::Withheld(_)),
        Effect::Reopen { .. } => matches!(pick, Event::Reopened(_)),
        Effect::ReadBack { .. } => matches!(pick, Event::ReadBack(_)),
        Effect::ReleaseLock => matches!(pick, Event::Released),
        Effect::Done(_) => return None,
    };
    fits.then(|| pick.clone())
}

proptest! {
    #![proptest_config(common::env::fixed_config(512, 0x7a11_0007))]

    /// Any stream of answers a runner could give: every run ends, a write is sent at most once
    /// and nothing after it (no automatic rollback), the backup, the journal intent and the
    /// pending pin book precede the send, a match is the only way to `Verified` or `Restored`,
    /// and an unreadable phone leaves the journal open.
    #[test]
    fn random_answers_keep_the_send_rules(picks in proptest::collection::vec(arb_event(), 1..200)) {
        let c = cfg();
        let mut s = ApplyState::Approved;
        let (next, mut eff) = step(s, Event::Start, &c);
        s = next;
        let mut effects = vec![eff.clone()];
        let mut fed = Vec::new();
        let mut i = 0;
        let mut guard = 0;
        while !matches!(eff, Effect::Done(_)) {
            guard += 1;
            prop_assert!(guard < 10_000, "no end");
            // Take the next pick that fits; if none fits, feed the last pick as an unexpected event.
            let ev = loop {
                if i >= picks.len() {
                    break Event::Released;
                }
                let p = &picks[i];
                i += 1;
                if let Some(e) = answer(&eff, p) {
                    break e;
                }
            };
            fed.push(ev.clone());
            let (next, e) = step(s, ev, &c);
            s = next;
            eff = e;
            effects.push(eff.clone());
        }
        prop_assert!(sends(&effects) <= 1);
        if let Some(at) = effects.iter().position(|e| *e == Effect::Send) {
            let before = &effects[..at];
            prop_assert!(before.contains(&Effect::SaveBackup), "send before the backup");
            prop_assert!(before.contains(&Effect::Journal(Mark::Intent)), "send before the intent");
            prop_assert!(
                before.contains(&Effect::MarkPins(PinMark::Pending)),
                "send before the pin book"
            );
        }
        let end = match effects.last() {
            Some(Effect::Done(o)) => o.clone(),
            other => panic!("{other:?}"),
        };
        if matches!(end, Outcome::Verified { .. } | Outcome::Restored { .. }) {
            prop_assert!(sends(&effects) == 1, "verified without a send");
        }
        let kind = fed.iter().find_map(|e| match e {
            Event::Looked(Looked { plan: Ok(p), .. }) => Some(p.kind),
            _ => None,
        });
        match end {
            Outcome::Verified { .. } => prop_assert_eq!(kind, Some(WriteKind::Apply)),
            Outcome::Restored { .. } => prop_assert_eq!(kind, Some(WriteKind::Restore)),
            _ => {}
        }
        let unreadable = end == Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable));
        if (unreadable || end == Outcome::Failed(FailKind::DeviceChanged)) && sends(&effects) == 1 {
            prop_assert_eq!(end_lines(&effects), 0, "an unreadable or other phone closed the journal");
        }
        // Review round 2 (PR 15): a withheld send ends the apply with its reason and an end line.
        if let Some(Event::Withheld(why)) = fed.iter().find(|e| matches!(e, Event::Withheld(_))) {
            prop_assert_eq!(&end, &Outcome::Aborted(why.clone()));
            prop_assert!(effects.contains(&Effect::Journal(Mark::End(Ended::Aborted))));
            let after = effects
                .iter()
                .any(|e| matches!(e, Effect::ReadBack { .. } | Effect::Reopen { .. }));
            prop_assert!(!after, "a withheld send was read back");
        }
        // Review round 3: a success only on a complete window, the state before and then only
        // the target, and it lists the target's limits.
        let reads: Vec<&Seen> = fed
            .iter()
            .filter_map(|e| match e {
                Event::ReadBack(s) => Some(s),
                _ => None,
            })
            .collect();
        if let Outcome::Verified { unverified, .. } | Outcome::Restored { unverified, .. } = &end {
            prop_assert_eq!(reads.len(), usize::from(c.readbacks));
            let first = reads.iter().position(|s| **s != Seen::Unchanged);
            prop_assert!(first.is_some(), "a success with no match");
            prop_assert!(
                reads[first.unwrap_or(0)..].iter().all(|s| matches!(s, Seen::Match { .. })),
                "{:?}",
                reads
            );
            prop_assert_eq!(unverified, &limits());
        }
        // Only a window whose every read succeeded closes the journal.
        if reads.contains(&&Seen::Unreadable) {
            prop_assert_eq!(end_lines(&effects), 0, "a failed read closed the journal");
        }
        // Review round 2: `NotApplied` only on a complete window of the state before.
        if end == Outcome::NotApplied {
            let reads: Vec<&Event> = fed.iter().filter(|e| matches!(e, Event::ReadBack(_))).collect();
            prop_assert_eq!(reads.len(), usize::from(c.readbacks));
            prop_assert!(reads.iter().all(|e| **e == Event::ReadBack(Seen::Unchanged)), "{:?}", reads);
        }
    }
}

// ---- review round 2 (PR 14) -----------------------------------------------------------------

/// Review round 2 (PR 14), finding 1: `Mismatch, Unchanged, Unchanged` and `Unreadable,
/// Unchanged, Unchanged` ended `NotApplied`, on the last read alone. `NotApplied` needs every
/// read of the settle window to be the state before.
#[test]
fn not_applied_needs_every_read_of_the_window_unchanged() {
    let u = Seen::Unchanged;
    let changed = Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed));
    let unreadable = Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable));
    let inconclusive = Outcome::Failed(FailKind::Inconclusive(Unproven::BeforeToo));
    let inc = Seen::Inconclusive(Unproven::BeforeToo);
    for (reads, want, end_line) in [
        (
            vec![u.clone(), u.clone(), u.clone()],
            Outcome::NotApplied,
            true,
        ),
        (
            vec![Seen::Mismatch, u.clone(), u.clone()],
            changed.clone(),
            true,
        ),
        (vec![u.clone(), Seen::Mismatch, u.clone()], changed, true),
        (
            vec![Seen::Unreadable, u.clone(), u.clone()],
            unreadable.clone(),
            false,
        ),
        (
            vec![u.clone(), Seen::Unreadable, u.clone()],
            unreadable,
            false,
        ),
        (vec![inc, u.clone(), u.clone()], inconclusive, true),
    ] {
        let tail = if end_line {
            closing()
        } else {
            vec![Event::Released]
        };
        let (eff, _) = run(script(&[
            to_send(PinChange::None),
            after_send(Sent::Uncertain, reads.clone()),
            tail,
        ]));
        assert_eq!(outcome(&eff), &want, "{reads:?}");
        assert_eq!(end_lines(&eff), usize::from(end_line), "{reads:?}");
        assert_eq!(sends(&eff), 1);
    }
}

/// Review round 2 (PR 14), finding 3: another phone after an uncertain send wrote an end line,
/// so the original phone's intent closed and its fence fell. `DeviceChanged` keeps it open.
#[test]
fn another_phone_after_the_send_keeps_the_journal_open() {
    for sent in [Sent::Flushed, Sent::Uncertain] {
        let mut ev = to_send(PinChange::None);
        ev.extend([Event::Sent(sent), Event::Reopened(Identity::Other)]);
        ev.push(Event::Released);
        let (eff, _) = run(ev);
        assert_eq!(outcome(&eff), &Outcome::Failed(FailKind::DeviceChanged));
        assert_eq!(end_lines(&eff), 0, "{sent:?}: the intent stays pending");
        assert_eq!(sends(&eff), 1);
    }
}

/// Review round 3 (PR 14), finding 2: `Unreadable, Mismatch, Unchanged` wrote an end line. A
/// window with a failed read is no complete evidence: the outcome is `Changed`, the journal
/// stays open.
#[test]
fn r3_a_failed_read_keeps_the_journal_open_after_a_mismatch() {
    let (eff, _) = run(script(&[
        to_send(PinChange::None),
        after_send(
            Sent::Uncertain,
            vec![Seen::Unreadable, Seen::Mismatch, Seen::Unchanged],
        ),
        vec![Event::Released],
    ]));
    assert_eq!(
        outcome(&eff),
        &Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
    );
    assert_eq!(end_lines(&eff), 0);
}

/// A config past a settle cap, or whose first readback waits longer than the interval, ends at
/// `Start`: no lock, nothing sent, no journal. The caps themselves run.
#[test]
fn a_config_past_a_cap_ends_before_the_lock() {
    use tidy_core::{ConfigError as E, SettlePolicy};
    let max = SettlePolicy::MAX_INTERVAL;
    let at_caps = ApplyConfig {
        readbacks: SettlePolicy::MAX_READBACKS,
        first_delay: max,
        interval: max,
        ..cfg()
    };
    assert_eq!(at_caps.check(), Ok(()));
    assert_eq!(ApplyConfig::default().check(), Ok(()));
    // The floor and the deadline's cap run too.
    let at_floor = ApplyConfig {
        readbacks: SettlePolicy::MIN_READBACKS,
        first_delay: Duration::from_secs(3),
        interval: Duration::from_secs(3),
        deadline: ApplyConfig::MAX_DEADLINE,
        ..cfg()
    };
    assert_eq!(at_floor.check(), Ok(()));
    assert!(at_floor.settle_policy().within_bounds());
    // One recovery's budget is one window at the caps, every call at the deadline's cap.
    assert_eq!(
        at_caps.settle_policy().hold(ApplyConfig::MAX_DEADLINE),
        SettlePolicy::MAX_HOLD
    );
    assert!(at_caps.settle_policy().within_bounds());
    for (c, why) in [
        (
            ApplyConfig {
                readbacks: SettlePolicy::MAX_READBACKS + 1,
                ..at_caps
            },
            E::TooManyReadbacks,
        ),
        (
            ApplyConfig {
                interval: max + Duration::from_nanos(1),
                ..at_caps
            },
            E::IntervalTooLong,
        ),
        (
            ApplyConfig {
                first_delay: Duration::from_secs(4),
                ..cfg()
            },
            E::FirstDelayTooLong,
        ),
        // Review of PR 17: the floor, and the deadline's cap.
        (
            ApplyConfig {
                readbacks: SettlePolicy::MIN_READBACKS - 1,
                ..cfg()
            },
            E::TooFewReadbacks,
        ),
        (
            ApplyConfig {
                readbacks: 0,
                ..cfg()
            },
            E::TooFewReadbacks,
        ),
        (
            ApplyConfig {
                readbacks: 2,
                first_delay: Duration::from_secs(2),
                interval: Duration::from_secs(3) + Duration::from_nanos(999_999_999),
                ..cfg()
            },
            E::WindowTooShort,
        ),
        (
            ApplyConfig {
                readbacks: SettlePolicy::MAX_READBACKS,
                first_delay: Duration::ZERO,
                interval: Duration::from_millis(315),
                ..cfg()
            },
            E::WindowTooShort,
        ),
        (
            ApplyConfig {
                deadline: ApplyConfig::MAX_DEADLINE + Duration::from_nanos(1),
                ..cfg()
            },
            E::DeadlineTooLong,
        ),
    ] {
        assert_eq!(c.check(), Err(why), "{c:?}");
        let (effects, state) = run_with(&c, vec![Event::Lock(Lock::Taken)]);
        let aborted = Outcome::Aborted(AbortReason::Config(why));
        assert_eq!(effects, vec![Effect::Done(aborted.clone())]);
        assert_eq!(state, ApplyState::Done(aborted));
    }
}

/// Review of PR 17 (second round), P2-7: `check` added the waits before it compared them with
/// the caps, so `Duration::MAX` overflowed and panicked. Every extreme value is a refusal now.
#[test]
fn p17b_a_config_at_the_extremes_is_refused_without_a_panic() {
    for (first_delay, interval) in [
        (Duration::ZERO, Duration::MAX),
        (Duration::MAX, Duration::MAX),
        (Duration::MAX, Duration::ZERO),
        (Duration::from_secs(3), Duration::MAX),
    ] {
        for readbacks in [0, 2, 6, 20, u8::MAX] {
            for deadline in [Duration::ZERO, Duration::MAX] {
                let cfg = ApplyConfig {
                    readbacks,
                    first_delay,
                    interval,
                    deadline,
                    force: false,
                };
                let got = std::panic::catch_unwind(|| cfg.check());
                assert!(matches!(got, Ok(Err(_))), "{cfg:?}: {got:?}");
            }
        }
    }
}
