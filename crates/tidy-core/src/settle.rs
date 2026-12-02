//! The settle window (O§7, G9-G11): what the reads after a write prove. One rule, [`judge`],
//! for both places that decide it: the live readback in [`step`](crate::step) and crash
//! recovery in [`reconcile`](crate::reconcile).
//!
//! The two places differ only in how a read becomes a [`Seen`]:
//!
//! - live, the runner judges each read with the editing session, which holds the draft: a read
//!   within a named tolerance of the target is a [`Seen::Match`] with its tolerances, and one
//!   that the state before meets too is [`Seen::Inconclusive`] (G9). A read on another grid is a
//!   [`Seen::Mismatch`] (`Site::Grid`);
//! - in recovery the draft died with the process, so only exact content counts: a read on
//!   another grid is a [`Seen::Mismatch`], the target's content on the approved grid a
//!   [`Seen::Match`] with no tolerance, the content before an [`Seen::Unchanged`], anything else
//!   a [`Seen::Mismatch`].
//!
//! The rest is [`judge`], in this order:
//!
//! 1. A mismatch anywhere in the window (a third state, or another grid): `Changed`. It closes
//!    the journal only when the window is complete and every read of it succeeded.
//! 2. A window that is short, or holds a failed read: `Unreadable`, and the journal stays open.
//!    Recovery reads again later.
//! 3. From here the window is complete, every read succeeded, every read is the state before,
//!    the target, or within a tolerance; the journal closes.
//! 4. A tolerance the state before meets too: `Inconclusive` (G9). Never verified.
//! 5. A pin-only change in recovery: `PinsUnknown`. A read cannot show pins (G13).
//! 6. Every read the state before: `NotApplied`.
//! 7. The state before, then only the target, at least once: `Verified` (a Restore:
//!    `Restored`), with the window's tolerances and the target's limits.
//! 8. Anything else (the target, then the state before again): `Changed`.

use std::num::NonZeroU8;
use std::time::Duration;

use crate::apply::{FailKind, Outcome, PinStatus, Recovery, Seen};
use crate::compare::{Tolerance, Unverifiable};
use crate::journal::WriteKind;

/// The read count and spacing saved in the journal before the send.
///
/// Recovery holds the phone's write lock for the whole window, so a window has caps: at most
/// [`Self::MAX_READBACKS`] reads, at most [`Self::MAX_INTERVAL`] apart. A journal whose policy
/// is past a cap is corrupt, and an [`ApplyConfig`](crate::ApplyConfig) past one sends nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettlePolicy {
    /// The number of reads in a complete window.
    pub readbacks: NonZeroU8,
    /// The wait between reads of the window.
    pub interval: Duration,
}

impl SettlePolicy {
    /// The longest wait between two reads of a window: 20 times the default of 3 s (P24).
    /// SpringBoard settles a write in seconds, so a longer wait adds no evidence. It only keeps
    /// the write lock longer.
    pub const MAX_INTERVAL: Duration = Duration::from_secs(60);
    /// The most reads of a window: more than three times the default of 6 (P24). With
    /// [`Self::MAX_INTERVAL`], a recovery window holds the lock for 20 minutes at most, plus
    /// the device deadlines.
    pub const MAX_READBACKS: u8 = 20;

    /// The policy is within [`Self::MAX_READBACKS`] and [`Self::MAX_INTERVAL`].
    pub fn within_caps(&self) -> bool {
        self.readbacks.get() <= Self::MAX_READBACKS && self.interval <= Self::MAX_INTERVAL
    }
}

/// What [`judge`] knows of the write besides the reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettleWindow<'a> {
    pub kind: WriteKind,
    /// Reads a complete window holds: the configured readbacks, at least 1.
    pub len: u8,
    /// Recovery of a pin-only change (G13): before and target read the same, and nothing says
    /// whether the send went out. Live, the send's result decides the pins instead, so it is
    /// `false` there.
    pub pins_only: bool,
    /// The pins a `Verified` or `Restored` carries.
    pub pins: PinStatus,
    /// What no read can check about the target (spec §8.4). A success lists them.
    pub limits: &'a [Unverifiable],
}

/// The outcome of a settle window, and whether it closes the journal. `false` leaves the
/// intent pending: new writes to the phone stay blocked until recovery reads it again.
pub fn judge(w: &SettleWindow<'_>, reads: &[Seen]) -> (Outcome, bool) {
    let complete = reads.len() >= usize::from(w.len.max(1));
    let all_read = !reads.contains(&Seen::Unreadable);
    if reads.contains(&Seen::Mismatch) {
        let changed = Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed));
        return (changed, complete && all_read);
    }
    if !complete || !all_read {
        let open = Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable));
        return (open, false);
    }
    let inconclusive = reads.iter().rev().find_map(|s| match s {
        Seen::Inconclusive(why) => Some(*why),
        _ => None,
    });
    let outcome = if let Some(why) = inconclusive {
        Outcome::Failed(FailKind::Inconclusive(why))
    } else if w.pins_only {
        Outcome::Failed(FailKind::PinsUnknown)
    } else if reads.iter().all(|s| *s == Seen::Unchanged) {
        Outcome::NotApplied
    } else if let Some(tolerated) = landed(reads) {
        let (unverified, pins) = (w.limits.to_vec(), w.pins);
        match w.kind {
            WriteKind::Apply => Outcome::Verified {
                tolerated,
                unverified,
                pins,
            },
            WriteKind::Restore => Outcome::Restored {
                tolerated,
                unverified,
                pins,
            },
        }
    } else {
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
    };
    (outcome, true)
}

/// The tolerances of a window that is the state before, then only the target, at least once.
/// `None` for any other window.
fn landed(reads: &[Seen]) -> Option<Vec<Tolerance>> {
    let first = reads.iter().position(|s| *s != Seen::Unchanged)?;
    let mut out: Vec<Tolerance> = Vec::new();
    for s in &reads[first..] {
        let Seen::Match { tolerated } = s else {
            return None;
        };
        for t in tolerated {
            if !out.contains(t) {
                out.push(t.clone());
            }
        }
    }
    Some(out)
}
