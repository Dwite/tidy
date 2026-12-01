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
//! Order: [`Record::Intent`] first, before the write leaves the host; [`Record::End`] last. A
//! journal with an intent and no end is [`Pending`]. There is no rollback record: tidy never
//! rolls back on its own (user decision 2026-12-01). A Restore is an apply of its own, with its
//! own journal ([`WriteKind::Restore`]).
//!
//! Recovery never trusts the journal for the phone's state, and never writes: [`reconcile`]
//! reads what the engine saw on the phone, over a settle window, and names the outcome. It
//! needs raw evidence: the intent keeps the [`ContentDigest`] of the reply before the write and
//! of the tree the write must leave, and the [`GridDigest`] of the grid the draft was laid out
//! on. `Verified` and `Restored` mean the phone holds that content exactly, on that grid.
//! `NotApplied` means every read of a complete settle window holds the content before, on that
//! grid. A phone that holds neither is a [`FailKind::RecoveryRequired`]: a human restores
//! through the approval path. An apply cut short is never sent again (G11).
//!
//! The journal holds ids and hashes only: no app id, no plist, no UDID.

use std::fmt;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::apply::{ApplyConfig, FailKind, Outcome, PinStatus, Recovery};
use crate::layout::GridDigest;
use crate::raw::ContentDigest;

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
            Self::Failed,
            Self::Aborted,
        ]
        .into_iter()
        .find(|e| e.word() == s)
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
pub enum Record {
    /// Written and synced before the write leaves the host.
    Intent {
        kind: WriteKind,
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
    },
    End(Ended),
}

const MAGIC: &str = "tidy-journal-3";

impl Record {
    /// One line: the record, a space, `#`, 16 hex digits of the SHA-256 of what precedes them,
    /// and a newline.
    pub fn encode(&self) -> String {
        let body = match self {
            Self::Intent {
                kind,
                backup,
                payload,
                before,
                target,
                grid,
                pins_only,
            } => format!(
                "{MAGIC} intent {} {} {} {} {} {} {}",
                kind.word(),
                backup.as_str(),
                hex(payload),
                before.to_hex(),
                target.to_hex(),
                grid.to_hex(),
                u8::from(*pins_only)
            ),
            Self::End(e) => format!("{MAGIC} end {}", e.word()),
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
                backup,
                payload,
                before,
                target,
                grid,
                pins,
            ] if *m == MAGIC => Some(Self::Intent {
                kind: match *kind {
                    "apply" => WriteKind::Apply,
                    "restore" => WriteKind::Restore,
                    _ => return None,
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
            }),
            [m, "end", e] if *m == MAGIC => Ended::parse(e).map(Self::End),
            _ => None,
        }
    }
}

/// `next` may follow the record `prev` (`None`: the journal is new).
fn follows(prev: Option<&Record>, next: &Record) -> bool {
    matches!(
        (prev, next),
        (None, Record::Intent { .. }) | (Some(Record::Intent { .. }), Record::End(_))
    )
}

/// `first` may start a new journal: it is an intent.
pub fn begins_journal(first: &Record) -> Result<(), JournalError> {
    if follows(None, first) {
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
/// intent: a journal is published with it, so one without it is [`JournalError::Corrupt`] at
/// line 1, never empty. A later last line with no newline is a write a crash cut short and is
/// left out.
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
        let rec = Record::parse_body(body).ok_or(JournalError::Corrupt(n))?;
        if !follows(out.last(), &rec) {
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
    if !follows(records.last(), next) {
        return Err(JournalError::OutOfOrder);
    }
    Ok(whole_len(bytes))
}

/// An apply whose journal has an intent and no end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub kind: WriteKind,
    pub backup: BackupId,
    pub before: ContentDigest,
    pub target: ContentDigest,
    pub grid: GridDigest,
    pub pins_only: bool,
}

/// The pending apply of `records`, or `None` when it ended or never wrote an intent (nothing
/// left the host).
pub fn pending(records: &[Record]) -> Option<Pending> {
    let Some(Record::Intent {
        kind,
        backup,
        before,
        target,
        grid,
        pins_only,
        ..
    }) = records.first()
    else {
        return None;
    };
    if matches!(records.last(), Some(Record::End(_))) {
        return None;
    }
    Some(Pending {
        kind: *kind,
        backup: backup.clone(),
        before: *before,
        target: *target,
        grid: *grid,
        pins_only: *pins_only,
    })
}

/// What the engine saw on the phone while it closed a pending apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    /// A read of the window failed, or a reply did not decode.
    Unreadable,
    /// Another phone answered (P28).
    OtherDevice,
    /// Every read of the settle window, oldest first.
    Phone(Vec<PhoneRead>),
}

/// One read of the phone during recovery: the content of the reply and the grid it was read on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhoneRead {
    pub content: ContentDigest,
    pub grid: GridDigest,
}

/// The outcome of closing `p`, and whether to write it as the journal's end. `false` keeps the
/// apply pending (the phone did not answer, another phone did, or the window is short), so a
/// later recovery reads again. Never a write: an apply cut short is never sent again (G11), and
/// a phone in a third state is left for a human.
///
/// The evidence is raw content on the approved grid, never a canonical fingerprint. A read on
/// another grid is a third state, as a readback calls it a mismatch.
///
/// - the last read has the target's content exactly: `Verified` (a Restore: `Restored`);
/// - every read of a complete settle window (`cfg.readbacks` reads, as after a send) has the
///   content of the state before: `NotApplied`. A shorter window keeps the apply pending: a
///   write that landed may show late (P24);
/// - a pin-only change whose every read of a complete window shows either: `PinsUnknown`, a read
///   cannot tell (G13);
/// - anything else: `RecoveryRequired`, for a human.
pub fn reconcile(p: &Pending, seen: &Observed, cfg: &ApplyConfig) -> (Outcome, bool) {
    let reads = match seen {
        Observed::Unreadable => {
            return (
                Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)),
                false,
            );
        }
        Observed::OtherDevice => return (Outcome::Failed(FailKind::DeviceChanged), false),
        Observed::Phone(reads) => reads,
    };
    let open = (
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)),
        false,
    );
    let Some(last) = reads.last() else {
        return open;
    };
    let complete = reads.len() >= usize::from(cfg.readbacks.max(1));
    let holds = |r: &PhoneRead, content: ContentDigest| r.grid == p.grid && r.content == content;
    let changed = Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed));
    let outcome = if p.pins_only {
        // Before and target look the same: the read cannot tell whether the pins landed (G13).
        if !reads
            .iter()
            .all(|r| holds(r, p.target) || holds(r, p.before))
        {
            changed
        } else if complete {
            Outcome::Failed(FailKind::PinsUnknown)
        } else {
            return open;
        }
    } else if holds(last, p.target) {
        let (tolerated, unverified, pins) = (Vec::new(), Vec::new(), PinStatus::Unknown);
        match p.kind {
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
    } else if reads.iter().all(|r| holds(r, p.before)) {
        if !complete {
            return open;
        }
        Outcome::NotApplied
    } else {
        changed
    };
    (outcome, true)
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
            backup: BackupId::parse("icon-state-000000000001000.plist").unwrap(),
            payload: [7; 32],
            before: d(1),
            target: d(2),
            grid: g(5),
            pins_only,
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
                let r = vec![intent_of(kind, true), Record::End(e)];
                assert_eq!(decode_journal(&text(&r)).unwrap(), r);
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
        let all = text(&[intent(false), Record::End(Ended::Verified)]);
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
        ] {
            assert!(decode_journal(&text(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_rollback_line_of_the_first_format_is_corrupt() {
        let body = format!("tidy-journal-1 rollback {}", hex(&[1; 32]));
        let line = format!("{body} #{}\n", sum(&body));
        let mut bytes = intent(false).encode().into_bytes();
        bytes.extend_from_slice(line.as_bytes());
        assert_eq!(decode_journal(&bytes), Err(JournalError::Corrupt(2)));
    }

    /// An intent of the second format has no grid: it does not decode, so its apply stays
    /// blocked for a human rather than closing on evidence it lacks.
    #[test]
    fn an_intent_of_the_second_format_is_corrupt() {
        let body = format!(
            "tidy-journal-2 intent apply b {} {} {} 0",
            hex(&[7; 32]),
            hex(&[1; 32]),
            hex(&[2; 32])
        );
        let line = format!("{body} #{}\n", sum(&body));
        assert_eq!(
            decode_journal(line.as_bytes()),
            Err(JournalError::Corrupt(1))
        );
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
            backup: BackupId::parse("b").unwrap(),
            before: d(1),
            target: d(2),
            grid: g(5),
            pins_only,
        }
    }

    fn reads(r: &[u8]) -> Observed {
        Observed::Phone(
            r.iter()
                .map(|n| PhoneRead {
                    content: d(*n),
                    grid: g(5),
                })
                .collect(),
        )
    }

    fn rec(p: &Pending, seen: &Observed) -> (Outcome, bool) {
        reconcile(p, seen, &cfg())
    }

    const CHANGED: Outcome = Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed));

    #[test]
    fn reconcile_needs_exact_content_for_the_target() {
        let w = pend(WriteKind::Apply, false);
        assert!(matches!(
            rec(&w, &reads(&[2])),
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
        assert_eq!(rec(&w, &reads(&[9])), (CHANGED, true));
        // The target, then something else: someone edited the phone after the write landed.
        assert_eq!(rec(&w, &reads(&[2, 9])).0, CHANGED);
        assert_eq!(rec(&w, &reads(&[2, 1])).0, CHANGED);
        let r = pend(WriteKind::Restore, false);
        assert!(matches!(rec(&r, &reads(&[2])).0, Outcome::Restored { .. }));
        assert_eq!(rec(&r, &reads(&[9])).0, CHANGED);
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
        let on = |grid: u8, ns: &[u8]| {
            Observed::Phone(
                ns.iter()
                    .map(|n| PhoneRead {
                        content: d(*n),
                        grid: g(grid),
                    })
                    .collect(),
            )
        };
        for kind in [WriteKind::Apply, WriteKind::Restore] {
            let w = pend(kind, false);
            assert_eq!(rec(&w, &on(6, &[2])), (CHANGED, true), "{kind:?}");
            assert_eq!(rec(&w, &on(6, &[1, 1, 1])), (CHANGED, true), "{kind:?}");
            let p = pend(kind, true);
            assert_eq!(rec(&p, &on(6, &[1, 1, 1])), (CHANGED, true), "{kind:?}");
        }
        // One read on another grid in the window rules out `NotApplied`.
        let mut mixed = vec![PhoneRead {
            content: d(1),
            grid: g(6),
        }];
        mixed.extend(
            [PhoneRead {
                content: d(1),
                grid: g(5),
            }; 2],
        );
        let w = pend(WriteKind::Apply, false);
        assert_eq!(rec(&w, &Observed::Phone(mixed)).0, CHANGED);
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
