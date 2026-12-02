//! The apply state machine (O§7, C§7): a pure [`step`] from a state and one event to the next
//! state and one effect. The engine's runner performs each effect (a lock, a read, a send, a
//! journal line) and feeds back the one event it produces. No I/O, no clock here.
//!
//! The runner judges what it reads through the editing session (`compare_readback`) and hands
//! [`step`] only the verdict ([`Seen`]), so every decision about the phone is made here, in one
//! table, and the guards below can be tested without a device:
//!
//! - No automatic rollback (user decision 2026-12-01, G10). A write that leaves the phone in
//!   neither the state before nor the target ends in [`Recovery::Changed`]: the app shows the
//!   difference and offers a Restore. A Restore is a write of its own ([`WriteKind::Restore`]): a
//!   human approves it, and it runs this whole machine again with a fresh look (lock, identity,
//!   inventory, and a new read that must still be the state the human saw). tidy cannot tell
//!   its own side effect from an edit someone made while the write ran, so it never writes over
//!   either on its own.
//! - G9: a tolerance is no evidence. [`Seen::Inconclusive`] keeps polling, and at the last
//!   attempt ends in [`FailKind::Inconclusive`]: never verified.
//! - G11: a write is sent once. A send whose outcome is unknown ([`Sent::Uncertain`]) is read
//!   back, never sent again. One that provably never left the host ([`Sent::NotSent`]) ends the
//!   apply; only a new approval, with its own look, sends again.
//! - G13: [`Looked::already`] means the read equals the target and the pin book says the pins
//!   are on the phone too. A pin-only change whose send was uncertain ends with
//!   [`PinStatus::Unknown`].
//! - The settle window is read whole, also after a match, and judged by [`judge`], the rule
//!   crash recovery uses too. `Verified` needs the state before, then only the target;
//!   `NotApplied` needs every read to be the state before. A mismatch anywhere is
//!   [`Recovery::Changed`]. Only a window whose every read succeeded closes the journal: a read
//!   that failed anywhere leaves it open, even after a mismatch.
//! - A phone that cannot be read after the send, or another phone that answers after it, leaves
//!   the journal open: no end line, so new writes to the first phone stay blocked until recovery
//!   reads it.
//! - The runner checks the look again right before the send, after the backup, the intent and
//!   the pin book are durable: the phone gave no answer since the look, and the approved content
//!   is still what goes out. If not, it answers [`Event::Withheld`]: nothing left the host, and
//!   the apply ends with the reason.

use std::num::NonZeroU8;
use std::time::Duration;

use crate::compare::{Tolerance, Unproven, Unverifiable};
use crate::decode::DecodeError;
use crate::device::DeviceError;
use crate::inventory::InventoryError;
use crate::journal::{Ended, WriteKind};
use crate::layout::ReadOnly;
use crate::payload::PayloadError;
use crate::settle::{SettlePolicy, SettleWindow, judge};
use crate::validate::Rejection;

/// Readback timing, the I/O deadline and the drift switch. Use the same config for every
/// transition of an apply and when journaling its intent. [`step`] checks it first
/// ([`Self::check`]): a config past a cap ends the apply [`AbortReason::Config`] before the
/// lock, with nothing sent and no journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApplyConfig {
    /// Readbacks after a send (P24). From [`SettlePolicy::MIN_READBACKS`] to
    /// [`SettlePolicy::MAX_READBACKS`]. Persist the effective value with
    /// [`Self::settle_policy`] so recovery uses the same window.
    pub readbacks: u8,
    /// Wait before the first readback. At most [`Self::interval`]: recovery waits the interval
    /// before its first read, so its first read never comes earlier after the send than the
    /// live one.
    pub first_delay: Duration,
    /// Wait between readbacks, and between reconnect tries. At most
    /// [`SettlePolicy::MAX_INTERVAL`]. The first delay and the later intervals span at least
    /// [`SettlePolicy::MIN_WINDOW`].
    pub interval: Duration,
    /// The longest one device call may take: identify, metrics, inventory, a read, a send, a
    /// reconnect. A read past it failed. A send past it is [`Sent::Uncertain`] (G11). At most
    /// [`Self::MAX_DEADLINE`].
    pub deadline: Duration,
    /// Write over edits made on the phone since the plan's read (drift). It never skips the
    /// identity check, and the draft must still be the approved one. A Restore ignores it.
    pub force: bool,
}

impl ApplyConfig {
    /// The effective settle policy. Save it in the intent before the send.
    pub fn settle_policy(&self) -> SettlePolicy {
        SettlePolicy {
            readbacks: NonZeroU8::new(self.readbacks).unwrap_or(NonZeroU8::MIN),
            interval: self.interval,
        }
    }

    /// The longest [`Self::deadline`]: twice the default of 15 s. A USB call answers in well
    /// under a second; a Wi-Fi reconnect (P23, P30-P32) takes seconds. A call that has not
    /// answered in 30 s is not going to, and every second of a deadline can keep the write lock.
    pub const MAX_DEADLINE: Duration = Duration::from_secs(30);
    /// The longest reply wait of a send (C5): ten times the default of 3 s. The engine checks
    /// it before the lock.
    pub const MAX_REPLY_WAIT: Duration = Duration::from_secs(30);

    /// The config is within the settle caps and floor, its first readback waits no longer than
    /// the interval, and a device call has at most [`Self::MAX_DEADLINE`]. A journal can only
    /// hold a settle policy within the bounds ([`SettlePolicy::within_bounds`]): the live window
    /// (`first_delay`, then an `interval` before each later read) is never longer than the
    /// recovery window (an `interval` before each read).
    ///
    /// The caps are compared before any arithmetic, and the window is summed with checked
    /// math: no value panics.
    pub fn check(&self) -> Result<(), ConfigError> {
        if self.readbacks > SettlePolicy::MAX_READBACKS {
            return Err(ConfigError::TooManyReadbacks);
        }
        if self.readbacks < SettlePolicy::MIN_READBACKS {
            return Err(ConfigError::TooFewReadbacks);
        }
        if self.interval > SettlePolicy::MAX_INTERVAL {
            return Err(ConfigError::IntervalTooLong);
        }
        if self.first_delay > self.interval {
            return Err(ConfigError::FirstDelayTooLong);
        }
        let live = self
            .interval
            .checked_mul(u32::from(self.readbacks - 1))
            .and_then(|later| later.checked_add(self.first_delay));
        if live.is_none_or(|live| live < SettlePolicy::MIN_WINDOW) {
            Err(ConfigError::WindowTooShort)
        } else if self.deadline > Self::MAX_DEADLINE {
            Err(ConfigError::DeadlineTooLong)
        } else {
            Ok(())
        }
    }
}

/// Why an [`ApplyConfig`] cannot run. Fixed words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    #[error("more readbacks than the settle cap")]
    TooManyReadbacks,
    #[error("fewer readbacks than the settle floor")]
    TooFewReadbacks,
    #[error("the readback interval is longer than the settle cap")]
    IntervalTooLong,
    #[error("the first readback waits longer than the readback interval")]
    FirstDelayTooLong,
    #[error("the readbacks span less time than the settle floor")]
    WindowTooShort,
    #[error("the device call deadline is longer than its cap")]
    DeadlineTooLong,
    #[error("the reply wait is longer than its cap")]
    ReplyWaitTooLong,
}

impl Default for ApplyConfig {
    /// Six readbacks three seconds apart (P24), 15 seconds per device call.
    fn default() -> Self {
        Self {
            readbacks: 6,
            first_delay: Duration::from_secs(3),
            interval: Duration::from_secs(3),
            deadline: Duration::from_secs(15),
            force: false,
        }
    }
}

/// What became of a send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// The request went out and the connection closed cleanly.
    Flushed,
    /// Nothing left the host: the connection never opened.
    NotSent,
    /// The request may have reached the phone: an error or a timeout during or after the write.
    Uncertain,
}

/// A readback, as the session judged it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    /// The target, within the listed tolerances. What no read can check is a property of the
    /// target, not of a read: it comes from [`Plan::limits`].
    Match {
        tolerated: Vec<Tolerance>,
    },
    Unchanged,
    Inconclusive(Unproven),
    /// Neither the target nor the state before. A pitfall hint names a lead for the user, never
    /// a cause, so the verdict carries none: no hint makes a mismatch safe to write over.
    Mismatch,
    /// The read failed, timed out, was not the phone's last answer, or did not decode.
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
    /// The phone changed since the plan's read (a Restore: since the human saw it).
    pub drift: bool,
    /// The payload is built, or why not.
    pub plan: Result<Plan, AbortReason>,
}

/// A write that is ready to go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub pins: PinChange,
    /// A draft, or a backup a human approved.
    pub kind: WriteKind,
    /// What no read can check about the target
    /// ([`Session::target_limits`](crate::Session::target_limits)). The journal intent keeps
    /// them too, so a recovered success lists the same.
    pub limits: Vec<Unverifiable>,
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

/// What the pin book is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinMark {
    /// Before the send: every entry, and every page of the target, holds pins of unknown state.
    Pending,
    /// The write landed and its pins went with it.
    Known,
    /// The write landed, but whether its pins did is unknown (G13).
    Unknown,
}

/// Which journal line to write. The runner fills in the details it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The first line. The journal of this apply must not exist yet.
    Intent,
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
    /// Check the look again, then send the payload once, on its own connection.
    /// → [`Event::Sent`], or [`Event::Withheld`] when the check fails
    Send,
    /// Wait, then reconnect and identify. → [`Event::Reopened`]
    Reopen {
        after: Duration,
    },
    /// Wait, then read and judge against the target. → [`Event::ReadBack`]
    ReadBack {
        after: Duration,
    },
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
    /// The send did not go out: the check right before it failed. Nothing left the host.
    Withheld(AbortReason),
    Reopened(Identity),
    ReadBack(Seen),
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
    /// The phone changed since the plan's read, and `force` is off. A Restore: the phone changed
    /// since the human saw it.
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
    /// The phone's read is view-only (G3): a shape or a top-level key tidy does not model. A
    /// Restore does not write over it.
    ViewOnly(ReadOnly),
    Storage(Storage),
    /// The send's connection never opened.
    NotSent,
    /// The [`ApplyConfig`] is outside its bounds ([`ApplyConfig::check`]), or the reply wait
    /// is past its cap. Checked before the lock.
    Config(ConfigError),
    /// A Restore whose offer is not open any more: a human decided it (a Restore of it landed,
    /// or they kept the phone as it is), or the journal it names does not hold it.
    OfferClosed,
}

/// Why a write that may have reached the phone did not end verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailKind {
    /// Another phone answered after the send (P23, P28). Nothing more is sent, and the
    /// journal stays open: the write may be on the first phone, and recovery reads it there.
    DeviceChanged,
    /// Every readback was within a tolerance that proves nothing (G9).
    Inconclusive(Unproven),
    /// A pin-only change whose outcome is unknown: the read cannot tell (G13).
    PinsUnknown,
    /// A human must look. Nothing more is sent without a new approval.
    RecoveryRequired(Recovery),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// The phone holds neither the state before nor the target. It may be the write with a
    /// SpringBoard side effect, or an edit someone made while the write ran: tidy cannot tell,
    /// so it does not roll back (G10). The app shows the difference and offers a Restore.
    Changed,
    /// The phone could not be read after the send. The journal stays open: recovery reads the
    /// phone later.
    Unreadable,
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
    /// Every readback of a complete settle window was the state before. The write did not land.
    NotApplied,
    /// A Restore a human approved landed: the readback matched the backup. As with
    /// [`Outcome::Verified`], `tolerated` and `unverified` are for the user to see.
    Restored {
        tolerated: Vec<Tolerance>,
        unverified: Vec<Unverifiable>,
        pins: PinStatus,
    },
    Failed(FailKind),
    /// Nothing was sent.
    Aborted(AbortReason),
}

/// The write that went out, as far as the readback needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    pub pins: PinChange,
    pub send: Sent,
    pub kind: WriteKind,
    pub limits: Vec<Unverifiable>,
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
    /// `seen` holds every readback so far, oldest first. The next readback is number
    /// `seen.len() + 1`; the window is judged once it holds `readbacks` reads.
    ReadingBack {
        w: Write,
        seen: Vec<Seen>,
    },
    /// A verified write tells the pin book what it sent.
    SettlingPins(Outcome),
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
    let settle = cfg.settle_policy();
    let tries_max = settle.readbacks.get();
    match (state, event) {
        (S::Approved, E::Start) => match cfg.check() {
            Ok(()) => (S::Locking, Effect::TakeLock),
            Err(e) => done(Outcome::Aborted(AbortReason::Config(e))),
        },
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
            // A Restore writes only over the phone the human saw: `force` never applies to it.
            let restore = look
                .plan
                .as_ref()
                .is_ok_and(|p| p.kind == WriteKind::Restore);
            let force = cfg.force && !restore;
            if look.already {
                release(Outcome::AlreadyApplied)
            } else if look.drift && !force {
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
        // A journal line that did not sync may still be on disk: recovery reads the phone. An
        // intent the store refused (a journal of this id exists) is never sent.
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
        // G11: nothing left the host. Only a new approval, with its own look, sends again.
        (S::Sending(_), E::Sent(Sent::NotSent)) => close(Outcome::Aborted(AbortReason::NotSent)),
        // The phone answered, or the content changed, while the write prepared: nothing went out.
        (S::Sending(_), E::Withheld(r)) => close(Outcome::Aborted(r)),
        (S::Sending(p), E::Sent(send)) => (
            S::Reopening {
                w: Write {
                    pins: p.pins,
                    send,
                    kind: p.kind,
                    limits: p.limits,
                },
                tries: 1,
            },
            Effect::Reopen {
                after: Duration::ZERO,
            },
        ),
        (S::Reopening { w, .. }, E::Reopened(Identity::Same)) => (
            S::ReadingBack {
                w,
                seen: Vec::new(),
            },
            Effect::ReadBack {
                after: cfg.first_delay,
            },
        ),
        // The write may be on the first phone: its intent stays open, as after a crash.
        (S::Reopening { .. }, E::Reopened(Identity::Other)) => {
            release(Outcome::Failed(FailKind::DeviceChanged))
        }
        (S::Reopening { w, tries }, E::Reopened(Identity::Failed(_))) if tries < tries_max => (
            S::Reopening {
                w,
                tries: tries + 1,
            },
            Effect::Reopen {
                after: settle.interval,
            },
        ),
        (S::Reopening { .. }, E::Reopened(Identity::Failed(_))) => left_open(),
        // The whole window, also after a match: a write can show late, and a phone can change
        // again after it showed.
        (S::ReadingBack { w, mut seen }, E::ReadBack(read)) => {
            seen.push(read);
            if seen.len() < usize::from(tries_max) {
                (
                    S::ReadingBack { w, seen },
                    Effect::ReadBack {
                        after: settle.interval,
                    },
                )
            } else {
                settled(&w, &seen, tries_max)
            }
        }
        (S::SettlingPins(o), E::PinsSaved(Ok(()))) => close(o),
        // The pin book still says pending: unknown, which only costs a write next time.
        (S::SettlingPins(o), E::PinsSaved(Err(_))) => close(pins_unknown(o)),
        (S::Closing(o), E::Journaled(_)) => release(o),
        (S::Releasing(o), E::Released) | (S::Done(o), _) => (S::Done(o.clone()), Effect::Done(o)),
        // The runner never feeds anything else. Fail safe: no send, and no journal line, so a
        // journaled intent stays pending and recovery reads the phone.
        (_, _) => release(Outcome::Failed(FailKind::RecoveryRequired(
            Recovery::Changed,
        ))),
    }
}

/// The settle window is complete: `seen` is every readback of it. [`judge`] decides, as in
/// recovery. Live, the send's result decides the pins of a success instead of `pins_only`.
fn settled(w: &Write, seen: &[Seen], len: u8) -> (ApplyState, Effect) {
    // G13: the readback of a pin-only change proves nothing about pins; only a clean send does.
    let known = w.pins != PinChange::Only || w.send == Sent::Flushed;
    let pins = match w.pins {
        PinChange::None => PinStatus::Unchanged,
        _ if known => PinStatus::Sent,
        _ => PinStatus::Unknown,
    };
    let window = SettleWindow {
        kind: w.kind,
        len,
        pins_only: false,
        pins,
        limits: &w.limits,
    };
    match judge(&window, seen) {
        // The write landed: the pin book hears what it sent, then the journal closes.
        (o @ (Outcome::Verified { .. } | Outcome::Restored { .. }), _) => {
            let mark = if known {
                PinMark::Known
            } else {
                PinMark::Unknown
            };
            (ApplyState::SettlingPins(o), Effect::MarkPins(mark))
        }
        (o, true) => close(o),
        // A read failed: the window is no complete evidence. Recovery reads again.
        (o, false) => release(o),
    }
}

/// The pin book could not take what a verified write sent: its pins are unknown.
fn pins_unknown(o: Outcome) -> Outcome {
    let unknown = |pins| {
        if pins == PinStatus::Unchanged {
            pins
        } else {
            PinStatus::Unknown
        }
    };
    match o {
        Outcome::Verified {
            tolerated,
            unverified,
            pins,
        } => Outcome::Verified {
            tolerated,
            unverified,
            pins: unknown(pins),
        },
        Outcome::Restored {
            tolerated,
            unverified,
            pins,
        } => Outcome::Restored {
            tolerated,
            unverified,
            pins: unknown(pins),
        },
        other => other,
    }
}

/// The phone could not be read after the send. No end line: the journal stays pending, new
/// writes stay blocked, and recovery reads the phone later.
fn left_open() -> (ApplyState, Effect) {
    release(Outcome::Failed(FailKind::RecoveryRequired(
        Recovery::Unreadable,
    )))
}

/// End without a journal end line: release the lock.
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
