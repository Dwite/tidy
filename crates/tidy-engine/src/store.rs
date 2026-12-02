//! The store traits and their shared types.

use std::fmt;
use std::sync::Arc;

use tidy_core::{JournalError, PinBook, PinBookError, Record, Udid};

/// The name of one apply: its journal's file name, without the extension.
///
/// 1 to 64 lowercase ASCII letters, digits and `-`.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ApplyId(Arc<str>);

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

/// A store call failed. `Display` and `Debug` print fixed text and the I/O error kind: no path,
/// no UDID.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    #[error("store I/O failed: {0:?}")]
    Io(std::io::ErrorKind),
    #[error(transparent)]
    Journal(#[from] JournalError),
    /// A journal of this apply exists already: an apply id is used once.
    #[error("the apply already has a journal")]
    Exists,
    /// The record did not read back as the journal's last record after its sync.
    #[error("the journal did not read back")]
    Unconfirmed,
    #[error(transparent)]
    Pins(#[from] PinBookError),
    /// A file is larger than any the store writes.
    #[error("a store file is too large")]
    TooLarge,
    /// The root's device key does not check: a changed byte, a short or long file.
    #[error("the store's device key is damaged")]
    BadKey,
    /// The root holds a phone's directory but no device key. A new key would name every phone
    /// anew and hide its journals and its lock, so the store refuses: a human looks.
    #[error("the store's device key is missing")]
    MissingKey,
    /// The configured root no longer resolves to the directory this store opened.
    #[error("the store root changed after it was opened")]
    RootChanged,
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.kind())
    }
}

/// The write lock of one phone. Dropping it releases the lock.
pub struct WriteLock {
    _held: Box<dyn Send + Sync>,
}

impl WriteLock {
    pub(crate) fn new(held: impl Send + Sync + 'static) -> Self {
        Self {
            _held: Box::new(held),
        }
    }
}

impl fmt::Debug for WriteLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WriteLock")
    }
}

/// One writer per phone (P27). UDIDs compare without case, as [`Udid::same_device`] does.
pub trait Locks: Send + Sync {
    /// The lock of `udid`, or `None` when another holder has it. Never waits.
    fn try_lock(&self, udid: &Udid) -> Result<Option<WriteLock>, StoreError>;
}

/// The journals of every apply, per phone. The caller holds the phone's write lock.
pub trait Journals: Send + Sync {
    /// Start the journal of `apply` with its first record, the intent, and make it durable
    /// before returning. Exclusive: [`StoreError::Exists`] when `apply` has a journal, so a
    /// reused apply id never sends on another apply's journal.
    fn begin(&self, udid: &Udid, apply: &ApplyId, record: &Record) -> Result<(), StoreError>;

    /// Append one record to the journal `begin` started, and make it durable before returning.
    /// A torn last line (a crash cut it short) is cut off first, so the record starts a line of
    /// its own ([`tidy_core::append_point`]). The journal is read back to confirm the record is
    /// its last one.
    fn append(&self, udid: &Udid, apply: &ApplyId, record: &Record) -> Result<(), StoreError>;

    /// Every whole record of one journal, in order. A journal that does not exist has none.
    fn records(&self, udid: &Udid, apply: &ApplyId) -> Result<Vec<Record>, StoreError>;

    /// Every apply of `udid` that has a journal, sorted.
    fn applies(&self, udid: &Udid) -> Result<Vec<ApplyId>, StoreError>;
}

/// The pin book of each phone (G12).
pub trait PinLedger: Send + Sync {
    /// The book of `udid`. No book yet is an empty book. A book that does not check is an
    /// error: writes stay blocked until a human repairs it.
    fn load(&self, udid: &Udid) -> Result<PinBook, StoreError>;

    /// Replace the book of its phone, atomically: a crash leaves the old book or the new one.
    fn save(&self, book: &PinBook) -> Result<(), StoreError>;
}

/// Whether `bytes` now end with `record` as their last whole record.
pub(crate) fn confirm(bytes: &[u8], record: &Record) -> Result<(), StoreError> {
    let records = tidy_core::decode_journal(bytes)?;
    if records.last() == Some(record) && bytes.ends_with(record.encode().as_bytes()) {
        Ok(())
    } else {
        Err(StoreError::Unconfirmed)
    }
}
