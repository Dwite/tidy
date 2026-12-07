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
//!
//! A send writes parts of the Home Screen that no read shows ([`Written::unread`]): where icons
//! sit on a page, hidden pages, a stack's widget, icon dates. Every sheet that leads to a send
//! (the review before Apply, a Restore offer) names them next to the button that sends
//! ([`also_text`]), and every result that claims a state names them with it
//! ([`Review::unchecked`], [`Finish::unchecked`]). A result's words claim only what its reads
//! show (icons, order, grid): a send that reads as before still wrote the rest.

use tidy_core::{
    AbortReason, DisplayId, FailKind, ItemId, Outcome, PhoneRead, Recovery, Seen, Tolerance,
    Violation, Warning, Written,
};
use tidy_engine::Report;

use crate::engine::Stage;

/// What the sheet shows.
#[allow(clippy::large_enum_variant)] // one value lives in the app state, never in a collection
pub enum Sheet {
    Closed,
    /// The change list with what validation found, Apply and Cancel.
    Review(Review),
    /// A change the assistant asked for: tidy's own change lines, Deny and Approve. Only the
    /// person's click on Approve moves it on.
    Request(RequestReview),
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
    pub problems: Vec<Problem>,
    /// What the write may change that no read can check: named before Apply.
    pub unchecked: Vec<Written>,
}

/// A request the model filed, as the sheet shows it. The lines are tidy's own, written from the
/// plan ([`tidy_engine::tools::ProposalView::changes`]), never by the model.
#[derive(Clone)]
pub struct RequestReview {
    pub request: tidy_engine::tools::RequestId,
    /// tidy's lines for what the write changes. Names in double quotes are data.
    pub changes: Vec<String>,
    /// What the write may change that no read can check: named before Approve.
    pub unchecked: Vec<Written>,
}

/// A reason the phone would refuse the layout: a sentence with the names a person knows, and
/// the raw id and rule code behind it, shown smaller. No `Debug`: both hold names and ids (G17).
#[derive(Clone, PartialEq, Eq)]
pub struct Problem {
    pub text: String,
    pub code: String,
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
    /// For a Restore offer: what Restore Backup changes, from the phone now to the backup, one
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
    /// The parts no read shows: on a Restore offer, what the Restore may change unchecked; on a
    /// result, what its reads did not check.
    pub unchecked: Vec<Written>,
    /// What the reads showed on the phone besides the state the result stands for, one line
    /// each: a web clip iOS added (P25). The comparator lets it pass; the sheet names it.
    pub extra: Vec<String>,
    /// For a write the assistant asked for: tidy's own lines for what it sent, from the plan the
    /// approval made on the fresh read ([`tidy_engine::Grant::changes`]).
    pub sent: Vec<String>,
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

/// A validation warning in words. `None` for a warning a line of [`unchecked`] already says
/// (gaps close, hidden pages show again, pins cannot be checked, a stack's widget resets): the
/// review names those next to Apply for every write.
#[must_use]
pub fn warning_text(w: &Warning) -> Option<String> {
    Some(match w {
        Warning::GapsMayClose { .. }
        | Warning::HiddenPagesShown
        | Warning::PinsUnverifiable
        | Warning::StackSelectionMayReset { .. } => return None,
        Warning::GridFromDefaults => {
            "The grid size is a default, not read from the phone.".to_owned()
        }
        _ => "tidy noted something about this write that it cannot show here.".to_owned(),
    })
}

/// A refusal in words: the sentence names the item as the person knows it (`label`), and the
/// code keeps the raw id and the rule, for someone who needs them.
#[must_use]
pub fn problem(v: &Violation, label: &dyn Fn(&ItemId) -> String) -> Problem {
    let app = |d: &tidy_core::DisplayId| label(&ItemId::Display(d.clone()));
    let text = match v {
        Violation::NotInstalled(d) => {
            format!(
                "{} is not installed on the phone, so the phone would drop it.",
                app(d)
            )
        }
        Violation::HelperPlaced(d) => {
            format!("{} is a hidden helper app and cannot go on a page.", app(d))
        }
        Violation::DuplicateId(d) => format!("{} would be on the Home Screen twice.", app(d)),
        Violation::LibraryIconMismatch(d) => format!(
            "{} is not in the form the App Library gives, so the phone would change it.",
            app(d)
        ),
        Violation::WebItemRemoved(i) => format!(
            "{} would leave the Home Screen, and a web clip cannot go to the App Library.",
            label(i)
        ),
        Violation::ItemCreated(i) => {
            format!(
                "{} is new here and is not an app from the App Library.",
                label(i)
            )
        }
        Violation::WidgetCreated(i) => {
            format!(
                "{} would be a new widget. tidy only moves widgets.",
                label(i)
            )
        }
        Violation::PinNotPinnable(i) => format!("{} cannot be pinned.", label(i)),
        Violation::OpaqueMoved(i) => format!("{} must stay where it is.", label(i)),
        Violation::OverWriteLimit(i) => format!("{} is too large to send.", label(i)),
        Violation::NotKept { item, .. } => {
            format!("The phone would not keep {} as tidy sends it.", label(item))
        }
        other => {
            let raw = other.reveal().to_string();
            let mut c = raw.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or(raw)
        }
    };
    Problem {
        text,
        code: v.reveal().to_string(),
    }
}

/// The parts of the Home Screen a send writes that no read shows: a sheet that leads to a send
/// names each, and so does a result that claims a state.
#[must_use]
pub fn unchecked() -> Vec<Written> {
    Written::unread().collect()
}

/// A part no read shows, in words: what tidy cannot check, and what a send does to it. `None`
/// for a part a read shows.
#[must_use]
pub fn unread_text(w: Written) -> Option<&'static str> {
    match w {
        Written::Items | Written::Library => None,
        Written::Cells => Some(
            "Where icons sit on a page: a read gives their order, not empty or pinned spots. A send can move icons to close gaps.",
        ),
        Written::HiddenPages => Some(
            "Hidden pages: a read shows a hidden page as a normal one, and a send shows every page again.",
        ),
        Written::StackChoice => {
            Some("Which widget a stack shows: a read does not check it, and a send can reset it.")
        }
        Written::IconDates => Some(
            "Icon dates iOS keeps for itself: a read does not compare them, and a send can round them to the second.",
        ),
    }
}

/// What a send of `job` also does to a part no read shows, action first and short: the line
/// next to the button that sends. `None` for a part a read shows, and for a job that sends
/// nothing.
#[must_use]
pub fn also_text(w: Written, job: Job) -> Option<&'static str> {
    if job == Job::Check {
        return None;
    }
    match w {
        Written::Items | Written::Library => None,
        Written::Cells if job == Job::Restore => {
            Some("move icons to the backup’s spots on each page")
        }
        Written::Cells => Some("set where icons sit on each page, which can close gaps"),
        Written::HiddenPages => Some("show any hidden pages"),
        Written::StackChoice => Some("possibly reset which widget a stack shows"),
        Written::IconDates => Some("possibly round icon dates iOS keeps"),
    }
}

/// What a result after a send cannot claim, after `what`: the parts no read shows, listed under
/// it ([`Finish::unchecked`]). The result fact says what the reads showed, once.
fn bounded(what: &str) -> String {
    format!("{what} tidy cannot read the parts listed below, so the send may have changed them.")
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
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
        unchecked: Vec::new(),
        extra: Vec::new(),
        sent: Vec::new(),
    }
}

/// The sheet's words for a request nothing was sent for: the approval was refused, or the
/// request was no longer open. `title` and `detail` are tidy's.
#[must_use]
pub fn finish_not_sent(title: &str, detail: &str) -> Finish {
    finish(Verdict::Stopped, title, detail)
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
            "Verified. The reads after the send showed your new layout’s icons, order and grid.",
        ),
        (Outcome::Restored { .. }, _) => (
            "Restore",
            "Verified. The reads after the send showed the backup’s icons, order and grid.",
        ),
        (Outcome::NotApplied, Job::Restore) => (
            "Restore",
            "Not applied. The reads after the send showed the same icons, order and grid as before it.",
        ),
        (Outcome::NotApplied, _) => (
            "Write",
            "Not applied. The reads after the send showed the same icons, order and grid as before it.",
        ),
        _ => return f,
    };
    f.result = Some(format!("{word} result: {result}"));
    f.unchecked = unchecked();
    f.latest = Some(
        match latest {
            Latest::Holds => "Phone now: the latest read still shows what the result says.",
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

/// The tolerances a result counts as the phone adjusting itself: all but the web clips it
/// added, which [`with_web_clips`] names one by one.
fn adjusted(tolerated: &[Tolerance]) -> usize {
    tolerated
        .iter()
        .filter(|t| !matches!(t, Tolerance::WebClipsAdded(_)))
        .count()
}

/// The web clips a verified write or Restore let pass because iOS may add them (P25): on the
/// phone, and in neither the target nor the state before the send.
#[must_use]
pub fn web_clips_added(outcome: &Outcome) -> Vec<DisplayId> {
    let (Outcome::Verified { tolerated, .. } | Outcome::Restored { tolerated, .. }) = outcome
    else {
        return Vec::new();
    };
    tolerated
        .iter()
        .filter_map(|t| match t {
            Tolerance::WebClipsAdded(ids) => Some(ids.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// A result whose reads also showed web clips nobody approved. `pages` holds, for each clip,
/// its page in the latest read, from 0 (`None`: not found there). The result no longer claims
/// the state it stands for: it names each clip, and the title and the detail say the phone
/// shows more, unless a later read already made the result history.
#[must_use]
pub fn with_web_clips(mut f: Finish, pages: &[Option<usize>], job: Job) -> Finish {
    if pages.is_empty() {
        return f;
    }
    let (word, target, approved) = if job == Job::Restore {
        ("Restore", "the backup", "the backup")
    } else {
        ("Write", "your new layout", "the approved layout")
    };
    let n = pages.len();
    f.extra = pages
        .iter()
        .map(|p| {
            let at = p.map_or_else(String::new, |p| format!(" on page {}", p + 1));
            format!("Also on the phone: a web clip{at} that was not in {approved}.")
        })
        .collect();
    f.result = Some(format!(
        "{word} result: Sent. The reads after the send also showed {}, which {target} does not have.",
        if n == 1 { "a web clip" } else { "web clips" }
    ));
    if matches!(f.verdict, Verdict::Verified | Verdict::Restored) {
        f.title = format!(
            "{}, and the phone shows {} extra web clip{}",
            if job == Job::Restore {
                "Backup restored"
            } else {
                "Applied"
            },
            if n == 1 {
                "an".to_owned()
            } else {
                n.to_string()
            },
            plural(n)
        );
        f.detail = format!(
            "tidy read the phone back. Besides {target}, it shows what is listed below. tidy did not put it there."
        );
    }
    f
}

/// The undo steps a re-read could not keep apart, in words: `None` when it kept each.
#[must_use]
pub fn folded_note(folded: usize) -> Option<String> {
    match folded {
        0 => None,
        1 => Some(
            "One undo step joined the step after it: tidy could not keep it apart over the phone’s latest read."
                .to_owned(),
        ),
        n => Some(format!(
            "{n} undo steps joined the steps after them: tidy could not keep them apart over the phone’s latest read."
        )),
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
        Outcome::Verified { tolerated, .. } => {
            let mut f = finish(
                Verdict::Verified,
                "Applied and verified",
                "tidy read the phone back: its icons, their order and the grid match your new layout.",
            );
            f.unchecked = unchecked();
            let n = adjusted(tolerated);
            if n > 0 {
                f.notes.push(format!(
                    "The phone adjusted {n} thing{} on its own. tidy allowed it.",
                    plural(n)
                ));
            }
            f
        }
        Outcome::Restored { tolerated, .. } => {
            let mut f = finish(
                Verdict::Restored,
                "Backup restored",
                "tidy read the phone back: its icons, their order and the grid match the backup.",
            );
            f.unchecked = unchecked();
            if adjusted(tolerated) > 0 {
                f.notes
                    .push("The phone adjusted a few things on its own.".to_owned());
            }
            f
        }
        Outcome::AlreadyApplied => Finish {
            unchecked: unchecked(),
            ..finish(
                Verdict::AlreadyApplied,
                "Nothing to apply",
                "The phone already shows these icons in this order on this grid. Nothing was sent.",
            )
        },
        Outcome::NotApplied => {
            let mut f = finish(Verdict::NotApplied, "Not applied", "");
            f.detail = bounded("Your edits are still here.");
            f.unchecked = unchecked();
            f
        }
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
                    "tidy read the phone: its icons, their order and the grid match the Home Screen you approved.",
                )
            },
            o,
            latest,
            job,
        ),
        Some(o @ Outcome::NotApplied) => with_latest(
            Finish {
                detail: bounded("Your edits are still here."),
                ..finish(Verdict::NotApplied, "The write did not land", "")
            },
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
