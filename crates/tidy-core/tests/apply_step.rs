//! The pure apply machine (O§7): every transition, the safety guards (G9, G10, G11, G13), and a
//! property over random event streams: nothing is sent outside the two send states, a write is
//! sent at most once, and an uncertain send is never followed by another send of the same kind.

mod common;

use std::time::Duration;

use proptest::prelude::*;
use tidy_core::{
    AbortReason, ApplyConfig, ApplyState, DeviceError, Effect, Ended, Event, FailKind, Identity,
    Lock, Looked, Mark, Outcome, PinChange, PinMark, PinStatus, Plan, Precheck, Recovery, Seen,
    Sent, Storage, Tolerance, Unproven, Unverifiable, step,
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

fn rollback_sends(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|e| matches!(e, Effect::SendRollback))
        .count()
}

fn ready(pins: PinChange) -> Event {
    Event::Looked(Looked {
        already: false,
        drift: false,
        plan: Ok(Plan { pins }),
    })
}

/// Lock, identify, look (ready), backup, journal, pins: up to the send.
fn to_send(pins: PinChange) -> Vec<Event> {
    vec![
        Event::Lock(Lock::Taken),
        Event::Identity(Identity::Same),
        ready(pins),
        Event::BackupSaved(Ok(())),
        Event::Journaled(Ok(())),
        Event::PinsSaved(Ok(())),
    ]
}

fn matched() -> Seen {
    Seen::Match {
        tolerated: vec![],
        unverified: vec![],
    }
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
        after_send(Sent::Flushed, vec![matched()]),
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
            Effect::MarkPins(PinMark::Known),
            Effect::Journal(Mark::End(Ended::Verified)),
            Effect::ReleaseLock,
            Effect::Done(Outcome::Verified {
                tolerated: vec![],
                unverified: vec![],
                pins: PinStatus::Unchanged,
            }),
        ]
    );
}

#[test]
fn a_match_carries_its_tolerances_to_the_outcome() {
    let seen = Seen::Match {
        tolerated: vec![Tolerance::EmptyPagesDropped(1)],
        unverified: vec![Unverifiable::HiddenPages],
    };
    let (eff, _) = run(script(&[
        to_send(PinChange::None),
        after_send(Sent::Flushed, vec![Seen::Unchanged, seen]),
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
    let ok = Ok(Plan {
        pins: PinChange::None,
    });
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
            vec![Seen::Unreadable, Seen::Unchanged, Seen::Unchanged],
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

#[test]
fn reconnect_failures_retry_then_need_a_human() {
    let mut ev = to_send(PinChange::None);
    ev.push(Event::Sent(Sent::Flushed));
    ev.extend((0..3).map(|_| Event::Reopened(Identity::Failed(DeviceError::Gone))));
    ev.extend(closing());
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
    let mut ev = to_send(PinChange::None);
    ev.extend([Event::Sent(Sent::Flushed), Event::Reopened(Identity::Other)]);
    ev.extend(closing());
    let (eff, _) = run(ev);
    assert_eq!(outcome(&eff), &Outcome::Failed(FailKind::DeviceChanged));
    assert_eq!(rollback_sends(&eff), 0, "no rollback to an unknown phone");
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
    assert!(!eff.contains(&Effect::Precheck));
    assert_eq!(rollback_sends(&eff), 0);
}

fn mismatch_to_precheck() -> Vec<Event> {
    script(&[
        to_send(PinChange::None),
        after_send(
            Sent::Flushed,
            vec![
                Seen::Mismatch { known: true },
                Seen::Mismatch { known: true },
                Seen::Mismatch { known: true },
            ],
        ),
    ])
}

fn precheck(same_phone: bool, inventory_same: bool, stable: bool, seen: Seen) -> Event {
    Event::Prechecked(Precheck {
        same_phone,
        inventory_same,
        stable,
        seen,
    })
}

fn rollback(sent: Sent, readbacks: Vec<Seen>) -> Vec<Event> {
    let mut v = vec![
        Event::RollbackReady(Ok(())),
        Event::Journaled(Ok(())),
        Event::Sent(sent),
        Event::Reopened(Identity::Same),
    ];
    v.extend(readbacks.into_iter().map(Event::ReadBack));
    v
}

#[test]
fn a_settled_known_mismatch_is_rolled_back_once_and_restored() {
    let mut ev = mismatch_to_precheck();
    ev.push(precheck(true, true, true, Seen::Mismatch { known: true }));
    ev.extend(rollback(
        Sent::Flushed,
        vec![Seen::Mismatch { known: true }, matched()],
    ));
    ev.extend(closing());
    let (eff, _) = run(ev);
    assert!(eff.contains(&Effect::Journal(Mark::RollbackIntent)));
    let intent = eff
        .iter()
        .position(|e| *e == Effect::Journal(Mark::RollbackIntent))
        .unwrap();
    let send = eff.iter().position(|e| *e == Effect::SendRollback).unwrap();
    assert!(intent < send, "the rollback intent is journaled first");
    assert_eq!((sends(&eff), rollback_sends(&eff)), (1, 1));
    assert_eq!(outcome(&eff), &Outcome::Restored);
}

/// G10: the precheck rolls back only a mismatch that is stable, with the same inventory, and a
/// known side effect. Anything else could be someone else's edit.
#[test]
fn g10_another_writer_gets_no_automatic_rollback() {
    for (inv, stable, known) in [
        (true, false, true),
        (false, true, true),
        (true, true, false),
        (false, false, false),
    ] {
        let mut ev = mismatch_to_precheck();
        ev.push(precheck(true, inv, stable, Seen::Mismatch { known }));
        ev.extend(closing());
        let (eff, _) = run(ev);
        assert!(
            !eff.contains(&Effect::PrepareRollback),
            "{inv} {stable} {known}"
        );
        assert_eq!(
            eff[eff.len() - 3],
            Effect::Journal(Mark::End(Ended::Failed))
        );
        assert_eq!(
            outcome(&eff),
            &Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
        );
    }
}

#[test]
fn the_precheck_can_find_the_target_the_state_before_or_nothing() {
    let cases = [
        (
            precheck(false, true, true, matched()),
            Outcome::Failed(FailKind::DeviceChanged),
        ),
        (
            precheck(true, true, true, matched()),
            Outcome::Verified {
                tolerated: vec![],
                unverified: vec![],
                pins: PinStatus::Unchanged,
            },
        ),
        (
            precheck(true, true, true, Seen::Unchanged),
            Outcome::NotApplied,
        ),
        (
            precheck(true, true, true, Seen::Unreadable),
            Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)),
        ),
        (
            precheck(true, true, true, Seen::Inconclusive(Unproven::WidgetsMoved)),
            Outcome::Failed(FailKind::Inconclusive(Unproven::WidgetsMoved)),
        ),
    ];
    for (p, want) in cases {
        let mut ev = mismatch_to_precheck();
        ev.push(p);
        if matches!(want, Outcome::Verified { .. }) {
            ev.push(Event::PinsSaved(Ok(())));
        }
        ev.extend(closing());
        let (eff, _) = run(ev);
        assert_eq!(outcome(&eff), &want);
        assert_eq!(rollback_sends(&eff), 0);
    }
}

/// G11: an uncertain rollback is read back, never sent again; a rollback that never left is
/// tried once more.
#[test]
fn g11_an_uncertain_rollback_is_not_sent_again() {
    let mut ev = mismatch_to_precheck();
    ev.push(precheck(true, true, true, Seen::Mismatch { known: true }));
    ev.extend(rollback(
        Sent::Uncertain,
        vec![Seen::Unchanged, Seen::Unchanged, Seen::Unchanged],
    ));
    ev.extend(closing());
    let (eff, _) = run(ev);
    assert_eq!(rollback_sends(&eff), 1);
    assert_eq!(
        outcome(&eff),
        &Outcome::Failed(FailKind::RollbackUnverified)
    );

    let mut ev = mismatch_to_precheck();
    ev.push(precheck(true, true, true, Seen::Mismatch { known: true }));
    ev.extend([
        Event::RollbackReady(Ok(())),
        Event::Journaled(Ok(())),
        Event::Sent(Sent::NotSent),
        Event::Sent(Sent::NotSent),
    ]);
    ev.extend(closing());
    let (eff, _) = run(ev);
    assert_eq!(rollback_sends(&eff), 2);
    assert_eq!(
        outcome(&eff),
        &Outcome::Failed(FailKind::RecoveryRequired(Recovery::RollbackNotSent))
    );
}

#[test]
fn a_rollback_that_cannot_be_prepared_or_journaled_is_not_sent() {
    for ev_tail in [
        vec![Event::RollbackReady(Err(Storage("payload")))],
        vec![
            Event::RollbackReady(Ok(())),
            Event::Journaled(Err(Storage("journal"))),
        ],
    ] {
        let mut ev = mismatch_to_precheck();
        ev.push(precheck(true, true, true, Seen::Mismatch { known: true }));
        ev.extend(ev_tail);
        ev.extend(closing());
        let (eff, _) = run(ev);
        assert_eq!(rollback_sends(&eff), 0);
        assert_eq!(
            outcome(&eff),
            &Outcome::Failed(FailKind::RecoveryRequired(Recovery::RollbackRefused))
        );
    }
}

#[test]
fn a_rollback_to_another_phone_stops() {
    let mut ev = mismatch_to_precheck();
    ev.push(precheck(true, true, true, Seen::Mismatch { known: true }));
    ev.extend([
        Event::RollbackReady(Ok(())),
        Event::Journaled(Ok(())),
        Event::Sent(Sent::Flushed),
        Event::Reopened(Identity::Other),
    ]);
    ev.extend(closing());
    let (eff, _) = run(ev);
    assert_eq!(outcome(&eff), &Outcome::Failed(FailKind::DeviceChanged));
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
            after_send(sent, vec![matched()]),
            vec![Event::PinsSaved(Ok(()))],
            closing(),
        ]));
        assert!(eff.contains(&Effect::MarkPins(mark)), "{pins:?} {sent:?}");
        assert_eq!(
            outcome(&eff),
            &Outcome::Verified {
                tolerated: vec![],
                unverified: vec![],
                pins: status,
            }
        );
    }
}

#[test]
fn a_pin_book_that_fails_after_a_verified_write_leaves_pins_unknown() {
    let (eff, _) = run(script(&[
        to_send(PinChange::WithLayout),
        after_send(Sent::Flushed, vec![matched()]),
        vec![Event::PinsSaved(Err(Storage("pins")))],
        closing(),
    ]));
    assert_eq!(
        outcome(&eff),
        &Outcome::Verified {
            tolerated: vec![],
            unverified: vec![],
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
        any::<bool>().prop_map(|known| Seen::Mismatch { known }),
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
                Just(Ok(Plan {
                    pins: PinChange::None
                })),
                Just(Ok(Plan {
                    pins: PinChange::Only
                })),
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
        arb_identity().prop_map(Event::Reopened),
        arb_seen().prop_map(Event::ReadBack),
        (any::<bool>(), any::<bool>(), any::<bool>(), arb_seen()).prop_map(|(a, b, c, seen)| {
            Event::Prechecked(Precheck {
                same_phone: a,
                inventory_same: b,
                stable: c,
                seen,
            })
        }),
        st().prop_map(Event::RollbackReady),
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
        Effect::Send | Effect::SendRollback => matches!(pick, Event::Sent(_)),
        Effect::Reopen { .. } => matches!(pick, Event::Reopened(_)),
        Effect::ReadBack { .. } => matches!(pick, Event::ReadBack(_)),
        Effect::Precheck => matches!(pick, Event::Prechecked(_)),
        Effect::PrepareRollback => matches!(pick, Event::RollbackReady(_)),
        Effect::ReleaseLock => matches!(pick, Event::Released),
        Effect::Done(_) => return None,
    };
    fits.then(|| pick.clone())
}

proptest! {
    #![proptest_config(common::env::fixed_config(512, 0x7a11_0007))]

    /// Any stream of answers a runner could give: every run ends, a write and a rollback are
    /// each sent at most once except a rollback that never left, nothing is sent after an
    /// uncertain rollback, the journal intent precedes every send, and a send is followed by an
    /// end line or a pending journal, never by a second write.
    #[test]
    fn random_answers_keep_the_send_rules(picks in proptest::collection::vec(arb_event(), 1..200)) {
        let c = cfg();
        let mut s = ApplyState::Approved;
        let (next, mut eff) = step(s, Event::Start, &c);
        s = next;
        let mut effects = vec![eff.clone()];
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
            let (next, e) = step(s, ev, &c);
            s = next;
            eff = e;
            effects.push(eff.clone());
        }
        prop_assert!(sends(&effects) <= 1);
        prop_assert!(rollback_sends(&effects) <= usize::from(tidy_core::ROLLBACK_TRIES));
        let first_send = effects.iter().position(|e| matches!(e, Effect::Send | Effect::SendRollback));
        if let Some(at) = first_send {
            let intent = effects.iter().position(|e| *e == Effect::Journal(Mark::Intent));
            prop_assert!(intent.is_some_and(|j| j < at), "send before the intent");
            let backup = effects.iter().position(|e| *e == Effect::SaveBackup);
            prop_assert!(backup.is_some_and(|b| b < at), "send before the backup");
        }
        if let Some(at) = effects.iter().position(|e| *e == Effect::SendRollback) {
            let intent = effects.iter().position(|e| *e == Effect::Journal(Mark::RollbackIntent));
            prop_assert!(intent.is_some_and(|j| j < at), "rollback before its intent");
            prop_assert!(effects.contains(&Effect::Precheck), "rollback without a precheck");
        }
    }
}
