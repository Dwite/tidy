//! The apply state machine (O§7, C§7): a pure [`step`] from a state and one event to the next
//! state and one effect. The engine's runner performs each effect (a lock, a read, a send, a
//! journal line) and feeds back the one event it produces. No I/O, no clock here.
//!
//! The runner judges what it reads through the editing session (`compare_readback`) and hands
//! [`step`] only the verdict ([`Seen`]), so every decision about the phone is made here, in one
//! table, and the guards below can be tested without a device:
//!
//! - G9: a tolerance is no evidence. [`Seen::Inconclusive`] keeps polling, and at the last
//!   attempt ends in [`FailKind::Inconclusive`]: never verified, never rolled back.
//! - G10: before a rollback the runner reads the phone again and checks identity and inventory.
//!   Only a mismatch that the readback already showed, unchanged since ([`Precheck::stable`]),
//!   with the same inventory, and that is a known SpringBoard side effect at every site
//!   ([`Seen::Mismatch`] `known`), is rolled back. Anything else is
//!   [`Recovery::Changed`]: someone else may have edited the phone, so a human approves a
//!   Restore.
//! - G11: a send whose outcome is unknown ([`Sent::Uncertain`]) is never sent again. Only a
//!   rollback that provably never left the host ([`Sent::NotSent`]) is tried once more.
//! - G13: [`Looked::already`] means the read equals the target and the pin book says the pins
//!   are on the phone too. A pin-only change whose send was uncertain ends with
//!   [`PinStatus::Unknown`].
//!
//! A rollback never recurses: its readback ends in [`Outcome::Restored`] or
//! [`FailKind::RollbackUnverified`].

use std::time::Duration;

use crate::compare::{Tolerance, Unproven, Unverifiable};
use crate::decode::DecodeError;
use crate::device::DeviceError;
use crate::inventory::InventoryError;
use crate::journal::Ended;
use crate::payload::PayloadError;
use crate::validate::Rejection;

/// Readback timing and the drift switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApplyConfig {
    /// Readbacks after a send, at least 1 (P24).
    pub readbacks: u8,
    /// Wait before the first readback.
    pub first_delay: Duration,
    /// Wait between readbacks, and between reconnect tries.
    pub interval: Duration,
    /// Write over edits made on the phone since the plan's read (drift). It never skips the
    /// identity check, and the draft must still be the approved one.
    pub force: bool,
}

impl Default for ApplyConfig {
    /// Six readbacks three seconds apart (P24).
    fn default() -> Self {
        Self {
            readbacks: 6,
            first_delay: Duration::from_secs(3),
            interval: Duration::from_secs(3),
            force: false,
        }
    }
}

/// How often a rollback that never left the host is tried in all.
pub const ROLLBACK_TRIES: u8 = 2;

/// What became of a send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// The request went out and the connection closed cleanly.
    Flushed,
    /// Nothing left the host: the connection never opened.
    NotSent,
    /// The request may have reached the phone: an error during or after the write.
    Uncertain,
}

/// A readback, as the session judged it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    Match {
        tolerated: Vec<Tolerance>,
        unverified: Vec<Unverifiable>,
    },
    Unchanged,
    Inconclusive(Unproven),
    /// `known`: every mismatch site carries a pitfall hint, a known SpringBoard side effect.
    Mismatch {
        known: bool,
    },
    /// The read failed, or the reply did not decode.
    Unreadable,
}

/// The phone answered `Identify` (or a reopen) with this.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Identity {
    Same,
    Other,
    Failed(DeviceError),
}

/// How the lock attempt went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    Taken,
    Busy,
    /// The lock file could not be opened.
    Failed,
}

/// What the look before the write found. The runner reads the phone, the inventory and the grid,
/// and judges them; [`step`] decides in the order of O§7: already applied, then drift, then the
/// plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Looked {
    /// The read equals the target, and the pin book says the target's pins are on the phone.
    pub already: bool,
    /// The phone changed since the plan's read.
    pub drift: bool,
    /// The payload is built, or why not.
    pub plan: Result<Plan, AbortReason>,
}

/// A write that is ready to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub pins: PinChange,
}

/// What the write does to pins, by the pin book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinChange {
    /// The pin book already holds the draft's pins.
    None,
    /// Pins change, and so does the layout.
    WithLayout,
    /// Only pins change: before and target read the same (G13).
    Only,
}

/// The re-read before a rollback (G10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Precheck {
    /// The phone reports the UDID of the plan.
    pub same_phone: bool,
    /// The inventory read again equals the one the write used.
    pub inventory_same: bool,
    /// The reply equals the last readback, byte for byte: nothing changed the phone since.
    pub stable: bool,
    pub seen: Seen,
}

/// What the pin book is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinMark {
    /// Before the send: the draft's pages hold pins of unknown state.
    Pending,
    /// The write landed and its pins went with it.
    Known,
    /// The write landed, but whether its pins did is unknown (G13).
    Unknown,
}

/// Which journal line to write. The runner fills in the details it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Intent,
    RollbackIntent,
    End(Ended),
}

/// One thing for the runner to do. Each produces exactly one [`Event`], except
/// [`Effect::Done`].
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Take the per-UDID write lock. → [`Event::Lock`]
    TakeLock,
    /// Read the UDID on a fresh connection. → [`Event::Identity`]
    Identify,
    /// Read the grid, the inventory and the icon state; plan and build the payload.
    /// → [`Event::Looked`]
    Look,
    /// Save the reply the look read. → [`Event::BackupSaved`]
    SaveBackup,
    /// Append and sync one journal line. → [`Event::Journaled`]
    Journal(Mark),
    /// Save the pin book. → [`Event::PinsSaved`]
    MarkPins(PinMark),
    /// Send the payload once, on its own connection. → [`Event::Sent`]
    Send,
    /// Wait, then reconnect and identify. → [`Event::Reopened`]
    Reopen {
        after: Duration,
    },
    /// Wait, then read and judge against the target (or, during a rollback, the backup).
    /// → [`Event::ReadBack`]
    ReadBack {
        after: Duration,
    },
    /// Re-read, re-identify, re-read the inventory (G10). → [`Event::Prechecked`]
    Precheck,
    /// Build the payload of the backup with the fresh inventory. → [`Event::RollbackReady`]
    PrepareRollback,
    /// Send the rollback payload once. → [`Event::Sent`]
    SendRollback,
    /// → [`Event::Released`]
    ReleaseLock,
    Done(Outcome),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Start,
    Lock(Lock),
    Identity(Identity),
    Looked(Looked),
    BackupSaved(Result<(), Storage>),
    Journaled(Result<(), Storage>),
    PinsSaved(Result<(), Storage>),
    Sent(Sent),
    Reopened(Identity),
    ReadBack(Seen),
    Prechecked(Precheck),
    RollbackReady(Result<(), Storage>),
    Released,
}

/// A local store failed. Fixed text: no path, no id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0} failed")]
pub struct Storage(pub &'static str);

/// Why nothing was written.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AbortReason {
    /// Another apply holds the write lock of this phone.
    LockBusy,
    /// Another phone answered, or none.
    OtherDevice,
    /// An earlier apply on this phone is not closed: run recovery first.
    Unresolved,
    /// The pin ledger is corrupt (G12): repair it first.
    PinLedger,
    /// The phone changed since the plan's read, and `force` is off.
    Drift,
    /// The draft is not the approved one any more, or the grid changed.
    PlanChanged,
    Rejected(Rejection),
    Payload(PayloadError),
    Device(DeviceError),
    /// The inventory did not decode (G7: no write without a complete inventory).
    Inventory(InventoryError),
    /// The icon state read before the write did not decode.
    Unreadable(DecodeError),
    Storage(Storage),
    /// The send's connection never opened.
    NotSent,
}

/// Why a write that may have reached the phone did not end verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailKind {
    /// Another phone answered after the send (P23, P28). Nothing more is sent.
    DeviceChanged,
    /// Every readback was within a tolerance that proves nothing (G9). No rollback.
    Inconclusive(Unproven),
    /// A pin-only change whose outcome is unknown: the read cannot tell (G13).
    PinsUnknown,
    /// A human must look and approve a Restore from the backup.
    RecoveryRequired(Recovery),
    /// The rollback was sent and its readback never matched the backup (G11: no second send).
    RollbackUnverified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// The phone holds neither the state before nor the target, and the change is not one tidy
    /// can attribute to its own write (G10).
    Changed,
    /// The phone could not be read after the send.
    Unreadable,
    /// The rollback could not be prepared or journaled.
    RollbackRefused,
    /// The rollback never left the host, in every try.
    RollbackNotSent,
}

/// The pins of a verified write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinStatus {
    /// The write changed no pin.
    Unchanged,
    /// The pins went out with a write that landed. A read cannot show them (P18).
    Sent,
    /// It is unknown whether the pins landed (G13).
    Unknown,
}

/// How an apply ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The readback matched the target. `tolerated` lists what the match had to allow, for the
    /// user to see; `unverified` what no read can check.
    Verified {
        tolerated: Vec<Tolerance>,
        unverified: Vec<Unverifiable>,
        pins: PinStatus,
    },
    /// The phone already held the target, pins included. Nothing was sent.
    AlreadyApplied,
    /// The phone still holds the state before. The write did not land.
    NotApplied,
    /// The rollback landed: the phone holds the backup again.
    Restored,
    Failed(FailKind),
    /// Nothing was sent.
    Aborted(AbortReason),
}

/// The write that went out, as far as the readback needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Write {
    pub pins: PinChange,
    pub send: Sent,
}

/// Where an apply is. Each state holds only what is valid in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyState {
    Approved,
    Locking,
    Identifying,
    Looking,
    BackingUp(Plan),
    Journaling(Plan),
    PinsPending(Plan),
    Sending(Plan),
    Reopening {
        w: Write,
        tries: u8,
    },
    ReadingBack {
        w: Write,
        attempt: u8,
        last: Seen,
    },
    Prechecking {
        w: Write,
    },
    PreparingRollback,
    JournalingRollback,
    SendingRollback {
        tries: u8,
    },
    ReopeningRollback {
        tries: u8,
    },
    ReadingRollback {
        attempt: u8,
    },
    /// A verified write tells the pin book what it sent.
    SettlingPins {
        outcome: Outcome,
        pins: PinStatus,
    },
    /// The journal's end line is being written.
    Closing(Outcome),
    Releasing(Outcome),
    Done(Outcome),
}

/// One transition. See the module docs and the transition table of O§7.
#[allow(clippy::too_many_lines)] // one table, read top to bottom
pub fn step(state: ApplyState, event: Event, cfg: &ApplyConfig) -> (ApplyState, Effect) {
    use ApplyState as S;
    use Event as E;
    let tries_max = cfg.readbacks.max(1);
    match (state, event) {
        (S::Approved, E::Start) => (S::Locking, Effect::TakeLock),
        (S::Locking, E::Lock(Lock::Taken)) => (S::Identifying, Effect::Identify),
        (S::Locking, E::Lock(Lock::Busy)) => done(Outcome::Aborted(AbortReason::LockBusy)),
        (S::Locking, E::Lock(Lock::Failed)) => {
            done(Outcome::Aborted(AbortReason::Storage(Storage("lock"))))
        }
        (S::Identifying, E::Identity(Identity::Same)) => (S::Looking, Effect::Look),
        (S::Identifying, E::Identity(Identity::Other)) => {
            release(Outcome::Aborted(AbortReason::OtherDevice))
        }
        (S::Identifying, E::Identity(Identity::Failed(err))) => {
            release(Outcome::Aborted(AbortReason::Device(err)))
        }
        (S::Looking, E::Looked(look)) => {
            if look.already {
                release(Outcome::AlreadyApplied)
            } else if look.drift && !cfg.force {
                release(Outcome::Aborted(AbortReason::Drift))
            } else {
                match look.plan {
                    Ok(p) => (S::BackingUp(p), Effect::SaveBackup),
                    Err(r) => release(Outcome::Aborted(r)),
                }
            }
        }
        (S::BackingUp(p), E::BackupSaved(Ok(()))) => {
            (S::Journaling(p), Effect::Journal(Mark::Intent))
        }
        // A journal line that did not sync may still be on disk: recovery reads the phone.
        (S::BackingUp(_), E::BackupSaved(Err(st))) | (S::Journaling(_), E::Journaled(Err(st))) => {
            release(Outcome::Aborted(AbortReason::Storage(st)))
        }
        (S::Journaling(p), E::Journaled(Ok(()))) => {
            (S::PinsPending(p), Effect::MarkPins(PinMark::Pending))
        }
        (S::PinsPending(p), E::PinsSaved(Ok(()))) => (S::Sending(p), Effect::Send),
        (S::PinsPending(_), E::PinsSaved(Err(st))) => {
            close(Outcome::Aborted(AbortReason::Storage(st)))
        }
        (S::Sending(_), E::Sent(Sent::NotSent)) => close(Outcome::Aborted(AbortReason::NotSent)),
        (S::Sending(p), E::Sent(send)) => (
            S::Reopening {
                w: Write { pins: p.pins, send },
                tries: 1,
            },
            Effect::Reopen {
                after: Duration::ZERO,
            },
        ),
        (S::Reopening { w, .. }, E::Reopened(Identity::Same)) => (
            S::ReadingBack {
                w,
                attempt: 1,
                last: Seen::Unreadable,
            },
            Effect::ReadBack {
                after: cfg.first_delay,
            },
        ),
        (S::Reopening { .. } | S::ReopeningRollback { .. }, E::Reopened(Identity::Other)) => {
            close(Outcome::Failed(FailKind::DeviceChanged))
        }
        (S::Reopening { w, tries }, E::Reopened(Identity::Failed(_))) if tries < tries_max => (
            S::Reopening {
                w,
                tries: tries + 1,
            },
            Effect::Reopen {
                after: cfg.interval,
            },
        ),
        (S::Reopening { .. }, E::Reopened(Identity::Failed(_))) => close(Outcome::Failed(
            FailKind::RecoveryRequired(Recovery::Unreadable),
        )),
        (
            S::ReadingBack { w, .. },
            E::ReadBack(Seen::Match {
                tolerated,
                unverified,
            }),
        ) => verified(w, tolerated, unverified),
        (S::ReadingBack { w, attempt, .. }, E::ReadBack(seen)) if attempt < tries_max => (
            S::ReadingBack {
                w,
                attempt: attempt + 1,
                last: seen,
            },
            Effect::ReadBack {
                after: cfg.interval,
            },
        ),
        (S::ReadingBack { w, .. }, E::ReadBack(seen)) => match seen {
            Seen::Unchanged => close(Outcome::NotApplied),
            // G9: within a tolerance that the state before meets too, or a widget moved.
            Seen::Inconclusive(why) => close(Outcome::Failed(FailKind::Inconclusive(why))),
            _ => (S::Prechecking { w }, Effect::Precheck),
        },
        (S::Prechecking { w }, E::Prechecked(p)) => precheck(w, p),
        (S::PreparingRollback, E::RollbackReady(Ok(()))) => {
            (S::JournalingRollback, Effect::Journal(Mark::RollbackIntent))
        }
        (S::PreparingRollback, E::RollbackReady(Err(_)))
        | (S::JournalingRollback, E::Journaled(Err(_))) => close(Outcome::Failed(
            FailKind::RecoveryRequired(Recovery::RollbackRefused),
        )),
        (S::JournalingRollback, E::Journaled(Ok(()))) => {
            (S::SendingRollback { tries: 1 }, Effect::SendRollback)
        }
        // G11: only a rollback that never left the host goes again. An uncertain one is read.
        (S::SendingRollback { tries }, E::Sent(Sent::NotSent)) if tries < ROLLBACK_TRIES => (
            S::SendingRollback { tries: tries + 1 },
            Effect::SendRollback,
        ),
        (S::SendingRollback { .. }, E::Sent(Sent::NotSent)) => close(Outcome::Failed(
            FailKind::RecoveryRequired(Recovery::RollbackNotSent),
        )),
        (S::SendingRollback { .. }, E::Sent(_)) => (
            S::ReopeningRollback { tries: 1 },
            Effect::Reopen {
                after: Duration::ZERO,
            },
        ),
        (S::ReopeningRollback { .. }, E::Reopened(Identity::Same)) => (
            S::ReadingRollback { attempt: 1 },
            Effect::ReadBack {
                after: cfg.first_delay,
            },
        ),
        (S::ReopeningRollback { tries }, E::Reopened(Identity::Failed(_))) if tries < tries_max => {
            (
                S::ReopeningRollback { tries: tries + 1 },
                Effect::Reopen {
                    after: cfg.interval,
                },
            )
        }
        (S::ReadingRollback { .. }, E::ReadBack(Seen::Match { .. })) => close(Outcome::Restored),
        (S::ReadingRollback { attempt }, E::ReadBack(_)) if attempt < tries_max => (
            S::ReadingRollback {
                attempt: attempt + 1,
            },
            Effect::ReadBack {
                after: cfg.interval,
            },
        ),
        // G11: a rollback is sent once. However its readback ends, it is not sent again.
        (S::ReadingRollback { .. }, E::ReadBack(_))
        | (S::ReopeningRollback { .. }, E::Reopened(Identity::Failed(_))) => {
            close(Outcome::Failed(FailKind::RollbackUnverified))
        }
        (S::SettlingPins { outcome, .. }, E::PinsSaved(Ok(()))) => close(outcome),
        // The pin book still says pending: unknown, which only costs a write next time.
        (
            S::SettlingPins {
                outcome:
                    Outcome::Verified {
                        tolerated,
                        unverified,
                        ..
                    },
                pins,
            },
            E::PinsSaved(Err(_)),
        ) => close(Outcome::Verified {
            tolerated,
            unverified,
            pins: if pins == PinStatus::Unchanged {
                pins
            } else {
                PinStatus::Unknown
            },
        }),
        (S::Closing(o), E::Journaled(_)) => release(o),
        (S::Releasing(o), E::Released) | (S::Done(o), _) => (S::Done(o.clone()), Effect::Done(o)),
        // The runner never feeds anything else. Fail safe: no send, and no journal line, so a
        // journaled intent stays pending and recovery reads the phone.
        (_, _) => release(Outcome::Failed(FailKind::RecoveryRequired(
            Recovery::Changed,
        ))),
    }
}

/// The re-read before a rollback decides (G10).
fn precheck(w: Write, p: Precheck) -> (ApplyState, Effect) {
    if !p.same_phone {
        return close(Outcome::Failed(FailKind::DeviceChanged));
    }
    match p.seen {
        // The write landed late: the precheck is a readback like the others.
        Seen::Match {
            tolerated,
            unverified,
        } => verified(w, tolerated, unverified),
        Seen::Unchanged => close(Outcome::NotApplied),
        Seen::Inconclusive(why) => close(Outcome::Failed(FailKind::Inconclusive(why))),
        Seen::Unreadable => close(Outcome::Failed(FailKind::RecoveryRequired(
            Recovery::Unreadable,
        ))),
        Seen::Mismatch { known } => {
            if known && p.stable && p.inventory_same {
                (ApplyState::PreparingRollback, Effect::PrepareRollback)
            } else {
                close(Outcome::Failed(FailKind::RecoveryRequired(
                    Recovery::Changed,
                )))
            }
        }
    }
}

/// A readback matched the target.
fn verified(
    w: Write,
    tolerated: Vec<Tolerance>,
    unverified: Vec<Unverifiable>,
) -> (ApplyState, Effect) {
    // G13: the readback of a pin-only change proves nothing about pins; only a clean send does.
    let known = w.pins != PinChange::Only || w.send == Sent::Flushed;
    let pins = match w.pins {
        PinChange::None => PinStatus::Unchanged,
        _ if known => PinStatus::Sent,
        _ => PinStatus::Unknown,
    };
    let mark = if known {
        PinMark::Known
    } else {
        PinMark::Unknown
    };
    (
        ApplyState::SettlingPins {
            outcome: Outcome::Verified {
                tolerated,
                unverified,
                pins,
            },
            pins,
        },
        Effect::MarkPins(mark),
    )
}

/// End without a journal (nothing was journaled yet): release the lock.
fn release(o: Outcome) -> (ApplyState, Effect) {
    (ApplyState::Releasing(o), Effect::ReleaseLock)
}

/// End an apply whose intent is journaled: write the end line, then release.
fn close(o: Outcome) -> (ApplyState, Effect) {
    let mark = Mark::End(Ended::of(&o));
    (ApplyState::Closing(o), Effect::Journal(mark))
}

/// The end of an apply that never took the lock.
fn done(o: Outcome) -> (ApplyState, Effect) {
    (ApplyState::Done(o.clone()), Effect::Done(o))
}
