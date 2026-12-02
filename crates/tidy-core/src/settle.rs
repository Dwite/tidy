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
/// [`Self::MAX_READBACKS`] reads, at most [`Self::MAX_INTERVAL`] apart. A window also has a
/// floor: at least [`Self::MIN_READBACKS`] reads over at least [`Self::MIN_WINDOW`]. A journal
/// whose policy is outside these bounds is corrupt, and an [`ApplyConfig`](crate::ApplyConfig)
/// outside them sends nothing.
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
    /// [`Self::MAX_INTERVAL`], a recovery window waits 20 minutes at most, plus the device
    /// deadlines.
    pub const MAX_READBACKS: u8 = 20;
    /// The fewest reads of a window. One read cannot tell a write SpringBoard shows late (P24)
    /// from a write that did not land: `NotApplied` needs the state before on a later read too,
    /// and `Verified` a read after the first.
    pub const MIN_READBACKS: u8 = 2;
    /// The shortest time a window spans: from the send to its last read live, and from the
    /// start of the window to its last read in recovery. Two P24 intervals of 3 s: a write that
    /// shows one P24 interval late still shows on a read of the window. P24 is the only timing
    /// evidence tidy has (6 reads 3 s apart); no phone has measured it yet.
    pub const MIN_WINDOW: Duration = Duration::from_secs(6);

    /// The policy is within the caps and the floor: [`Self::MIN_READBACKS`] to
    /// [`Self::MAX_READBACKS`] reads, at most [`Self::MAX_INTERVAL`] apart, and a recovery
    /// window (a wait of `interval` before each read) of at least [`Self::MIN_WINDOW`].
    pub fn within_bounds(&self) -> bool {
        let n = self.readbacks.get();
        (Self::MIN_READBACKS..=Self::MAX_READBACKS).contains(&n)
            && self.interval <= Self::MAX_INTERVAL
            && self.interval * u32::from(n) >= Self::MIN_WINDOW
    }

    /// The longest time one recovery holds the write lock: one window at the caps, with every
    /// device call at [`ApplyConfig::MAX_DEADLINE`](crate::ApplyConfig::MAX_DEADLINE), so the
    /// longest journal always fits. 20 reads 60 s apart, and 42 calls of 30 s: 41 minutes, a
    /// bound for a phone that stalls on every call. With the defaults (6 reads 3 s apart, 15 s
    /// per call) one window holds the lock for 18 s when the phone answers, and 228 s at most.
    ///
    /// This is a device-time budget: recovery adds up [`Self::hold`], the waits and device
    /// deadlines of each journal, before it reads that journal. Time the host spends elsewhere
    /// (store I/O, a slow disk, a busy machine) is not in that sum, so recovery also checks the
    /// time that really passed (a monotonic clock) against this bound before each journal.
    pub const MAX_HOLD: Duration = Duration::from_mins(41);

    /// The longest time one recovery window of this policy holds the write lock when each
    /// device call may take `deadline`: an identity check before and after, and for each read
    /// the wait, the metrics and the icon state. Saturates instead of overflowing.
    pub fn hold(&self, deadline: Duration) -> Duration {
        let n = u32::from(self.readbacks.get());
        self.interval
            .saturating_mul(n)
            .saturating_add(deadline.saturating_mul(2 * n + 2))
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
