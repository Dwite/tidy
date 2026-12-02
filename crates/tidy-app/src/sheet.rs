//! The approval sheet's state: review, work in flight, and the outcome in words a person reads.
//!
//! No rollback happens here or in the runner (user decision 2026-12-01). A write that leaves the
//! phone in neither state ends [`Verdict::NeedsAttention`]. The Restore offer lives in the
//! journals until the person decides: a click on Restore or on Keep, never tidy on its own. The
//! sheet offers Restore only over the phone state its differences show ([`Finish::shows`]).
//!
//! A result names two facts apart ([`Finish::result`], [`Finish::latest`]): what the write did,
//! as its journal closed it, and whether the editor's latest read still shows that state. The
//! sheet never calls a write landed or restored when a later read shows another state.

use tidy_core::{AbortReason, FailKind, Outcome, PhoneRead, Recovery, Seen, Unverifiable, Warning};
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
    /// For `NeedsAttention` with no line in `differences`: why there is none.
    pub differences_note: Option<String>,
    /// What the write or the Restore did, as its journal closed it. `None` for an outcome that
    /// names no phone state.
    pub result: Option<String>,
    /// Whether the editor's latest read still shows the state of `result`.
    pub latest: Option<String>,
    /// Edits the draft could not keep when the editor took the phone's state after the write.
    pub lost: Vec<String>,
    /// When the backup taken before the write was saved, as a person reads a time.
    pub backup: Option<String>,
    /// For `NeedsAttention`: the phone state the differences show (content and grid), when it
    /// is the Restore offer's `seen`. Restore runs only from a sheet that has it, over exactly
    /// that state. `None`: the sheet shows no state a Restore may send over.
    pub shows: Option<PhoneRead>,
}

/// What the editor's latest read says of a result's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Latest {
    /// The latest read shows the state the result stands for, grid included.
    Holds,
    /// The latest read shows another state.
    Differs,
    /// The read after the result failed: what the phone shows now is not known.
    Unread,
}

impl Latest {
    /// `read`, the editor's latest read (`None`: it failed), against `stands_for`, the state a
    /// result stands for (`None`: the result names none).
    #[must_use]
    pub fn of(read: Option<PhoneRead>, stands_for: Option<PhoneRead>) -> Self {
        match (read, stands_for) {
            (None, _) => Self::Unread,
            (Some(r), Some(s)) if r == s => Self::Holds,
            _ => Self::Differs,
        }
    }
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
        differences_note: None,
        result: None,
        latest: None,
        lost: Vec::new(),
        backup: None,
        shows: None,
    }
}

/// The sheet's words for an ended write. The warnings of the write are not repeated: the review
/// showed them before Apply. The caller fills in the differences and the lost edits.
///
/// `latest` says whether the editor's latest read shows the state the report stands for
/// ([`Report::last_read`]); `job` is the kind of write. A window that ended `Changed` lists what
/// each of its reads showed.
#[must_use]
pub fn finish_from(report: &Report, backup_at: Option<String>, latest: Latest, job: Job) -> Finish {
    let mut out = with_latest(finish_for(&report.outcome), &report.outcome, latest, job);
    out.backup = backup_at.filter(|_| report.backup.is_some());
    if matches!(
        report.outcome,
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
    ) && let Some(history) = read_history(report.reads(), job)
    {
        out.notes.insert(0, history);
    }
    out
}

/// The reads of a settle window in words: `read 1 showed …; read 2 showed …`.
fn read_history(reads: &[Seen], job: Job) -> Option<String> {
    if reads.is_empty() {
        return None;
    }
    let target = if job == Job::Restore {
        "the backup"
    } else {
        "your new layout"
    };
    let parts: Vec<String> = reads
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let what = match r {
                Seen::Match { .. } => target,
                Seen::Unchanged => "the Home Screen from before the write",
                Seen::Mismatch => "a Home Screen that is neither",
                Seen::Inconclusive(_) => "a Home Screen tidy could not judge",
                Seen::Unreadable => "no answer",
            };
            format!("read {} showed {what}", i + 1)
        })
        .collect();
    let agree = reads
        .windows(2)
        .all(|w| std::mem::discriminant(&w[0]) == std::mem::discriminant(&w[1]));
    Some(format!(
        "What tidy read after the send: {}.{}",
        parts.join("; "),
        if agree {
            ""
        } else {
            " The reads did not agree, so tidy cannot call it done."
        }
    ))
}

/// The two facts of a result: what the write did (from its journal), and whether the latest
/// read still shows it. A result whose state a later read contradicts, or that no read
/// confirms, is history: the title and the colour say what the phone shows now.
#[must_use]
pub fn with_latest(mut f: Finish, outcome: &Outcome, latest: Latest, job: Job) -> Finish {
    let (word, result) = match (outcome, job) {
        (Outcome::Verified { .. }, _) => (
            "Write",
            "Verified. The reads after the send showed your new layout.",
        ),
        (Outcome::Restored { .. }, _) => (
            "Restore",
            "Verified. The reads after the send showed the backup.",
        ),
        (Outcome::NotApplied, Job::Restore) => (
            "Restore",
            "Not applied. The reads after the send showed the Home Screen from before it.",
        ),
        (Outcome::NotApplied, _) => (
            "Write",
            "Not applied. The reads after the send showed the Home Screen from before it.",
        ),
        _ => return f,
    };
    f.result = Some(format!("{word} result: {result}"));
    f.latest = Some(
        match latest {
            Latest::Holds => "Phone now: the latest read still shows it.",
            Latest::Differs => "Phone now: the latest read shows a different Home Screen.",
            Latest::Unread => "Phone now: unconfirmed. tidy could not read the phone after that.",
        }
        .to_owned(),
    );
    let after = if word == "Restore" {
        "the restore"
    } else {
        "the write"
    };
    match latest {
        Latest::Holds => {}
        Latest::Differs => {
            f.verdict = Verdict::MovedOn;
            f.title = format!("The Home Screen changed after {after}");
            "The phone shows a different Home Screen now. The editor shows what the phone holds now."
                .clone_into(&mut f.detail);
        }
        Latest::Unread => {
            f.verdict = Verdict::Unconfirmed;
            "tidy could not read the phone again".clone_into(&mut f.title);
            f.detail = format!(
                "The journal of {after} is closed, but what the phone shows now is not confirmed. Click Check Phone to read it."
            );
        }
    }
    f
}

/// Whether tidy must read the phone before it plans another write: a write may have landed
/// unseen, or an earlier one is still open. A write whose own journal stays open
/// (`journal_open`: a read of its window failed, or the store did) is one, whatever its outcome
/// and whatever offer the report shows: only Check Phone can close that journal.
#[must_use]
pub fn needs_check(outcome: &Outcome, journal_open: bool) -> bool {
    journal_open
        || matches!(
            outcome,
            Outcome::Failed(
                FailKind::RecoveryRequired(Recovery::Unreadable)
                    | FailKind::DeviceChanged
                    | FailKind::Inconclusive(_)
                    | FailKind::PinsUnknown,
            ) | Outcome::Aborted(AbortReason::Unresolved)
        )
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
            "tidy's reads after the write did not all show your new Home Screen, nor all the old one. tidy does not undo anything by itself. The backup from before the write is saved.",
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
/// `latest` is whether the check's own read, the latest, still shows the state that outcome
/// stands for (content and grid); `open` is whether a write stays open because the phone did
/// not answer. An outcome a later read contradicts is history: the sheet never shows it as the
/// phone's state. A check whose own read failed says the phone's state is unconfirmed.
#[must_use]
pub fn finish_checked(outcome: Option<&Outcome>, latest: Latest, open: bool) -> Finish {
    if open {
        return finish(
            Verdict::Unconfirmed,
            "tidy still could not read the phone",
            "The earlier write stays open. Reconnect the phone, then click Check Phone again. tidy writes nothing until it has read it.",
        );
    }
    let job = Job::Check;
    match outcome {
        Some(o @ Outcome::Verified { .. }) => with_latest(
            Finish {
                notes: finish_for(o).notes,
                ..finish(
                    Verdict::Verified,
                    "The write landed",
                    "tidy read the phone: it shows the Home Screen you approved.",
                )
            },
            o,
            latest,
            job,
        ),
        Some(o @ Outcome::NotApplied) => with_latest(
            finish(
                Verdict::NotApplied,
                "The write did not land",
                "tidy read the phone: it kept its old Home Screen. Your edits are still here.",
            ),
            o,
            latest,
            job,
        ),
        Some(o) => with_latest(finish_for(o), o, latest, job),
        None if latest == Latest::Unread => finish(
            Verdict::Unconfirmed,
            "tidy could not read the phone",
            "No write was left open, but the read after the check failed: the editor shows the last read it has. Click Check Phone to read it again.",
        ),
        None => finish(
            Verdict::AlreadyApplied,
            "Phone checked",
            "No write was left open. The editor shows what the phone holds now.",
        ),
    }
}
