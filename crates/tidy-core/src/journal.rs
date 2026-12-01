//! The apply journal (O§7, C§7): what one apply wrote down before each step that leaves the host,
//! and how an apply that a crash cut short is closed again.
//!
//! One journal per apply, one record per line, appended and synced by the engine. Each line ends
//! with a checksum of the line, so a record is either whole and valid or not there:
//!
//! - a last line with no newline is a write the crash cut short. It is left out: its step never
//!   began, because the engine only acts on a record once it is synced;
//! - any other line that does not check, parse, or follow the order below is
//!   [`JournalError::Corrupt`]. The apply cannot be closed from it, so writes stay blocked until a
//!   human looks.
//!
//! Order: [`Record::Intent`] first, before the write leaves the host; [`Record::RollbackIntent`]
//! at most once, before the rollback leaves; [`Record::End`] last. A journal with an intent and no
//! end is [`Pending`].
//!
//! Recovery never trusts the journal for the phone's state, and never writes: [`reconcile`]
//! reads what the engine saw on the phone and names the outcome. A phone that holds neither the
//! state before nor the target is a [`FailKind::RecoveryRequired`]: a human restores through the
//! approval path. An uncertain rollback gets no second send (G11).
//!
//! The journal holds ids, hashes and fingerprints only: no app id, no plist, no UDID (the UDID is
//! the directory the engine keeps it in).

use std::fmt;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::apply::{FailKind, Outcome, PinStatus, Recovery};
use crate::canon::Fingerprint;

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
            Outcome::Restored => Self::Restored,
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

/// One journal line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    /// Written and synced before the write leaves the host.
    Intent {
        backup: BackupId,
        /// SHA-256 of the framed request.
        payload: [u8; 32],
        /// The phone right before the write.
        before: Fingerprint,
        /// The draft the write sends.
        target: Fingerprint,
        /// Before and target have one canonical form: only pins change (G13).
        pins_only: bool,
    },
    /// Written and synced before the rollback leaves the host.
    RollbackIntent {
        payload: [u8; 32],
    },
    End(Ended),
}

const MAGIC: &str = "tidy-journal-1";

impl Record {
    /// One line: the record, a space, `#`, 16 hex digits of the SHA-256 of what precedes them,
    /// and a newline.
    pub fn encode(&self) -> String {
        let body = match self {
            Self::Intent {
                backup,
                payload,
                before,
                target,
                pins_only,
            } => format!(
                "{MAGIC} intent {backup} {} {} {} {}",
                hex(payload),
                before.to_hex(),
                target.to_hex(),
                u8::from(*pins_only)
            ),
            Self::RollbackIntent { payload } => format!("{MAGIC} rollback {}", hex(payload)),
            Self::End(e) => format!("{MAGIC} end {}", e.word()),
        };
        format!("{body} #{}\n", sum(&body))
    }

    fn parse_body(body: &str) -> Option<Self> {
        let words: Vec<&str> = body.split(' ').collect();
        match words.as_slice() {
            [m, "intent", backup, payload, before, target, pins] if *m == MAGIC => {
                Some(Self::Intent {
                    backup: BackupId::parse(backup).ok()?,
                    payload: hex32(payload)?,
                    before: Fingerprint::from_hex(before)?,
                    target: Fingerprint::from_hex(target)?,
                    pins_only: match *pins {
                        "0" => false,
                        "1" => true,
                        _ => return None,
                    },
                })
            }
            [m, "rollback", payload] if *m == MAGIC => Some(Self::RollbackIntent {
                payload: hex32(payload)?,
            }),
            [m, "end", e] if *m == MAGIC => Ended::parse(e).map(Self::End),
            _ => None,
        }
    }
}

/// The journal cannot be read as a record of one apply. Writes stay blocked: no one knows what
/// left the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum JournalError {
    /// Line `n` (from 1) is whole but does not check or parse, or the records are out of order.
    #[error("journal line {0} is corrupt")]
    Corrupt(usize),
}

/// Every whole record of a journal, in order. A last line with no newline is a write a crash cut
/// short and is left out.
pub fn decode_journal(bytes: &[u8]) -> Result<Vec<Record>, JournalError> {
    let mut out = Vec::new();
    let whole = match bytes.iter().rposition(|&b| b == b'\n') {
        Some(end) => &bytes[..=end],
        None => return Ok(out),
    };
    let lines: Vec<&[u8]> = whole[..whole.len() - 1].split(|&b| b == b'\n').collect();
    for (i, line) in lines.into_iter().enumerate() {
        let n = i + 1;
        let line = std::str::from_utf8(line).map_err(|_| JournalError::Corrupt(n))?;
        let (body, check) = line.rsplit_once(" #").ok_or(JournalError::Corrupt(n))?;
        if check != sum(body) {
            return Err(JournalError::Corrupt(n));
        }
        let rec = Record::parse_body(body).ok_or(JournalError::Corrupt(n))?;
        let in_order = matches!(
            (&rec, out.last()),
            (Record::Intent { .. }, None)
                | (Record::RollbackIntent { .. }, Some(Record::Intent { .. }))
                | (
                    Record::End(_),
                    Some(Record::Intent { .. } | Record::RollbackIntent { .. })
                )
        );
        if !in_order {
            return Err(JournalError::Corrupt(n));
        }
        out.push(rec);
    }
    Ok(out)
}

/// An apply whose journal has an intent and no end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub backup: BackupId,
    pub before: Fingerprint,
    pub target: Fingerprint,
    pub pins_only: bool,
    /// A rollback intent was written: a rollback may have left the host.
    pub rollback: bool,
}

/// The pending apply of `records`, or `None` when it ended or never wrote an intent (nothing
/// left the host).
pub fn pending(records: &[Record]) -> Option<Pending> {
    let Some(Record::Intent {
        backup,
        before,
        target,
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
        backup: backup.clone(),
        before: *before,
        target: *target,
        pins_only: *pins_only,
        rollback: records
            .iter()
            .any(|r| matches!(r, Record::RollbackIntent { .. })),
    })
}

/// What the engine saw on the phone while it closed a pending apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    /// The phone did not answer, or its reply did not decode.
    Unreadable,
    /// Another phone answered (P28).
    OtherDevice,
    Phone {
        /// The reply has exactly the bytes of the backup.
        same_bytes_as_backup: bool,
        /// The canonical form of the reply.
        canon: Fingerprint,
    },
}

/// The outcome of closing `p`, and whether to write it as the journal's end. `false` keeps the
/// apply pending (the phone did not answer, or another phone did), so a later recovery reads
/// again. Never a write: an apply cut short is never sent again (G11), and a phone in a third
/// state is left for a human.
pub fn reconcile(p: &Pending, seen: &Observed) -> (Outcome, bool) {
    let (same_bytes, canon) = match seen {
        Observed::Unreadable => {
            return (
                Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)),
                false,
            );
        }
        Observed::OtherDevice => return (Outcome::Failed(FailKind::DeviceChanged), false),
        Observed::Phone {
            same_bytes_as_backup,
            canon,
        } => (*same_bytes_as_backup, *canon),
    };
    let before = same_bytes || canon == p.before;
    let outcome = if p.rollback && before {
        Outcome::Restored
    } else if p.rollback {
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
    } else if p.pins_only {
        // Before and target look the same: the read cannot tell whether the pins landed (G13).
        Outcome::Failed(FailKind::PinsUnknown)
    } else if canon == p.target {
        Outcome::Verified {
            tolerated: Vec::new(),
            unverified: Vec::new(),
            pins: PinStatus::Unknown,
        }
    } else if before {
        Outcome::NotApplied
    } else {
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
    };
    (outcome, true)
}

fn sum(body: &str) -> String {
    hex(&Sha256::digest(body.as_bytes()).into())[..16].to_owned()
}

fn hex(b: &[u8; 32]) -> String {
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

    fn fp(n: u8) -> Fingerprint {
        Fingerprint::from_hex(&hex(&[n; 32])).unwrap()
    }

    fn intent(pins_only: bool) -> Record {
        Record::Intent {
            backup: BackupId::parse("icon-state-000000000001000.plist").unwrap(),
            payload: [7; 32],
            before: fp(1),
            target: fp(2),
            pins_only,
        }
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
        let all = vec![
            intent(true),
            Record::RollbackIntent { payload: [9; 32] },
            Record::End(Ended::Restored),
        ];
        assert_eq!(decode_journal(&text(&all)).unwrap(), all);
        for e in [
            Ended::Verified,
            Ended::AlreadyApplied,
            Ended::NotApplied,
            Ended::Failed,
            Ended::Aborted,
        ] {
            let r = vec![intent(false), Record::End(e)];
            assert_eq!(decode_journal(&text(&r)).unwrap(), r);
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
        for cut in 0..first {
            assert_eq!(decode_journal(&all[..cut]).unwrap(), vec![], "cut at {cut}");
        }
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
            vec![Record::RollbackIntent { payload: [1; 32] }],
            vec![intent(false), intent(false)],
            vec![
                intent(false),
                Record::End(Ended::Failed),
                Record::End(Ended::Failed),
            ],
            vec![
                intent(false),
                Record::RollbackIntent { payload: [1; 32] },
                Record::RollbackIntent { payload: [1; 32] },
            ],
        ] {
            assert!(decode_journal(&text(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn pending_needs_an_intent_and_no_end() {
        assert_eq!(pending(&[]), None);
        assert_eq!(pending(&[intent(false), Record::End(Ended::Aborted)]), None);
        let p = pending(&[intent(false)]).unwrap();
        assert!(!p.rollback);
        let p = pending(&[intent(false), Record::RollbackIntent { payload: [0; 32] }]).unwrap();
        assert!(p.rollback);
    }

    fn pend(pins_only: bool, rollback: bool) -> Pending {
        Pending {
            backup: BackupId::parse("b").unwrap(),
            before: fp(1),
            target: fp(2),
            pins_only,
            rollback,
        }
    }

    fn phone(same: bool, canon: u8) -> Observed {
        Observed::Phone {
            same_bytes_as_backup: same,
            canon: fp(canon),
        }
    }

    #[test]
    fn reconcile_names_target_before_or_a_human() {
        let w = pend(false, false);
        assert!(matches!(
            reconcile(&w, &phone(false, 2)).0,
            Outcome::Verified { .. }
        ));
        assert_eq!(reconcile(&w, &phone(false, 1)).0, Outcome::NotApplied);
        assert_eq!(reconcile(&w, &phone(true, 9)).0, Outcome::NotApplied);
        assert_eq!(
            reconcile(&w, &phone(false, 9)),
            (
                Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed)),
                true
            )
        );
        let r = pend(false, true);
        assert_eq!(reconcile(&r, &phone(false, 1)).0, Outcome::Restored);
        assert_eq!(
            reconcile(&r, &phone(false, 2)).0,
            Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
        );
        assert_eq!(
            reconcile(&pend(true, false), &phone(false, 2)).0,
            Outcome::Failed(FailKind::PinsUnknown)
        );
    }

    #[test]
    fn reconcile_keeps_the_apply_open_when_the_phone_cannot_tell() {
        for seen in [Observed::Unreadable, Observed::OtherDevice] {
            assert!(!reconcile(&pend(false, false), &seen).1, "{seen:?}");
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
