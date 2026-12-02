//! Review round 3 (PR 14): the settle window against an independent oracle, every case.
//!
//! Rounds 1 to 3 each found a new recovery edge case. So the rule is one function
//! (`tidy_core::judge`), and this file checks it, through `reconcile` and through `step`, against
//! a spec written here in plain terms. The spec shares no code with the implementation: it reads
//! a window as a string of letters.
//!
//! Recovery alphabet, one letter per read (upper case: on another grid than the approved one):
//!
//! - `u`: the read failed;
//! - `b` / `B`: the content before;
//! - `t` / `T`: the target's content;
//! - `x` / `X`: a third content.
//!
//! The spec (core-opus §7), for a window of `n` reads recorded in the intent:
//!
//! | Outcome           | When                                                                     |
//! |-------------------|--------------------------------------------------------------------------|
//! | `Changed`         | an upper-case letter or an `x` anywhere; or the window is complete, has no `u`, is no pin-only change, and a `b` follows a `t` |
//! | stays open        | not `Changed`, and fewer than `n` letters or a `u`                       |
//! | `PinsUnknown`     | a pin-only change, and none of the above                                 |
//! | `NotApplied`      | at least `n` letters, all `b`                                            |
//! | `Verified`/`Restored` | at least `n` letters, all `b` or `t`, at least one `t`, no `b` after a `t`, not pin-only |
//!
//! The journal closes exactly when the window has at least `n` letters and no `u`. A success
//! lists the target's limits and pins of unknown state.
//!
//! Live alphabet: `u` (unreadable), `b` (unchanged), `t` (match), `i` (inconclusive, G9), `x`
//! (mismatch, also a read on another grid). The window is always whole. `Changed`: an `x`, or no
//! `u` and no `i` and a `b` after a `t`. Else stays open: a `u`. Else `Inconclusive`: an `i`. Else
//! `NotApplied`: all `b`. Else a success. The journal closes exactly when there is no `u`.

use std::time::Duration;

use tidy_core::{
    ApplyConfig, ApplyState, BackupId, ContentDigest, Effect, Event, FailKind, GridDigest,
    Identity, Lock, Looked, Mark, Observed, Outcome, Pending, PhoneRead, PinChange, PinStatus,
    Plan, Readback, Record, Recovery, Seen, Sent, SettlePolicy, Unproven, Unverifiable, WriteKind,
    decode_journal, pending, reconcile, step,
};

/// Every string of `alphabet` up to `max` letters, the empty one too.
fn words(alphabet: &[char], max: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut last = vec![String::new()];
    for _ in 0..max {
        last = last
            .iter()
            .flat_map(|w| alphabet.iter().map(move |c| format!("{w}{c}")))
            .collect();
        out.extend(last.iter().cloned());
    }
    out
}

/// What the spec says, in words the test compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Want {
    Success,
    NotApplied,
    PinsUnknown,
    Inconclusive,
    Changed,
    Open,
}

/// A `b` comes after a `t`.
fn before_after_target(w: &str) -> bool {
    match (w.find('t'), w.rfind('b')) {
        (Some(t), Some(b)) => b > t,
        _ => false,
    }
}

/// The recovery spec of the module docs, one rule per line.
fn recovery_spec(w: &str, n: usize, pins_only: bool) -> (Want, bool) {
    let complete = w.len() >= n;
    let failed = w.contains('u');
    let close = complete && !failed;
    let off_grid = w.chars().any(|c| c.is_ascii_uppercase());
    let third = w.contains('x');
    let changed =
        off_grid || third || (complete && !failed && !pins_only && before_after_target(w));
    let open = !changed && (!complete || failed);
    let pins_unknown = !changed && !open && pins_only;
    let not_applied = !changed && !open && !pins_only && w.chars().all(|c| c == 'b');
    let success = !changed
        && !open
        && !pins_only
        && w.contains('t')
        && w.chars().all(|c| c == 'b' || c == 't')
        && !before_after_target(w);
    let hits = [
        (changed, Want::Changed),
        (open, Want::Open),
        (pins_unknown, Want::PinsUnknown),
        (not_applied, Want::NotApplied),
        (success, Want::Success),
    ];
    let held: Vec<Want> = hits.iter().filter(|h| h.0).map(|h| h.1).collect();
    assert_eq!(
        held.len(),
        1,
        "the spec names one outcome for {w:?}: {held:?}"
    );
    (held[0], close)
}

/// The live spec of the module docs.
fn live_spec(w: &str) -> (Want, bool) {
    let failed = w.contains('u');
    let unsure = w.contains('i');
    let changed = w.contains('x') || (!failed && !unsure && before_after_target(w));
    let want = if changed {
        Want::Changed
    } else if failed {
        Want::Open
    } else if unsure {
        Want::Inconclusive
    } else if w.chars().all(|c| c == 'b') {
        Want::NotApplied
    } else {
        Want::Success
    };
    (want, !failed)
}

fn digest(n: u8) -> ContentDigest {
    ContentDigest::from_hex(&format!("{n:02x}").repeat(32)).unwrap()
}

fn grid(n: u8) -> GridDigest {
    GridDigest::from_hex(&format!("{n:02x}").repeat(32)).unwrap()
}

const APPROVED: u8 = 5;

fn limits() -> Vec<Unverifiable> {
    vec![Unverifiable::Pins, Unverifiable::HiddenPages]
}

fn reload_intent(kind: WriteKind, pins_only: bool, written_cfg: &ApplyConfig) -> Pending {
    let intent = Record::Intent {
        kind,
        source: (kind == WriteKind::Restore).then(|| tidy_core::OfferSource {
            apply: tidy_core::ApplyId::parse("apply-1").unwrap(),
            key: tidy_core::OfferKey {
                before: digest(2),
                seen: tidy_core::PhoneRead {
                    content: digest(1),
                    grid: tidy_core::GridDigest::from_hex(&"05".repeat(32)).unwrap(),
                },
            },
        }),
        payload: [3; 32],
        backup: BackupId::parse("b").unwrap(),
        before: digest(1),
        target: digest(2),
        grid: grid(APPROVED),
        pins_only,
        limits: limits(),
        settle: written_cfg.settle_policy(),
    };
    let records = decode_journal(intent.encode().as_bytes()).unwrap();
    let p = pending(&records).unwrap();
    assert_eq!(p.settle, written_cfg.settle_policy());
    p
}

fn recovery_read(c: char) -> Readback {
    let on = if c.is_ascii_uppercase() { 6 } else { APPROVED };
    let content = match c.to_ascii_lowercase() {
        'u' => return Readback::Unreadable,
        'b' => 1,
        't' => 2,
        'x' => 9,
        other => panic!("{other}"),
    };
    Readback::Read(PhoneRead {
        content: digest(content),
        grid: grid(on),
    })
}

/// What an outcome is, in the spec's words. A success must list the target's limits.
fn named(kind: WriteKind, o: &Outcome) -> Want {
    match (kind, o) {
        (WriteKind::Apply, Outcome::Verified { unverified, .. })
        | (WriteKind::Restore, Outcome::Restored { unverified, .. }) => {
            assert_eq!(unverified, &limits(), "a success lists the target's limits");
            Want::Success
        }
        (_, Outcome::NotApplied) => Want::NotApplied,
        (_, Outcome::Failed(FailKind::PinsUnknown)) => Want::PinsUnknown,
        (_, Outcome::Failed(FailKind::Inconclusive(_))) => Want::Inconclusive,
        (_, Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))) => Want::Changed,
        (_, Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable))) => Want::Open,
        (k, o) => panic!("{k:?}: {o:?}"),
    }
}

/// Every window of up to 4 reads over the 7 letters, windows of 2 to 4, Apply and Restore,
/// pin-only or not: `reconcile` says what the spec says, and closes when it says. A window of one
/// read is below the settle floor (review of PR 17): no journal holds one.
#[test]
fn recovery_agrees_with_the_spec_on_every_window() {
    let all = words(&['u', 'b', 'B', 't', 'T', 'x', 'X'], 4);
    let mut cases = 0;
    for n in SettlePolicy::MIN_READBACKS..=4u8 {
        let written_cfg = ApplyConfig {
            readbacks: n,
            interval: Duration::from_millis(3250),
            ..ApplyConfig::default()
        };
        for kind in [WriteKind::Apply, WriteKind::Restore] {
            for pins_only in [false, true] {
                let p = reload_intent(kind, pins_only, &written_cfg);
                for caller_count in [1, 6] {
                    let caller_cfg = ApplyConfig {
                        readbacks: caller_count,
                        interval: Duration::from_secs(2),
                        ..ApplyConfig::default()
                    };
                    for w in &all {
                        // Model observations a restarted caller could supply with its own
                        // read budget. Only the persisted policy defines completeness.
                        let w = &w[..w.len().min(usize::from(caller_cfg.readbacks))];
                        let seen = Observed::Phone(w.chars().map(recovery_read).collect());
                        let (o, close) = reconcile(&p, &seen);
                        let want = recovery_spec(w, usize::from(n), pins_only);
                        assert_eq!(
                            (named(kind, &o), close),
                            want,
                            "{kind:?} pins_only={pins_only} stored={n} caller={caller_count} {w:?}: {o:?}"
                        );
                        // The safety rules of review round 3, as asserts of their own.
                        let complete = w.len() >= usize::from(n);
                        let all_read = !w.contains('u');
                        let on_grid = !w.chars().any(|c| c.is_ascii_uppercase());
                        if matches!(o, Outcome::Verified { .. } | Outcome::Restored { .. }) {
                            assert!(complete && all_read && on_grid, "{w:?}");
                            assert!(matches!(
                                o,
                                Outcome::Verified {
                                    pins: PinStatus::Unknown,
                                    ..
                                } | Outcome::Restored {
                                    pins: PinStatus::Unknown,
                                    ..
                                }
                            ));
                        }
                        if o == Outcome::NotApplied {
                            assert!(complete && w.chars().all(|c| c == 'b'), "{w:?}");
                        }
                        if !on_grid {
                            assert_eq!(
                                o,
                                Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
                            );
                        }
                        assert_eq!(close, complete && all_read, "{w:?}");
                        cases += 1;
                    }
                }
            }
        }
    }
    assert_eq!(cases, 3 * 2 * 2 * 2 * 2801);
}

#[test]
fn a_restart_cannot_shorten_or_extend_the_intent_window() {
    let written_cfg = ApplyConfig::default();
    let p = reload_intent(WriteKind::Apply, false, &written_cfg);
    for caller_count in [1, 8] {
        let caller_cfg = ApplyConfig {
            readbacks: caller_count,
            interval: Duration::ZERO,
            ..ApplyConfig::default()
        };
        let observed = |w: &str| Observed::Phone(w.chars().map(recovery_read).collect());
        if caller_cfg.readbacks < p.settle.readbacks.get() {
            let prefix = &"bbbbbt"[..usize::from(caller_cfg.readbacks)];
            let (o, close) = reconcile(&p, &observed(prefix));
            assert_eq!((named(p.kind, &o), close), (Want::Open, false));
        }
        let (o, close) = reconcile(&p, &observed("bbbbbt"));
        assert_eq!((named(p.kind, &o), close), (Want::Success, true));
    }
}

/// No read at all, and another phone: the journal stays open.
#[test]
fn recovery_without_a_read_of_this_phone_stays_open() {
    let cfg = ApplyConfig::default();
    let p = reload_intent(WriteKind::Apply, false, &cfg);
    let (o, close) = reconcile(&p, &Observed::Unreadable);
    assert_eq!(
        (o, close),
        (
            Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)),
            false
        )
    );
    let (o, close) = reconcile(&p, &Observed::OtherDevice);
    assert_eq!(
        (o, close),
        (Outcome::Failed(FailKind::DeviceChanged), false)
    );
}

/// The shortest window a config may ask for.
fn min_len() -> usize {
    usize::from(SettlePolicy::MIN_READBACKS)
}

/// A window of one read is below the floor: the config sends nothing, and no journal holds it.
#[test]
fn a_window_of_one_read_is_below_the_floor() {
    let one = ApplyConfig {
        readbacks: 1,
        ..ApplyConfig::default()
    };
    let (_, eff) = step(ApplyState::Approved, Event::Start, &one);
    assert!(matches!(eff, Effect::Done(Outcome::Aborted(_))), "{eff:?}");
    let intent = Record::Intent {
        kind: WriteKind::Apply,
        source: None,
        payload: [3; 32],
        backup: BackupId::parse("b").unwrap(),
        before: digest(1),
        target: digest(2),
        grid: grid(APPROVED),
        pins_only: false,
        limits: limits(),
        settle: one.settle_policy(),
    };
    assert!(decode_journal(intent.encode().as_bytes()).is_err());
}

fn live_read(c: char) -> Seen {
    match c {
        'u' => Seen::Unreadable,
        'b' => Seen::Unchanged,
        't' => Seen::Match { tolerated: vec![] },
        'i' => Seen::Inconclusive(Unproven::BeforeToo),
        'x' => Seen::Mismatch,
        other => panic!("{other}"),
    }
}

/// Run one apply to its end: the window `w` after a clean send, every other effect answered
/// as a store and a phone that work would. The outcome and the number of end lines.
fn live(kind: WriteKind, w: &str) -> (Outcome, usize) {
    let cfg = ApplyConfig {
        readbacks: u8::try_from(w.len()).unwrap(),
        ..ApplyConfig::default()
    };
    let mut reads = w.chars().map(live_read);
    let mut s = ApplyState::Approved;
    let mut ev = Event::Start;
    let mut ends = 0;
    for _ in 0..100 {
        let (next, eff) = step(s, ev, &cfg);
        s = next;
        ev = match eff {
            Effect::TakeLock => Event::Lock(Lock::Taken),
            Effect::Identify => Event::Identity(Identity::Same),
            Effect::Look => Event::Looked(Looked {
                already: false,
                drift: false,
                plan: Ok(Plan {
                    pins: PinChange::None,
                    kind,
                    limits: limits(),
                }),
            }),
            Effect::SaveBackup => Event::BackupSaved(Ok(())),
            Effect::Journal(m) => {
                ends += usize::from(matches!(m, Mark::End(_)));
                Event::Journaled(Ok(()))
            }
            Effect::MarkPins(_) => Event::PinsSaved(Ok(())),
            Effect::Send => Event::Sent(Sent::Flushed),
            Effect::Reopen { .. } => Event::Reopened(Identity::Same),
            Effect::ReadBack { .. } => Event::ReadBack(reads.next().expect("a read too many")),
            Effect::ReleaseLock => Event::Released,
            Effect::Done(o) => {
                assert!(
                    reads.next().is_none(),
                    "{w:?}: the window was not read whole"
                );
                return (o, ends);
            }
        };
    }
    panic!("{w:?}: no end");
}

/// Every whole window of 2 to 4 reads over the 5 live verdicts, Apply and Restore: `step` says
/// what the spec says, reads the whole window, and writes an end line when it says.
#[test]
fn the_live_readback_agrees_with_the_spec_on_every_window() {
    let all = words(&['u', 'b', 't', 'i', 'x'], 4);
    for kind in [WriteKind::Apply, WriteKind::Restore] {
        for w in all.iter().filter(|w| w.len() >= min_len()) {
            let (o, ends) = live(kind, w);
            let (want, close) = live_spec(w);
            assert_eq!(named(kind, &o), want, "{kind:?} {w:?}: {o:?}");
            assert_eq!(ends, usize::from(close), "{kind:?} {w:?}");
        }
    }
}

/// Live and recovery are one rule: over the letters both have (on the approved grid), a whole
/// window ends the same way and closes the same way.
#[test]
fn live_and_recovery_judge_a_window_alike() {
    for w in words(&['u', 'b', 't', 'x'], 4)
        .iter()
        .filter(|w| w.len() >= min_len())
    {
        let cfg = ApplyConfig {
            readbacks: u8::try_from(w.len()).unwrap(),
            ..ApplyConfig::default()
        };
        for kind in [WriteKind::Apply, WriteKind::Restore] {
            let (lo, ends) = live(kind, w);
            let seen = Observed::Phone(w.chars().map(recovery_read).collect());
            let (ro, close) = reconcile(&reload_intent(kind, false, &cfg), &seen);
            assert_eq!(named(kind, &lo), named(kind, &ro), "{kind:?} {w:?}");
            assert_eq!(ends, usize::from(close), "{kind:?} {w:?}");
        }
    }
}
