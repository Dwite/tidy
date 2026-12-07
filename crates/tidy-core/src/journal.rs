//! The apply journal (O§7, C§7): what one apply wrote down before its write left the host, and
//! how an apply that a crash cut short is closed again.
//!
//! One journal per apply, one record per line. Each line ends with a checksum of the line. The
//! engine publishes a journal whole, with its intent: the intent goes to a temp file, is synced,
//! and only then gets the journal's name. Later records are appended and synced. So:
//!
//! - a journal always starts with a whole, valid intent. One that does not (an empty file, an
//!   intent cut short or with a changed byte) is [`JournalError::Corrupt`], never empty: its
//!   apply may have sent;
//! - a last line after the intent with no newline is a write the crash cut short. It is left
//!   out: its step never began, because the engine only acts on a record once it is synced. The
//!   engine cuts such a tail off before it appends again ([`append_point`]), so the next line
//!   starts on a line of its own;
//! - any other line that does not check, parse, or follow the order below is
//!   [`JournalError::Corrupt`]. The apply cannot be closed from it, so writes stay blocked until a
//!   human looks.
//!
//! Order: [`Record::Intent`] first, before the write leaves the host; then [`Record::End`]. A
//! journal with an intent and no end is [`Pending`]. An end that closes offers on other journals
//! (an apply's `verified`, a Restore's `restored`) is written twice: [`Record::Ending`] fixes it
//! before those decision lines, [`Record::End`] closes the journal after them. A journal that
//! holds `ending` and no end is [`closing`]: recovery finishes it with that end, and reads no
//! phone for it. There is no rollback record: tidy never
//! rolls back on its own (user decision 2026-12-01). A Restore is an apply of its own, with its
//! own journal ([`WriteKind::Restore`]).
//!
//! An apply that ends `Changed` writes [`Record::Changed`] as its end: it names the phone state
//! the apply saw last, and holds a Restore offer for a human. The offer's whole lifecycle (when
//! it opens, which Restore may send, what closes it) is in [`crate::offer`]; this module only
//! keeps the lines in an order that lifecycle accepts ([`crate::offer::OfferState::of`]). A
//! Restore's intent names the apply whose offer it restores and that offer's key, copied from
//! that apply's journal ([`OfferSource`]).
//!
//! Recovery never trusts the journal for the phone's state, and never writes: [`reconcile`]
//! reads what the engine saw on the phone, over a settle window, and names the outcome with the
//! rule the live readback uses ([`judge`]). It needs raw evidence: the intent keeps the
//! [`ContentDigest`] of the reply before the write and of the tree the write must leave, the
//! [`GridDigest`] of the grid the draft was laid out on, and what no read can check about the
//! target ([`Unverifiable`]). The intent also keeps the settle policy for recovery.
//! `Verified` and `Restored` mean a complete window on that grid, with reads of the content
//! before followed only by reads of the exact target. They list the target's limits.
//! `NotApplied` means every read of a complete window holds the content
//! before, on that grid. A phone in a third state, or on another grid, is a
//! [`FailKind::RecoveryRequired`]: a human restores through the approval path. An apply cut
//! short is never sent again (G11).
//!
//! The journal holds ids and hashes only: no app id, no plist, no UDID.
//!
//! The seventh format (`tidy-journal-7`) added the source of a Restore, the phone state an
//! offer showed, and the offer a decision closes. The eighth (`tidy-journal-8`, issue 19) added
//! the `ending` line and the key of the offer a Restore restores. Older journals are
//! [`JournalError::UnsupportedVersion`]: a `tidy-journal-7` journal may hold a decision line
//! for an end that never happened.
//!
//! The ninth (`tidy-journal-9`, review r3 of PR 16) names the phone state an offer showed by
//! content and grid ([`PhoneRead`]): a grid-only change is another state. `tidy-journal-8` and
//! older are [`JournalError::UnsupportedVersion`].

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::apply::{FailKind, Outcome, PinStatus, Recovery, Seen};
use crate::compare::Unverifiable;
use crate::layout::GridDigest;
use crate::offer::{OfferKey, OfferSource, OfferState};
use crate::raw::ContentDigest;
use crate::settle::{SettlePolicy, SettleWindow, judge};

/// The name of one apply: its journal's file name, without the extension.
///
/// 1 to 64 lowercase ASCII letters, digits and `-`. So it is safe as a file name and as one word
/// of a journal line.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ApplyId(Arc<str>);

/// The text is not an apply id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not an apply id: 1 to 64 of [a-z0-9-]")]
pub struct BadApplyId;

impl ApplyId {
    pub fn parse(s: &str) -> Result<Self, BadApplyId> {
        let ok = (1..=64).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if ok {
            Ok(Self(Arc::from(s)))
        } else {
            Err(BadApplyId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApplyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ApplyId({})", self.0)
    }
}

impl fmt::Display for ApplyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The name of one saved backup: a file name in the store, never a path.
///
/// 1 to 128 ASCII letters, digits, `.`, `_` and `-`, not starting with `.`. So it is safe as a
/// file name and as one word of a journal line.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BackupId(Arc<str>);

/// The text is not a backup id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a backup id: 1 to 128 of [A-Za-z0-9._-], not starting with a dot")]
pub struct BadBackupId;

impl BackupId {
    pub fn parse(s: &str) -> Result<Self, BadBackupId> {
        let ok = (1..=128).contains(&s.len())
            && !s.starts_with('.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if ok {
            Ok(Self(Arc::from(s)))
        } else {
            Err(BadBackupId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BackupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for BackupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BackupId({})", self.0)
    }
}

/// How an apply ended, as its last journal line says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Verified,
    AlreadyApplied,
    NotApplied,
    Restored,
    /// `Failed(RecoveryRequired(Changed))`: the phone holds a third state. An apply's journal
    /// writes this end as [`Record::Changed`], with the state it saw; a Restore's as
    /// [`Record::End`].
    Changed,
    Failed,
    Aborted,
}

impl Ended {
    pub fn of(o: &Outcome) -> Self {
        match o {
            Outcome::Verified { .. } => Self::Verified,
            Outcome::AlreadyApplied => Self::AlreadyApplied,
            Outcome::NotApplied => Self::NotApplied,
            Outcome::Restored { .. } => Self::Restored,
            Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed)) => Self::Changed,
            Outcome::Failed(_) => Self::Failed,
            Outcome::Aborted(_) => Self::Aborted,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::AlreadyApplied => "already-applied",
            Self::NotApplied => "not-applied",
            Self::Restored => "restored",
            Self::Changed => "changed",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [
            Self::Verified,
            Self::AlreadyApplied,
            Self::NotApplied,
            Self::Restored,
            Self::Changed,
            Self::Failed,
            Self::Aborted,
        ]
        .into_iter()
        .find(|e| e.word() == s)
    }
}

/// What closed an open Restore offer ([`crate::offer::Offer`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// A Restore of the offer ended `Restored`, or found the phone already restored: live, or
    /// in the recovery of a Restore cut short.
    Restored,
    /// The human chose to keep the phone as it is.
    Kept,
    /// A later apply on the phone verified. Restoring the backup would undo it, so the offer
    /// closes.
    Superseded,
}

impl Decision {
    fn word(self) -> &'static str {
        match self {
            Self::Restored => "restored",
            Self::Kept => "kept",
            Self::Superseded => "superseded",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [Self::Restored, Self::Kept, Self::Superseded]
            .into_iter()
            .find(|d| d.word() == s)
    }
}

/// What a journaled write sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteKind {
    /// An approved draft.
    Apply,
    /// A backup, approved by a human after a [`FailKind::RecoveryRequired`].
    Restore,
}

impl WriteKind {
    fn word(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Restore => "restore",
        }
    }
}

/// One journal line.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // a few lines per apply, never a hot path
pub enum Record {
    /// Written and synced before the write leaves the host.
    Intent {
        kind: WriteKind,
        /// A Restore: the apply whose offer it restores, and that offer's key, as the apply's
        /// journal holds it. `None` for an apply.
        source: Option<OfferSource>,
        /// The backup of the reply read right before the write.
        backup: BackupId,
        /// SHA-256 of the framed request.
        payload: [u8; 32],
        /// The content of the reply read right before the write.
        before: ContentDigest,
        /// The content the write must leave: an exact readback match.
        target: ContentDigest,
        /// The grid the draft was laid out on. A read on another grid proves nothing.
        grid: GridDigest,
        /// Before and target have one canonical form: only pins change (G13).
        pins_only: bool,
        /// What no read can check about the target, in the order of [`Unverifiable`]'s
        /// variants, each once. A recovered success lists them, as a live one does.
        limits: Vec<Unverifiable>,
        /// The effective live settle policy, which also governs recovery.
        settle: SettlePolicy,
    },
    /// The end of the journal. An apply that ended [`Ended::Changed`] ends with
    /// [`Record::Changed`] instead.
    End(Ended),
    /// The end the journal closes with, written before the decision lines that end causes on
    /// other journals, and before its [`Record::End`]. From this line on, the end is fixed.
    Ending(Ended),
    /// The end of an apply that left the phone in a third state: it opens a Restore offer
    /// against `seen`, the last read of its complete settle window (content and grid).
    Changed { seen: PhoneRead },
    /// What closed the offer `offer` of this journal. At most one.
    Decided { decision: Decision, offer: OfferKey },
}

/// The ninth format: the state an offer showed is content and grid ([`PhoneRead`]).
const MAGIC: &str = "tidy-journal-9";

fn old_version(magic: &str) -> Option<u8> {
    match magic {
        "tidy-journal-1" => Some(1),
        "tidy-journal-2" => Some(2),
        "tidy-journal-3" => Some(3),
        "tidy-journal-4" => Some(4),
        "tidy-journal-5" => Some(5),
        "tidy-journal-6" => Some(6),
        "tidy-journal-7" => Some(7),
        "tidy-journal-8" => Some(8),
        _ => None,
    }
}

const LIMITS: [(Unverifiable, &str); 3] = [
    (Unverifiable::Pins, "pins"),
    (Unverifiable::HiddenPages, "hidden-pages"),
    (Unverifiable::StackSelection, "stack-selection"),
];

/// `limits` as one word: their names in [`LIMITS`] order, joined by `,`; `none` for none.
fn limits_word(limits: &[Unverifiable]) -> String {
    let names: Vec<&str> = LIMITS
        .iter()
        .filter(|(u, _)| limits.contains(u))
        .map(|(_, n)| *n)
        .collect();
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(",")
    }
}

/// The limits of a word [`limits_word`] wrote, and only of such a word.
fn parse_limits(word: &str) -> Option<Vec<Unverifiable>> {
    let out: Vec<Unverifiable> = if word == "none" {
        Vec::new()
    } else {
        word.split(',')
            .map(|n| LIMITS.iter().find(|(_, m)| *m == n).map(|(u, _)| *u))
            .collect::<Option<_>>()?
    };
    (limits_word(&out) == word).then_some(out)
}

impl Record {
    /// One line: the record, a space, `#`, 16 hex digits of the SHA-256 of what precedes them,
    /// and a newline.
    pub fn encode(&self) -> String {
        let body = match self {
            Self::Intent {
                kind,
                source,
                backup,
                payload,
                before,
                target,
                grid,
                pins_only,
                limits,
                settle,
            } => format!(
                "{MAGIC} intent {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
                kind.word(),
                source.as_ref().map_or("-", |s| s.apply.as_str()),
                source
                    .as_ref()
                    .map_or("-".to_owned(), |s| s.key.before.to_hex()),
                source
                    .as_ref()
                    .map_or("-".to_owned(), |s| s.key.seen.content.to_hex()),
                source
                    .as_ref()
                    .map_or("-".to_owned(), |s| s.key.seen.grid.to_hex()),
                backup.as_str(),
                hex(payload),
                before.to_hex(),
                target.to_hex(),
                grid.to_hex(),
                u8::from(*pins_only),
                limits_word(limits),
                settle.readbacks,
                settle.interval.as_secs(),
                settle.interval.subsec_nanos()
            ),
            Self::End(e) => format!("{MAGIC} end {}", e.word()),
            Self::Ending(e) => format!("{MAGIC} ending {}", e.word()),
            Self::Changed { seen } => format!(
                "{MAGIC} changed {} {}",
                seen.content.to_hex(),
                seen.grid.to_hex()
            ),
            Self::Decided { decision, offer } => format!(
                "{MAGIC} decided {} {} {} {}",
                decision.word(),
                offer.before.to_hex(),
                offer.seen.content.to_hex(),
                offer.seen.grid.to_hex()
            ),
        };
        format!("{body} #{}\n", sum(&body))
    }

    fn parse_body(body: &str) -> Option<Self> {
        let words: Vec<&str> = body.split(' ').collect();
        match words.as_slice() {
            [
                m,
                "intent",
                kind,
                source,
                offer_before,
                offer_seen,
                offer_grid,
                backup,
                payload,
                before,
                target,
                grid,
                pins,
                limits,
                readbacks,
                secs,
                nanos,
            ] if *m == MAGIC => Some(Self::Intent {
                kind: match *kind {
                    "apply" => WriteKind::Apply,
                    "restore" => WriteKind::Restore,
                    _ => return None,
                },
                source: match (*source, *offer_before, *offer_seen, *offer_grid) {
                    ("-", "-", "-", "-") => None,
                    (id, before, seen, grid) => Some(OfferSource {
                        apply: ApplyId::parse(id).ok()?,
                        key: OfferKey {
                            before: ContentDigest::from_hex(before)?,
                            seen: PhoneRead::from_hex(seen, grid)?,
                        },
                    }),
                },
                backup: BackupId::parse(backup).ok()?,
                payload: hex32(payload)?,
                before: ContentDigest::from_hex(before)?,
                target: ContentDigest::from_hex(target)?,
                grid: GridDigest::from_hex(grid)?,
                pins_only: match *pins {
                    "0" => false,
                    "1" => true,
                    _ => return None,
                },
                limits: parse_limits(limits)?,
                settle: Some(SettlePolicy {
                    readbacks: number(readbacks)?,
                    interval: Duration::new(
                        number(secs)?,
                        number(nanos).filter(|n| *n < 1_000_000_000)?,
                    ),
                })
                .filter(SettlePolicy::within_bounds)?,
            }),
            [m, "end", e] if *m == MAGIC => Ended::parse(e).map(Self::End),
            [m, "ending", e] if *m == MAGIC => Ended::parse(e).map(Self::Ending),
            [m, "changed", content, grid] if *m == MAGIC => Some(Self::Changed {
                seen: PhoneRead::from_hex(content, grid)?,
            }),
            [m, "decided", d, before, content, grid] if *m == MAGIC => Some(Self::Decided {
                decision: Decision::parse(d)?,
                offer: OfferKey {
                    before: ContentDigest::from_hex(before)?,
                    seen: PhoneRead::from_hex(content, grid)?,
                },
            }),
            _ => None,
        }
    }
}

/// A number as [`Record::encode`] writes it: decimal digits, no sign, no leading zero.
fn number<T: std::str::FromStr + ToString>(text: &str) -> Option<T> {
    text.parse().ok().filter(|n: &T| n.to_string() == text)
}

/// `next` may follow `records` (empty: the journal is new), as the offer lifecycle reads them
/// ([`OfferState::of`]): an intent first (a Restore's names its source, an apply's none), then
/// an end (an apply's `changed` end as [`Record::Changed`]; an apply's `verified` and a
/// Restore's `restored` end as [`Record::Ending`] and then [`Record::End`]), then, only on an
/// open offer, one decision that names that offer.
fn follows(records: &[Record], next: &Record) -> bool {
    match records.split_first() {
        None => OfferState::begun(next).is_some(),
        Some((first, rest)) => OfferState::begun(first)
            .and_then(|s| rest.iter().try_fold(s, OfferState::after))
            .and_then(|s| s.after(next))
            .is_some(),
    }
}

/// `first` may start a new journal: it is an intent.
pub fn begins_journal(first: &Record) -> Result<(), JournalError> {
    if follows(&[], first) {
        Ok(())
    } else {
        Err(JournalError::OutOfOrder)
    }
}

/// The journal cannot be read as a record of one apply, or cannot take a record. Writes stay
/// blocked: no one knows what left the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum JournalError {
    /// Line `n` (from 1) is whole but does not check or parse, or the records are out of order.
    #[error("journal line {0} is corrupt")]
    Corrupt(usize),
    /// The journal uses an older format. The error reports only the file kind and version.
    /// Check the phone, then move the journal aside and keep it as evidence.
    /// Plan PR 9 will add a CLI command for this procedure.
    #[error("unsupported apply journal format tidy-journal-{0}")]
    UnsupportedVersion(u8),
    /// The record cannot follow the journal: an intent on a journal that has one, or an end on
    /// one that has no intent or has ended.
    #[error("the record does not follow the journal")]
    OutOfOrder,
}

/// The length of the whole lines of `bytes`: everything up to and with the last newline.
fn whole_len(bytes: &[u8]) -> usize {
    bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
}

/// Every whole record of a published journal, in order. The first line must be a whole, valid
/// intent. An older intent returns [`JournalError::UnsupportedVersion`]. A missing or
/// damaged intent returns [`JournalError::Corrupt`] at line 1. A torn last line after a
/// valid intent is left out.
pub fn decode_journal(bytes: &[u8]) -> Result<Vec<Record>, JournalError> {
    let mut out = Vec::new();
    let whole = &bytes[..whole_len(bytes)];
    let Some(whole) = whole.strip_suffix(b"\n") else {
        return Err(JournalError::Corrupt(1));
    };
    for (i, line) in whole.split(|&b| b == b'\n').enumerate() {
        let n = i + 1;
        let line = std::str::from_utf8(line).map_err(|_| JournalError::Corrupt(n))?;
        let (body, check) = line.rsplit_once(" #").ok_or(JournalError::Corrupt(n))?;
        if check != sum(body) {
            return Err(JournalError::Corrupt(n));
        }
        if let Some(version) = body.split(' ').next().and_then(old_version) {
            return Err(JournalError::UnsupportedVersion(version));
        }
        let rec = Record::parse_body(body).ok_or(JournalError::Corrupt(n))?;
        if !follows(&out, &rec) {
            return Err(JournalError::Corrupt(n));
        }
        out.push(rec);
    }
    Ok(out)
}

/// Where `next` goes in the journal `bytes`: the length of its valid prefix, every whole line.
/// A torn last line (a write a crash cut short) is past it: the store cuts the file to this
/// length before it appends, so `next` starts a line of its own and the journal stays readable.
/// The prefix must decode, and `next` must follow its last record.
pub fn append_point(bytes: &[u8], next: &Record) -> Result<usize, JournalError> {
    let records = decode_journal(bytes)?;
    if !follows(&records, next) {
        return Err(JournalError::OutOfOrder);
    }
    Ok(whole_len(bytes))
}

/// An apply whose journal has an intent and no end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub kind: WriteKind,
    /// A Restore: the apply whose offer it restores.
    pub source: Option<ApplyId>,
    pub backup: BackupId,
    pub before: ContentDigest,
    pub target: ContentDigest,
    pub grid: GridDigest,
    pub pins_only: bool,
    pub limits: Vec<Unverifiable>,
    /// Read at this interval for this many reads before reconciling.
    pub settle: SettlePolicy,
}

/// The pending apply of `records`, or `None` when it ended or never wrote an intent (nothing
/// left the host).
pub fn pending(records: &[Record]) -> Option<Pending> {
    if records.len() > 1 {
        return None;
    }
    intent(records)
}

/// The intent of a journal that has no end: pending ([`pending`]), or closing, its end fixed by
/// an `ending` line and not yet written ([`closing`]). Both are open: no new write starts on the
/// phone until recovery finishes them, and the state their outcome stands for is the intent's.
pub fn unended(records: &[Record]) -> Option<Pending> {
    (pending(records).is_some() || closing(records).is_some())
        .then(|| intent(records))
        .flatten()
}

/// The first record as a [`Pending`], when it is an intent.
fn intent(records: &[Record]) -> Option<Pending> {
    let Some(Record::Intent {
        kind,
        source,
        backup,
        before,
        target,
        grid,
        pins_only,
        limits,
        settle,
        ..
    }) = records.first()
    else {
        return None;
    };
    Some(Pending {
        kind: *kind,
        source: source.as_ref().map(|s| s.apply.clone()),
        backup: backup.clone(),
        before: *before,
        target: *target,
        grid: *grid,
        pins_only: *pins_only,
        limits: limits.clone(),
        settle: *settle,
    })
}

/// A journal that wrote the end it closes with ([`Record::Ending`]) and not yet its end line:
/// that end, and the outcome recovery reports for it. Recovery reads no phone for it: the live
/// run, or an earlier recovery, judged a complete window and fixed the end. The outcome is the
/// one [`reconcile`] gives for that end: the intent's limits, pins of unknown state.
pub fn closing(records: &[Record]) -> Option<(Ended, Outcome)> {
    let [Record::Intent { kind, limits, .. }, Record::Ending(ended)] = records else {
        return None;
    };
    let (tolerated, unverified, pins) = (Vec::new(), limits.clone(), PinStatus::Unknown);
    let outcome = match (ended, kind) {
        (Ended::Verified, WriteKind::Apply) => Outcome::Verified {
            tolerated,
            unverified,
            pins,
        },
        (Ended::Restored, WriteKind::Restore) => Outcome::Restored {
            tolerated,
            unverified,
            pins,
        },
        _ => return None,
    };
    Some((*ended, outcome))
}

/// What the engine saw on the phone while it closed a pending apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    /// The phone could not be read at all.
    Unreadable,
    /// Another phone answered (P28).
    OtherDevice,
    /// Every read of the settle window, oldest first.
    Phone(Vec<Readback>),
}

/// One read of the settle window during recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readback {
    /// The read failed, timed out, or its reply did not decode.
    Unreadable,
    Read(PhoneRead),
}

/// What one read of the phone shows: the content of the Home Screen reply and the grid it was
/// read on. Two reads show the same state only when both are equal: a grid-only change (another
/// column count, dock size or page cap) is another state. Every decision that binds a phone
/// state binds this: an approval, a Restore offer's `seen`, and the sheet that shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PhoneRead {
    pub content: ContentDigest,
    pub grid: GridDigest,
}

impl PhoneRead {
    /// The state `reply` shows, read on `grid`.
    pub fn of(reply: &crate::raw::RawReply, grid: &crate::layout::Grid) -> Self {
        Self {
            content: reply.content_digest(),
            grid: grid.digest(),
        }
    }

    fn from_hex(content: &str, grid: &str) -> Option<Self> {
        Some(Self {
            content: ContentDigest::from_hex(content)?,
            grid: GridDigest::from_hex(grid)?,
        })
    }
}

/// The outcome of closing `p`, and whether to write it as the journal's end. `false` keeps the
/// apply pending (a read failed, the window is short, or another phone answered), so a later
/// recovery reads again. Never a write: an apply cut short is never sent again (G11), and a
/// phone in a third state is left for a human.
///
/// The evidence is raw content on the approved grid, never a canonical fingerprint. Each read
/// becomes a [`Seen`]: on another grid a mismatch, the target's content exactly a match, the
/// content before unchanged, anything else a mismatch. [`judge`] then decides over
/// the read count in `p.settle`. The caller waits for the stored interval before each
/// recovery read. A success lists `p.limits` and pins of unknown state. A pin-only change is
/// `PinsUnknown` (G13).
pub fn reconcile(p: &Pending, seen: &Observed) -> (Outcome, bool) {
    let reads: Vec<Seen> = match seen {
        Observed::OtherDevice => return (Outcome::Failed(FailKind::DeviceChanged), false),
        Observed::Unreadable => vec![Seen::Unreadable],
        Observed::Phone(reads) => reads.iter().map(|r| evidence(p, r)).collect(),
    };
    let window = SettleWindow {
        kind: p.kind,
        len: p.settle.readbacks.get(),
        pins_only: p.pins_only,
        pins: PinStatus::Unknown,
        limits: &p.limits,
    };
    judge(&window, &reads)
}

/// One recovery read as a readback verdict: exact content on the approved grid only.
fn evidence(p: &Pending, r: &Readback) -> Seen {
    match r {
        Readback::Unreadable => Seen::Unreadable,
        Readback::Read(r) if r.grid != p.grid => Seen::Mismatch,
        Readback::Read(r) if r.content == p.target => Seen::Match {
            tolerated: Vec::new(),
        },
        Readback::Read(r) if r.content == p.before => Seen::Unchanged,
        Readback::Read(_) => Seen::Mismatch,
    }
}

fn sum(body: &str) -> String {
    hex(&Sha256::digest(body.as_bytes()).into())[..16].to_owned()
}

pub(crate) fn hex(b: &[u8; 32]) -> String {
    use fmt::Write;
    b.iter().fold(String::with_capacity(64), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// 64 lowercase hex digits to bytes.
pub(crate) fn hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply::{ApplyConfig, Recovery};

    fn d(n: u8) -> ContentDigest {
        ContentDigest([n; 32])
    }

    fn g(n: u8) -> GridDigest {
        GridDigest([n; 32])
    }

    fn cfg() -> ApplyConfig {
        ApplyConfig {
            readbacks: 3,
            ..ApplyConfig::default()
        }
    }

    fn intent_of(kind: WriteKind, pins_only: bool) -> Record {
        Record::Intent {
            kind,
            source: (kind == WriteKind::Restore).then(|| OfferSource {
                apply: ApplyId::parse("apply-1").unwrap(),
                key: OfferKey {
                    before: d(2),
                    seen: PhoneRead {
                        content: d(1),
                        grid: g(5),
                    },
                },
            }),
            backup: BackupId::parse("icon-state-000000000001000.plist").unwrap(),
            payload: [7; 32],
            before: d(1),
            target: d(2),
            grid: g(5),
            pins_only,
            limits: vec![Unverifiable::Pins, Unverifiable::HiddenPages],
            settle: cfg().settle_policy(),
        }
    }

    fn intent(pins_only: bool) -> Record {
        intent_of(WriteKind::Apply, pins_only)
    }

    fn text(records: &[Record]) -> Vec<u8> {
        records
            .iter()
            .map(Record::encode)
            .collect::<String>()
            .into_bytes()
    }

    /// The intent's line with other settle words (readbacks, seconds, nanos), checksum valid.
    fn with_settle(readbacks: &str, secs: &str, nanos: &str) -> Vec<u8> {
        let line = intent(false).encode();
        let (body, _) = line.rsplit_once(" #").unwrap();
        let mut words: Vec<&str> = body.split(' ').collect();
        let n = words.len();
        words[n - 3..].copy_from_slice(&[readbacks, secs, nanos]);
        let body = words.join(" ");
        format!("{body} #{}\n", sum(&body)).into_bytes()
    }

    /// Recovery waits the interval before each read with the write lock held: a policy past a
    /// cap is corrupt, never decades of waiting.
    #[test]
    fn a_settle_policy_past_a_cap_is_corrupt() {
        assert_eq!(
            decode_journal(&with_settle("3", "3", "0")).unwrap(),
            vec![intent(false)]
        );
        assert!(decode_journal(&with_settle("20", "60", "0")).is_ok());
        assert!(decode_journal(&with_settle("2", "59", "999999999")).is_ok());
        for (r, s, n) in [
            ("3", "1000000000", "0"),
            ("3", "18446744073709551615", "999999999"),
            ("3", "60", "1"),
            ("3", "61", "0"),
            ("21", "3", "0"),
            ("255", "60", "0"),
        ] {
            assert_eq!(
                decode_journal(&with_settle(r, s, n)),
                Err(JournalError::Corrupt(1)),
                "{r} {s} {n}"
            );
        }
    }

    /// Review of PR 17, P1 finding 2: a window below the floor (one read, no wait) decoded, and
    /// recovery judged a delayed write on one old reply. Below the floor is corrupt.
    #[test]
    fn a_settle_policy_below_the_floor_is_corrupt() {
        assert!(decode_journal(&with_settle("2", "3", "0")).is_ok());
        for (r, s, n) in [
            ("1", "0", "0"),
            ("1", "3", "0"),
            ("1", "60", "0"),
            ("2", "0", "0"),
            ("2", "2", "999999999"),
            ("20", "0", "0"),
        ] {
            assert_eq!(
                decode_journal(&with_settle(r, s, n)),
                Err(JournalError::Corrupt(1)),
                "{r} {s} {n}"
            );
        }
    }

    /// A number reads only in the form the encoder writes it: no sign, no leading zero.
    #[test]
    fn settle_numbers_parse_only_as_written() {
        for (r, s, n) in [
            ("+3", "3", "0"),
            ("03", "3", "0"),
            ("0", "3", "0"),
            ("3", "+3", "0"),
            ("3", "03", "0"),
            ("3", "3", "00"),
            ("3", "3", "+0"),
            ("3", "3", "0500"),
            ("3", "3", "-0"),
        ] {
            assert_eq!(
                decode_journal(&with_settle(r, s, n)),
                Err(JournalError::Corrupt(1)),
                "{r} {s} {n}"
            );
        }
    }

    const OFFER: OfferKey = OfferKey {
        before: ContentDigest([1; 32]),
        seen: PhoneRead {
            content: ContentDigest([9; 32]),
            grid: GridDigest([5; 32]),
        },
    };

    fn changed() -> Record {
        Record::Changed { seen: OFFER.seen }
    }

    #[test]
    fn records_round_trip() {
        for e in [
            Ended::Verified,
            Ended::AlreadyApplied,
            Ended::NotApplied,
            Ended::Restored,
            Ended::Failed,
            Ended::Aborted,
        ] {
            for kind in [WriteKind::Apply, WriteKind::Restore] {
                // Issue 19: an end that closes offers elsewhere is fixed by an `ending` line
                // first; its end line alone is out of order.
                let causes = matches!(
                    (kind, e),
                    (WriteKind::Apply, Ended::Verified) | (WriteKind::Restore, Ended::Restored)
                );
                let alone = vec![intent_of(kind, true), Record::End(e)];
                let r = if causes {
                    assert!(decode_journal(&text(&alone)).is_err(), "{alone:?}");
                    vec![intent_of(kind, true), Record::Ending(e), Record::End(e)]
                } else {
                    alone
                };
                assert_eq!(decode_journal(&text(&r)).unwrap(), r);
            }
        }
        let r = vec![
            intent_of(WriteKind::Restore, false),
            Record::End(Ended::Changed),
        ];
        assert_eq!(decode_journal(&text(&r)).unwrap(), r);
        for d in [Decision::Restored, Decision::Kept, Decision::Superseded] {
            let r = vec![
                intent(false),
                changed(),
                Record::Decided {
                    decision: d,
                    offer: OFFER,
                },
            ];
            assert_eq!(decode_journal(&text(&r)).unwrap(), r);
        }
    }

    /// The offer of an apply that ended `Changed` is open until a decision line that names it
    /// closes it. An apply's `changed` end names what it saw; a Restore's does not open an offer.
    #[test]
    fn an_offer_is_open_until_a_decision_that_names_it() {
        let open = [intent(false), changed()];
        assert_eq!(
            OfferState::of(&open).open().map(|o| o.key),
            Some(OFFER),
            "the offer's content is the intent's state before"
        );
        assert_eq!(pending(&open), None);
        let decision = |decision, offer| Record::Decided { decision, offer };
        let kept = decision(Decision::Kept, OFFER);
        assert_eq!(append_point(&text(&open), &kept), Ok(text(&open).len()));
        let decided = text(&[intent(false), changed(), kept.clone()]);
        assert_eq!(
            OfferState::of(&decode_journal(&decided).unwrap()),
            OfferState::Decided(Decision::Kept)
        );
        assert_eq!(
            append_point(&decided, &decision(Decision::Restored, OFFER)),
            Err(JournalError::OutOfOrder),
            "one decision"
        );
        // Review of PR 17 (second round), P2-5: a decision names its offer. It does not follow
        // a journal whose offer is another one.
        for other in [
            OfferKey {
                before: d(2),
                ..OFFER
            },
            OfferKey {
                seen: PhoneRead {
                    content: d(8),
                    ..OFFER.seen
                },
                ..OFFER
            },
            // Review r3 of PR 16: the same content on another grid is another offer.
            OfferKey {
                seen: PhoneRead {
                    grid: g(6),
                    ..OFFER.seen
                },
                ..OFFER
            },
        ] {
            for d in [Decision::Restored, Decision::Kept, Decision::Superseded] {
                assert_eq!(
                    append_point(&text(&open), &decision(d, other)),
                    Err(JournalError::OutOfOrder),
                    "{d:?} {other:?}"
                );
            }
        }
        let restore = [
            intent_of(WriteKind::Restore, false),
            Record::End(Ended::Changed),
        ];
        assert_eq!(OfferState::of(&restore), OfferState::None);
        for bad in [
            &[intent(false)][..],
            &[intent(false), Record::End(Ended::Failed)],
            &[intent(false), Record::Ending(Ended::Verified)],
            &[
                intent(false),
                Record::Ending(Ended::Verified),
                Record::End(Ended::Verified),
            ],
            &restore,
        ] {
            assert_eq!(
                append_point(&text(bad), &kept),
                Err(JournalError::OutOfOrder),
                "{bad:?}"
            );
            let mut all = bad.to_vec();
            all.push(kept.clone());
            assert!(decode_journal(&text(&all)).is_err(), "{bad:?}");
        }
        // An apply's `changed` end names its last read; a Restore's never opens an offer.
        for bad in [
            vec![intent(false), Record::End(Ended::Changed)],
            vec![intent_of(WriteKind::Restore, false), changed()],
        ] {
            assert!(decode_journal(&text(&bad)).is_err(), "{bad:?}");
        }
    }

    /// A Restore's intent names its source; an apply's names none.
    #[test]
    fn only_a_restore_names_a_source() {
        let mut apply_with = intent(false);
        if let Record::Intent { source, .. } = &mut apply_with {
            *source = Some(OfferSource {
                apply: ApplyId::parse("apply-1").unwrap(),
                key: OfferKey {
                    before: d(2),
                    seen: PhoneRead {
                        content: d(1),
                        grid: g(5),
                    },
                },
            });
        }
        let mut restore_without = intent_of(WriteKind::Restore, false);
        if let Record::Intent { source, .. } = &mut restore_without {
            *source = None;
        }
        for bad in [apply_with, restore_without] {
            assert_eq!(
                decode_journal(bad.encode().as_bytes()),
                Err(JournalError::Corrupt(1)),
                "{bad:?}"
            );
            assert_eq!(begins_journal(&bad), Err(JournalError::OutOfOrder));
        }
        let p = pending(&[intent_of(WriteKind::Restore, false)]).unwrap();
        assert_eq!(p.source, Some(ApplyId::parse("apply-1").unwrap()));
    }

    /// A line in `format`: `record`'s body with the older magic, and its checksum.
    fn line_of(format: u8, record: &Record) -> String {
        let line = record
            .encode()
            .replace(MAGIC, &format!("tidy-journal-{format}"));
        let (body, _) = line.trim_end().rsplit_once(" #").unwrap();
        format!("{body} #{}\n", sum(body))
    }

    /// Issue 19: a `tidy-journal-7` journal may hold a decision line for an end that never
    /// happened, so it fails closed, as every older format does: its intent, and any later line
    /// of that format after a current intent.
    #[test]
    fn an_older_format_fails_closed() {
        for old in [5, 6, 7, 8] {
            assert_eq!(
                decode_journal(line_of(old, &intent(false)).as_bytes()),
                Err(JournalError::UnsupportedVersion(old))
            );
            for later in [
                Record::End(Ended::Verified),
                changed(),
                Record::Decided {
                    decision: Decision::Superseded,
                    offer: OFFER,
                },
            ] {
                let bytes = intent(false).encode() + &line_of(old, &later);
                assert_eq!(
                    decode_journal(bytes.as_bytes()),
                    Err(JournalError::UnsupportedVersion(old)),
                    "{later:?}"
                );
            }
        }
    }

    #[test]
    fn a_torn_last_line_is_left_out() {
        let all = text(&[intent(false), Record::End(Ended::Verified)]);
        let first = intent(false).encode().len();
        for cut in first..all.len() {
            assert_eq!(
                decode_journal(&all[..cut]).unwrap(),
                vec![intent(false)],
                "cut at {cut}"
            );
        }
        // Review round 2 (PR 14): a journal is published with its whole intent. One without it
        // is corrupt, never empty.
        for cut in 0..first {
            assert_eq!(
                decode_journal(&all[..cut]),
                Err(JournalError::Corrupt(1)),
                "cut at {cut}"
            );
        }
        let mut no_newline = intent(false).encode().into_bytes();
        *no_newline.last_mut().unwrap() = b' ';
        assert_eq!(decode_journal(&no_newline), Err(JournalError::Corrupt(1)));
    }

    /// Review round 1 (PR 14): a torn end line, then a new end line after it, made one line of
    /// two halves, and the next load said `Corrupt`. The append point cuts the torn tail off.
    #[test]
    fn the_append_point_cuts_a_torn_tail_so_the_next_line_stands_alone() {
        let first = intent(false).encode();
        let end = Record::End(Ended::Verified).encode();
        for cut in 0..end.len() {
            let mut bytes = first.clone().into_bytes();
            bytes.extend_from_slice(&end.as_bytes()[..cut]);
            let next = Record::End(Ended::NotApplied);
            let at = append_point(&bytes, &next).unwrap();
            assert_eq!(at, first.len(), "cut at {cut}");
            bytes.truncate(at);
            bytes.extend_from_slice(next.encode().as_bytes());
            assert_eq!(
                decode_journal(&bytes).unwrap(),
                vec![intent(false), next],
                "cut at {cut}"
            );
        }
        // A torn intent is corrupt: nothing is appended to it (review round 2).
        let torn = &first.as_bytes()[..first.len() - 1];
        assert_eq!(
            append_point(torn, &Record::End(Ended::Failed)),
            Err(JournalError::Corrupt(1))
        );
    }

    #[test]
    fn the_append_point_keeps_the_order() {
        let one = text(&[intent(false)]);
        let ended = text(&[intent(false), Record::End(Ended::Failed)]);
        assert_eq!(begins_journal(&intent(false)), Ok(()));
        assert_eq!(
            begins_journal(&Record::End(Ended::Failed)),
            Err(JournalError::OutOfOrder)
        );
        assert_eq!(
            append_point(&[], &Record::End(Ended::Failed)),
            Err(JournalError::Corrupt(1))
        );
        assert_eq!(
            append_point(&one, &intent(false)),
            Err(JournalError::OutOfOrder)
        );
        assert_eq!(
            append_point(&ended, &Record::End(Ended::Failed)),
            Err(JournalError::OutOfOrder)
        );
        let mut bad = one.clone();
        bad[3] ^= 1;
        assert!(matches!(
            append_point(&bad, &Record::End(Ended::Failed)),
            Err(JournalError::Corrupt(1))
        ));
    }

    #[test]
    fn a_changed_byte_in_a_whole_line_is_corrupt() {
        let all = text(&[
            intent(false),
            Record::Ending(Ended::Verified),
            Record::End(Ended::Verified),
        ]);
        assert!(decode_journal(&all).is_ok());
        for i in 0..all.len() {
            if all[i] == b'\n' {
                continue;
            }
            let mut bad = all.clone();
            bad[i] = if bad[i] == b'0' { b'1' } else { b'0' };
            assert!(
                decode_journal(&bad).is_err(),
                "byte {i} changed and still read"
            );
        }
    }

    #[test]
    fn records_out_of_order_are_corrupt() {
        for bad in [
            vec![Record::End(Ended::Verified)],
            vec![intent(false), intent(false)],
            vec![
                intent(false),
                Record::End(Ended::Failed),
                Record::End(Ended::Failed),
            ],
            // Issue 19: `ending` fixes the end. Only an end that closes offers elsewhere has
            // one, once, before the end line of that same end.
            vec![intent(false), Record::End(Ended::Verified)],
            vec![intent(false), Record::Ending(Ended::Failed)],
            vec![intent(false), Record::Ending(Ended::Restored)],
            vec![
                intent_of(WriteKind::Restore, false),
                Record::Ending(Ended::Verified),
            ],
            vec![intent(false), changed(), Record::Ending(Ended::Verified)],
            vec![
                intent(false),
                Record::Ending(Ended::Verified),
                Record::Ending(Ended::Verified),
            ],
            vec![
                intent(false),
                Record::Ending(Ended::Verified),
                Record::End(Ended::Failed),
            ],
            vec![intent(false), Record::Ending(Ended::Verified), changed()],
        ] {
            assert!(decode_journal(&text(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_rollback_line_names_its_unsupported_format() {
        let body = format!("tidy-journal-1 rollback {}", hex(&[1; 32]));
        let line = format!("{body} #{}\n", sum(&body));
        let mut bytes = intent(false).encode().into_bytes();
        bytes.extend_from_slice(line.as_bytes());
        assert_eq!(
            decode_journal(&bytes),
            Err(JournalError::UnsupportedVersion(1))
        );
    }

    /// An intent of the second format has no grid: it does not decode, so its apply stays
    /// blocked for a human rather than closing on evidence it lacks.
    #[test]
    fn an_intent_of_the_second_format_fails_closed() {
        let body = format!(
            "tidy-journal-2 intent apply b {} {} {} 0",
            hex(&[7; 32]),
            hex(&[1; 32]),
            hex(&[2; 32])
        );
        let line = format!("{body} #{}\n", sum(&body));
        assert_eq!(
            decode_journal(line.as_bytes()),
            Err(JournalError::UnsupportedVersion(2))
        );
    }

    /// Review round 3 (PR 14), finding 4: the intent keeps the target's limits, every subset
    /// of them, in one canonical word.
    #[test]
    fn the_limits_round_trip() {
        let all = [
            Unverifiable::Pins,
            Unverifiable::HiddenPages,
            Unverifiable::StackSelection,
        ];
        for mask in 0..8u8 {
            let limits: Vec<Unverifiable> = all
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, u)| *u)
                .collect();
            let mut r = intent(false);
            if let Record::Intent { limits: l, .. } = &mut r {
                l.clone_from(&limits);
            }
            assert_eq!(decode_journal(r.encode().as_bytes()), Ok(vec![r.clone()]));
            assert_eq!(pending(&[r]).unwrap().limits, limits);
        }
        // Only the canonical word decodes: no other order, no repeat, no unknown name.
        for bad in ["hidden-pages,pins", "pins,pins", "pins,", "", "hidden"] {
            assert_eq!(parse_limits(bad), None, "{bad}");
        }
    }

    /// An intent of the third format has no limits: it does not decode, so its apply stays
    /// blocked for a human.
    #[test]
    fn an_intent_of_the_third_format_fails_closed() {
        let body = format!(
            "tidy-journal-3 intent apply b {} {} {} {} 0",
            hex(&[7; 32]),
            hex(&[1; 32]),
            hex(&[2; 32]),
            hex(&[5; 32])
        );
        let line = format!("{body} #{}\n", sum(&body));
        assert_eq!(
            decode_journal(line.as_bytes()),
            Err(JournalError::UnsupportedVersion(3))
        );
    }

    #[test]
    fn an_intent_of_the_fourth_format_fails_closed() {
        let body = format!(
            "tidy-journal-4 intent apply b {} {} {} {} 0 hidden-pages",
            hex(&[7; 32]),
            hex(&[1; 32]),
            hex(&[2; 32]),
            hex(&[5; 32])
        );
        let line = format!("{body} #{}\n", sum(&body));
        let error = decode_journal(line.as_bytes()).unwrap_err();
        assert_eq!(error, JournalError::UnsupportedVersion(4));
        assert_eq!(
            error.to_string(),
            "unsupported apply journal format tidy-journal-4"
        );
        assert_eq!(
            append_point(line.as_bytes(), &Record::End(Ended::NotApplied)),
            Err(error)
        );
    }

    #[test]
    fn invalid_settle_policies_fail_closed() {
        let line = intent(false).encode();
        let (body, _) = line.rsplit_once(" #").unwrap();
        let (prefix, _) = body.rsplit_once(" 3 3 0").unwrap();
        for policy in [
            "0 3 0",
            "256 3 0",
            "3 3 1000000000",
            "3 18446744073709551616 0",
        ] {
            let body = format!("{prefix} {policy}");
            let line = format!("{body} #{}\n", sum(&body));
            assert_eq!(
                decode_journal(line.as_bytes()),
                Err(JournalError::Corrupt(1))
            );
        }
    }

    #[test]
    fn pending_needs_an_intent_and_no_end() {
        assert_eq!(pending(&[]), None);
        assert_eq!(pending(&[intent(false), Record::End(Ended::Aborted)]), None);
        let p = pending(&[intent_of(WriteKind::Restore, false)]).unwrap();
        assert_eq!(p.kind, WriteKind::Restore);
        assert_eq!((p.before, p.target), (d(1), d(2)));
    }

    fn pend(kind: WriteKind, pins_only: bool) -> Pending {
        Pending {
            kind,
            source: None,
            backup: BackupId::parse("b").unwrap(),
            before: d(1),
            target: d(2),
            grid: g(5),
            pins_only,
            limits: vec![Unverifiable::HiddenPages],
            settle: cfg().settle_policy(),
        }
    }

    fn on(grid: u8, ns: &[u8]) -> Observed {
        Observed::Phone(
            ns.iter()
                .map(|n| {
                    Readback::Read(PhoneRead {
                        content: d(*n),
                        grid: g(grid),
                    })
                })
                .collect(),
        )
    }

    fn reads(r: &[u8]) -> Observed {
        on(5, r)
    }

    fn rec(p: &Pending, seen: &Observed) -> (Outcome, bool) {
        reconcile(p, seen)
    }

    const CHANGED: Outcome = Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed));

    #[test]
    fn reconcile_needs_exact_content_for_the_target() {
        let w = pend(WriteKind::Apply, false);
        assert!(matches!(
            rec(&w, &reads(&[2, 2, 2])),
            (
                Outcome::Verified {
                    pins: PinStatus::Unknown,
                    ..
                },
                true
            )
        ));
        // A write that shows late: the state before, then the target.
        assert!(matches!(
            rec(&w, &reads(&[1, 1, 2])).0,
            Outcome::Verified { .. }
        ));
        // Any other content is not the target, however close: a human looks.
        assert_eq!(rec(&w, &reads(&[9, 9, 9])), (CHANGED, true));
        // The target, then something else: someone edited the phone after the write landed.
        assert_eq!(rec(&w, &reads(&[2, 9, 2])), (CHANGED, true));
        assert_eq!(rec(&w, &reads(&[2, 1, 1])), (CHANGED, true));
        let r = pend(WriteKind::Restore, false);
        assert!(matches!(
            rec(&r, &reads(&[2, 2, 2])).0,
            Outcome::Restored { .. }
        ));
        assert_eq!(rec(&r, &reads(&[9, 9, 9])).0, CHANGED);
    }

    /// Review round 1 (PR 15): a delayed write was closed `NotApplied` on its first old reply.
    /// Only a settle window of the state before is `NotApplied`.
    #[test]
    fn reconcile_says_not_applied_only_when_every_read_is_the_state_before() {
        let w = pend(WriteKind::Apply, false);
        assert_eq!(rec(&w, &reads(&[1, 1, 1])).0, Outcome::NotApplied);
        assert_eq!(rec(&w, &reads(&[9, 1])).0, CHANGED);
        assert_eq!(rec(&w, &reads(&[1, 9, 1])).0, CHANGED);
    }

    /// Review round 2 (PR 14), finding 1: recovery closed `NotApplied` after one read of the
    /// state before. It needs a complete settle window; a shorter one keeps the apply pending.
    #[test]
    fn reconcile_needs_a_complete_window_for_not_applied() {
        for kind in [WriteKind::Apply, WriteKind::Restore] {
            let w = pend(kind, false);
            for short in [&[1u8][..], &[1, 1]] {
                let (o, close) = rec(&w, &reads(short));
                assert!(!close, "{kind:?} {short:?}");
                assert_ne!(o, Outcome::NotApplied);
            }
            assert_eq!(rec(&w, &reads(&[1, 1, 1])), (Outcome::NotApplied, true));
        }
    }

    /// Review round 2 (PR 14), finding 2: the target's content on a grid with another column
    /// count was `Verified` (`Restored`), where a readback says `Mismatch(Grid)`. The grid of
    /// every read must be the approved one.
    #[test]
    fn reconcile_needs_the_approved_grid() {
        for kind in [WriteKind::Apply, WriteKind::Restore] {
            let w = pend(kind, false);
            assert_eq!(rec(&w, &on(6, &[2, 2, 2])), (CHANGED, true), "{kind:?}");
            assert_eq!(rec(&w, &on(6, &[1, 1, 1])), (CHANGED, true), "{kind:?}");
            let p = pend(kind, true);
            assert_eq!(rec(&p, &on(6, &[1, 1, 1])), (CHANGED, true), "{kind:?}");
        }
        // One read on another grid in the window rules out `NotApplied`.
        let mut mixed = on(6, &[1]);
        if let (Observed::Phone(m), Observed::Phone(rest)) = (&mut mixed, on(5, &[1, 1])) {
            m.extend(rest);
        }
        let w = pend(WriteKind::Apply, false);
        assert_eq!(rec(&w, &mixed), (CHANGED, true));
    }

    #[test]
    fn reconcile_leaves_pins_of_a_pin_only_change_unknown() {
        let p = pend(WriteKind::Apply, true);
        for r in [&[1u8, 1, 1][..], &[2, 2, 2], &[1, 2, 2]] {
            assert_eq!(
                rec(&p, &reads(r)),
                (Outcome::Failed(FailKind::PinsUnknown), true)
            );
        }
        assert!(!rec(&p, &reads(&[1])).1, "a short window stays pending");
        assert_eq!(rec(&p, &reads(&[9])).0, CHANGED);
        assert_eq!(rec(&p, &reads(&[9, 1, 1])).0, CHANGED);
    }

    #[test]
    fn reconcile_keeps_the_apply_open_when_the_phone_cannot_tell() {
        for seen in [
            Observed::Unreadable,
            Observed::OtherDevice,
            reads(&[]),
            reads(&[1]),
            reads(&[1, 1]),
        ] {
            assert!(!rec(&pend(WriteKind::Apply, false), &seen).1, "{seen:?}");
        }
    }

    /// Review round 3 (PR 14), finding 1: the state before on another grid, then the target on
    /// the approved grid, closed `Verified` (`Restored`). A read on another grid anywhere in the
    /// window is `Changed`.
    #[test]
    fn r3_a_grid_change_anywhere_in_the_window_is_changed() {
        for kind in [WriteKind::Apply, WriteKind::Restore] {
            let w = pend(kind, false);
            let mut window = on(6, &[1]);
            if let (Observed::Phone(m), Observed::Phone(rest)) = (&mut window, on(5, &[1, 2])) {
                m.extend(rest);
            }
            assert_eq!(rec(&w, &window), (CHANGED, true), "{kind:?}");
        }
    }

    /// Review round 3 (PR 14), finding 2: one read of a third state, in a window of three,
    /// closed the journal. Only a complete window of reads closes it.
    #[test]
    fn r3_a_short_window_never_closes() {
        let w = pend(WriteKind::Apply, false);
        assert_eq!(rec(&w, &reads(&[9])), (CHANGED, false));
        assert!(!rec(&w, &reads(&[2])).1);
        let mut failed = on(5, &[9, 1]);
        if let Observed::Phone(m) = &mut failed {
            m.insert(0, Readback::Unreadable);
        }
        assert_eq!(rec(&w, &failed), (CHANGED, false));
    }

    /// Review round 3 (PR 14), finding 4: a recovered `Verified` listed nothing unverified,
    /// where the live comparator always lists hidden pages.
    #[test]
    fn r3_recovered_success_keeps_the_targets_limits() {
        for kind in [WriteKind::Apply, WriteKind::Restore] {
            let (o, _) = rec(&pend(kind, false), &reads(&[2, 2, 2]));
            let unverified = match o {
                Outcome::Verified { unverified, .. } | Outcome::Restored { unverified, .. } => {
                    unverified
                }
                other => panic!("{other:?}"),
            };
            assert_eq!(unverified, vec![Unverifiable::HiddenPages], "{kind:?}");
        }
    }

    #[test]
    fn backup_ids_are_file_names() {
        for ok in ["icon-state-001.plist", "a", "A_b-c.d"] {
            assert!(BackupId::parse(ok).is_ok(), "{ok}");
        }
        for bad in ["", ".hidden", "../x", "a/b", "a b", &"x".repeat(129)] {
            assert!(BackupId::parse(bad).is_err(), "{bad}");
        }
    }
}
