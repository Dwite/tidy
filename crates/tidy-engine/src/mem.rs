//! In-memory stores, for tests. Clones share one state, so a test can drop a runner (a crash)
//! and start another on what it left. Journals and pin books are kept as the same text the file
//! store writes, and follow the same rules (an exclusive `begin`, a torn tail cut off before an
//! `append`), so their decoders run too.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tidy_core::{PinBook, Record, Udid, append_point, begins_journal, decode_journal};

use crate::store::{ApplyId, Journals, Locks, PinLedger, StoreError, WriteLock, confirm};

#[derive(Default)]
struct State {
    locks: HashSet<String>,
    journals: BTreeMap<(String, ApplyId), Vec<u8>>,
    pins: BTreeMap<String, String>,
}

/// All three stores in memory. See the module docs. `Debug` shows counts only: the keys are
/// UDIDs and the pin books hold app ids.
#[derive(Clone, Default)]
pub struct MemStore(Arc<Mutex<State>>);

impl fmt::Debug for MemStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = self.state();
        write!(
            f,
            "MemStore {{ locks: {}, journals: {}, pin books: {} }}",
            s.locks.len(),
            s.journals.len(),
            s.pins.len()
        )
    }
}

/// The key a phone is kept under in memory: its UDID in lowercase. Never on disk.
fn phone_key(udid: &Udid) -> String {
    udid.as_str().to_ascii_lowercase()
}

impl MemStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The text of the pin book of `udid`, for a test that corrupts it.
    pub fn pins_text(&self, udid: &Udid) -> Option<String> {
        self.state().pins.get(&phone_key(udid)).cloned()
    }

    pub fn set_pins_text(&self, udid: &Udid, text: &str) {
        self.state().pins.insert(phone_key(udid), text.to_owned());
    }

    /// The raw bytes of one journal, for a test that tears or corrupts it.
    pub fn journal_bytes(&self, udid: &Udid, apply: &ApplyId) -> Option<Vec<u8>> {
        self.state()
            .journals
            .get(&(phone_key(udid), apply.clone()))
            .cloned()
    }

    pub fn set_journal_bytes(&self, udid: &Udid, apply: &ApplyId, bytes: Vec<u8>) {
        self.state()
            .journals
            .insert((phone_key(udid), apply.clone()), bytes);
    }
}

struct Held {
    store: MemStore,
    key: String,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.store.state().locks.remove(&self.key);
    }
}

impl Locks for MemStore {
    fn try_lock(&self, udid: &Udid) -> Result<Option<WriteLock>, StoreError> {
        let key = phone_key(udid);
        if !self.state().locks.insert(key.clone()) {
            return Ok(None);
        }
        Ok(Some(WriteLock::new(Held {
            store: self.clone(),
            key,
        })))
    }
}

impl Journals for MemStore {
    fn begin(&self, udid: &Udid, apply: &ApplyId, record: &Record) -> Result<(), StoreError> {
        begins_journal(record)?;
        let mut s = self.state();
        let key = (phone_key(udid), apply.clone());
        if s.journals.contains_key(&key) {
            return Err(StoreError::Exists);
        }
        let bytes = record.encode().into_bytes();
        confirm(&bytes, record)?;
        s.journals.insert(key, bytes);
        Ok(())
    }

    fn append(&self, udid: &Udid, apply: &ApplyId, record: &Record) -> Result<(), StoreError> {
        let mut s = self.state();
        let bytes = s
            .journals
            .get_mut(&(phone_key(udid), apply.clone()))
            .ok_or(StoreError::Io(std::io::ErrorKind::NotFound))?;
        let at = append_point(bytes, record)?;
        bytes.truncate(at);
        bytes.extend_from_slice(record.encode().as_bytes());
        confirm(bytes, record)
    }

    fn records(&self, udid: &Udid, apply: &ApplyId) -> Result<Vec<Record>, StoreError> {
        match self.journal_bytes(udid, apply) {
            Some(bytes) => Ok(decode_journal(&bytes)?),
            None => Ok(Vec::new()),
        }
    }

    fn applies(&self, udid: &Udid) -> Result<Vec<ApplyId>, StoreError> {
        let key = phone_key(udid);
        Ok(self
            .state()
            .journals
            .keys()
            .filter(|(k, _)| *k == key)
            .map(|(_, a)| a.clone())
            .collect())
    }
}

impl PinLedger for MemStore {
    fn load(&self, udid: &Udid) -> Result<PinBook, StoreError> {
        match self.pins_text(udid) {
            Some(text) => Ok(PinBook::decode(udid, &text)?),
            None => Ok(PinBook::new(udid.clone())),
        }
    }

    fn save(&self, book: &PinBook) -> Result<(), StoreError> {
        self.set_pins_text(book.udid(), &book.encode());
        Ok(())
    }
}
