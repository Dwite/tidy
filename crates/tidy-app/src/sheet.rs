//! The approval sheet's state: review, work in flight, and the outcome in words a person reads.
//!
//! No rollback happens here or in the runner (user decision 2026-12-01). A write that leaves the
//! phone in neither state ends [`Verdict::NeedsAttention`]. The Restore offer lives in the
//! journals until the person decides: a click on Restore or on Keep, never tidy on its own. The
//! sheet offers Restore only over the phone state its differences show ([`Finish::shows`]).

use tidy_core::{AbortReason, ContentDigest, FailKind, Outcome, Recovery, Unverifiable, Warning};
use tidy_engine::Report;

use crate::engine::Stage;

/// What the sheet shows.
#[allow(clippy::large_enum_variant)] // one value lives in the app state, never in a collection
pub enum Sheet {
    Closed,
    /// The change list with what validation found, Apply and Cancel.
    Review(Review),
    /// An apply or a Restore is running.
    Working(Work),
    /// It ended.
    Done(Finish),
}

/// What the check of the draft found when the sheet opened (O§4, O§9): the person sees the
/// warnings before Apply, not after the write.
#[derive(Clone, Default)]
pub struct Review {
    /// Things the write may change on its own. They do not block.
    pub warnings: Vec<String>,
    /// Reasons the phone would refuse the layout. Apply stays off while there is one.
    pub problems: Vec<String>,
}

/// What the engine is doing for the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Apply,
    /// A Restore the person approved.
    Restore,
    /// Check Phone: reads only.
    Check,
}

/// Progress of the apply, Restore or check in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Work {
    pub job: Job,
    pub stage: Stage,
}

/// The shape of an outcome, for the colour and glyph of the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The phone shows the new layout.
    Verified,
    /// Nothing to send: the phone already held the layout.
    AlreadyApplied,
    /// The phone kept its old layout.
    NotApplied,
    /// The write closed, but a later read shows the phone holds something else now.
    MovedOn,
    /// The phone shows neither layout. A person decides.
    NeedsAttention,
    /// The write may have landed and tidy could not tell.
    Unconfirmed,
    /// A Restore landed.
    Restored,
    /// Nothing was sent.
    Stopped,
}

/// An ended apply or Restore.
#[derive(Clone)]
pub struct Finish {
    pub verdict: Verdict,
    pub title: String,
    pub detail: String,
    /// Things to know: what the read cannot check, what the phone may change by itself.
    pub notes: Vec<String>,
    /// For `NeedsAttention`: what would make the phone match the layout the person approved, one
    /// line per change.
    pub differences: Vec<String>,
    /// Edits the draft could not keep when the editor took the phone's state after the write.
    pub lost: Vec<String>,
    /// When the backup taken before the write was saved, as a person reads a time.
    pub backup: Option<String>,
    /// For `NeedsAttention`: the content of the phone state the differences show, when it is the
    /// Restore offer's `seen`. Restore runs only from a sheet that has it, over exactly that
    /// state. `None`: the sheet shows no state a Restore may send over.
    pub shows: Option<ContentDigest>,
}

/// A validation warning in words.
#[must_use]
pub fn warning_text(w: &Warning) -> String {
    match w {
        Warning::GapsMayClose { pages } => format!(
            "Empty spots on {} page{} may close up.",
            pages.len(),
            plural(pages.len())
        ),
        Warning::HiddenPagesShown => "Pages hidden on the phone will show again.".to_owned(),
        Warning::StackSelectionMayReset { stacks } => format!(
            "{} widget stack{} may forget which widget shows.",
            stacks.len(),
            plural(stacks.len())
        ),
        Warning::PinsUnverifiable => "Pinned spots cannot be checked after the write.".to_owned(),
        Warning::GridFromDefaults => {
            "The grid size is a default, not read from the phone.".to_owned()
        }
        _ => "tidy noted something about this write that it cannot show here.".to_owned(),
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn unverified_text(u: Unverifiable) -> &'static str {
    match u {
        Unverifiable::Pins => "Pinned spots cannot be read back, so they are not checked.",
        Unverifiable::HiddenPages => "Hidden pages read as normal pages, so they are not checked.",
        Unverifiable::StackSelection => "Which widget a stack shows cannot be read back.",
    }
}

fn abort_text(reason: &AbortReason) -> (&'static str, &'static str) {
    match reason {
        AbortReason::LockBusy => (
            "Another apply is running",
            "Wait for it to finish, then try again.",
        ),
        AbortReason::OtherDevice => (
            "A different iPhone answered",
            "tidy sends nothing to a phone it did not plan for.",
        ),
        AbortReason::Unresolved => (
            "An earlier write is not closed",
            "Nothing was sent. Click Check Phone: tidy reads the phone to close the earlier write, then you can apply.",
        ),
        AbortReason::PinLedger => (
            "The pin record is damaged",
            "Writes stay off until it is repaired.",
        ),
        AbortReason::Drift => (
            "The Home Screen changed on the phone",
            "Something moved since tidy read it. Read it again, then redo your edits.",
        ),
        AbortReason::PlanChanged => (
            "The plan changed",
            "The layout is no longer the one you approved.",
        ),
        AbortReason::Rejected(_) => (
            "The phone would not take this layout",
            "tidy checked it before sending and found a problem, so nothing was sent.",
        ),
        AbortReason::NotSent => (
            "The phone did not connect",
            "Nothing left the Mac. Check the cable and try again.",
        ),
        _ => (
            "Nothing was sent",
            "tidy stopped before it changed anything on the phone.",
        ),
    }
}

fn finish(verdict: Verdict, title: &str, detail: &str) -> Finish {
    Finish {
        verdict,
        title: title.to_owned(),
        detail: detail.to_owned(),
        notes: Vec::new(),
        differences: Vec::new(),
        lost: Vec::new(),
        backup: None,
        shows: None,
    }
}

/// The sheet's words for an ended write. The warnings of the write are not repeated: the review
/// showed them before Apply. The caller fills in the differences and the lost edits.
#[must_use]
pub fn finish_from(report: &Report, backup_at: Option<String>) -> Finish {
    let mut out = finish_for(&report.outcome);
    out.backup = backup_at.filter(|_| report.backup.is_some());
    out
}

/// Whether tidy must read the phone before it plans another write: a write may have landed
/// unseen, or an earlier one is still open. A write that left the phone changed and holds no
/// Restore offer yet (`offered: false`) is one: its journal stays pending (a read of its window
/// failed, or the store did), so only Check Phone can close it and make the offer.
#[must_use]
pub fn needs_check(outcome: &Outcome, offered: bool) -> bool {
    match outcome {
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed)) => !offered,
        Outcome::Failed(
            FailKind::RecoveryRequired(_)
            | FailKind::DeviceChanged
            | FailKind::Inconclusive(_)
            | FailKind::PinsUnknown,
        )
        | Outcome::Aborted(AbortReason::Unresolved) => true,
        _ => false,
    }
}

/// The sheet of a Restore offer whose `seen` state the editor does not hold: the phone changed
/// since the offer was made, and a Restore would refuse it. tidy never takes a later read as the
/// offer's state.
#[must_use]
pub fn finish_moved_offer() -> Finish {
    finish(
        Verdict::NeedsAttention,
        "The phone changed since tidy offered a Restore",
        "tidy restores the backup only over the Home Screen it showed you, and the phone now shows something else. Check Phone reads it again. Keep closes the offer.",
    )
}

/// The sheet's words for `outcome`.
#[must_use]
pub fn finish_for(outcome: &Outcome) -> Finish {
    match outcome {
        Outcome::Verified {
            tolerated,
            unverified,
            ..
        } => {
            let mut f = finish(
                Verdict::Verified,
                "Applied and verified",
                "The phone shows your new Home Screen. tidy read it back and it matches.",
            );
            f.notes
                .extend(unverified.iter().map(|u| unverified_text(*u).to_owned()));
            if !tolerated.is_empty() {
                f.notes.push(format!(
                    "The phone adjusted {} thing{} on its own. tidy allowed it.",
                    tolerated.len(),
                    plural(tolerated.len())
                ));
            }
            f
        }
        Outcome::Restored {
            tolerated,
            unverified,
            ..
        } => {
            let mut f = finish(
                Verdict::Restored,
                "Backup restored",
                "The phone shows the Home Screen it had before the write.",
            );
            f.notes
                .extend(unverified.iter().map(|u| unverified_text(*u).to_owned()));
            if !tolerated.is_empty() {
                f.notes
                    .push("The phone adjusted a few things on its own.".to_owned());
            }
            f
        }
        Outcome::AlreadyApplied => finish(
            Verdict::AlreadyApplied,
            "Nothing to apply",
            "The phone already shows this Home Screen. Nothing was sent.",
        ),
        Outcome::NotApplied => finish(
            Verdict::NotApplied,
            "Not applied",
            "The phone kept its old Home Screen. Nothing changed. Your edits are still here.",
        ),
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed)) => finish(
            Verdict::NeedsAttention,
            "The phone needs your attention",
            "The phone shows neither the old Home Screen nor your new one. tidy does not undo it by itself. The backup from before the write is saved.",
        ),
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)) => finish(
            Verdict::Unconfirmed,
            "tidy could not read the phone",
            "The write was sent, then the phone stopped answering. Reconnect it, then click Check Phone. tidy writes nothing else until it has read the phone.",
        ),
        Outcome::Failed(FailKind::DeviceChanged) => finish(
            Verdict::Unconfirmed,
            "A different iPhone answered",
            "The write may be on the first phone. Reconnect that phone, then click Check Phone. tidy writes nothing else until it has read it.",
        ),
        Outcome::Failed(FailKind::Inconclusive(_) | FailKind::PinsUnknown) => finish(
            Verdict::Unconfirmed,
            "tidy could not confirm the write",
            "What the phone shows cannot prove your layout landed. Look at the phone, then click Check Phone to read it again.",
        ),
        Outcome::Aborted(reason) => {
            let (title, detail) = abort_text(reason);
            finish(Verdict::Stopped, title, detail)
        }
    }
}

/// The sheet's words after Check Phone. `outcome` is how the open write ended, if one was open;
/// `current` is whether the check's own read, the latest, still shows the content that outcome
/// stands for; `open` is whether a write stays open because the phone did not answer. An
/// outcome a later read contradicts is history: the sheet never shows it as the phone's state.
#[must_use]
pub fn finish_checked(outcome: Option<&Outcome>, current: bool, open: bool) -> Finish {
    if open {
        return finish(
            Verdict::Unconfirmed,
            "tidy still could not read the phone",
            "The earlier write stays open. Reconnect the phone, then click Check Phone again. tidy writes nothing until it has read it.",
        );
    }
    if !current
        && matches!(
            outcome,
            Some(Outcome::Verified { .. } | Outcome::Restored { .. } | Outcome::NotApplied)
        )
    {
        return finish(
            Verdict::MovedOn,
            "The Home Screen changed after the write",
            "The earlier write is closed, but the phone shows a different Home Screen now. The editor shows what the phone holds now.",
        );
    }
    match outcome {
        Some(o @ Outcome::Verified { .. }) => Finish {
            notes: finish_for(o).notes,
            ..finish(
                Verdict::Verified,
                "The write landed",
                "tidy read the phone: it shows the Home Screen you approved.",
            )
        },
        Some(Outcome::NotApplied) => finish(
            Verdict::NotApplied,
            "The write did not land",
            "tidy read the phone: it kept its old Home Screen. Your edits are still here.",
        ),
        Some(o) => finish_for(o),
        None => finish(
            Verdict::AlreadyApplied,
            "Phone checked",
            "No write was left open. The editor shows what the phone holds now.",
        ),
    }
}
