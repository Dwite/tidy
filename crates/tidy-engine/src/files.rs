//! The file stores: `<root>/<udid>/write.lock`, `<root>/<udid>/journal/<apply>.log` and
//! `<root>/<udid>/pins.ledger`. The UDID directory name is lowercase, so one phone has one lock
//! whatever case a transport reports.
//!
//! - The lock is an OS advisory lock on `write.lock` (`File::try_lock`). The OS drops it when
//!   the process dies.
//! - A journal line is appended and synced before `append` returns. A new journal also syncs
//!   its directory, so the file survives a crash.
//! - The pin book goes to a new temp file, synced, then renamed over the old one.
//!
//! On Unix every directory is `0700` and every file `0600`: the pin book holds app ids. Other
//! targets get the platform's defaults (tidy ships on macOS).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use tidy_core::{PinBook, Record, Udid, decode_journal};

use crate::store::{ApplyId, Journals, Locks, PinLedger, StoreError, WriteLock, phone_key};

/// No store file is larger. A bigger one is not ours.
const MAX_FILE: u64 = 1 << 20;

/// All three stores under one directory. See the module docs.
#[derive(Clone, Debug)]
pub struct FileStore {
    root: PathBuf,
}

impl FileStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn phone(&self, udid: &Udid) -> PathBuf {
        // `Udid` allows only hex digits and dashes, so this stays under `root`.
        self.root.join(phone_key(udid))
    }

    fn journal_dir(&self, udid: &Udid) -> PathBuf {
        self.phone(udid).join("journal")
    }
}

fn private_dir(path: &Path) -> io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(path)
}

fn private_options() -> OpenOptions {
    let mut o = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o
}

/// Make a new or renamed name in `dir` durable. Windows has no directory handle to sync.
fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// The bytes of `path`, `None` when it does not exist. The size is checked before the read.
fn read_capped(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if f.metadata()?.len() > MAX_FILE {
        return Err(StoreError::TooLarge);
    }
    let mut out = Vec::new();
    Read::by_ref(&mut f)
        .take(MAX_FILE + 1)
        .read_to_end(&mut out)?;
    if out.len() as u64 > MAX_FILE {
        return Err(StoreError::TooLarge);
    }
    Ok(Some(out))
}

impl Locks for FileStore {
    fn try_lock(&self, udid: &Udid) -> Result<Option<WriteLock>, StoreError> {
        let dir = self.phone(udid);
        private_dir(&dir)?;
        let file = private_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("write.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(WriteLock::new(file))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

impl Journals for FileStore {
    fn append(&self, udid: &Udid, apply: &ApplyId, record: &Record) -> Result<(), StoreError> {
        let dir = self.journal_dir(udid);
        private_dir(&dir)?;
        let path = dir.join(format!("{apply}.log"));
        let new = !path.exists();
        let mut f = private_options().append(true).create(true).open(&path)?;
        f.write_all(record.encode().as_bytes())?;
        f.sync_all()?;
        if new {
            sync_dir(&dir)?;
        }
        Ok(())
    }

    fn records(&self, udid: &Udid, apply: &ApplyId) -> Result<Vec<Record>, StoreError> {
        let path = self.journal_dir(udid).join(format!("{apply}.log"));
        match read_capped(&path)? {
            Some(bytes) => Ok(decode_journal(&bytes)?),
            None => Ok(Vec::new()),
        }
    }

    fn applies(&self, udid: &Udid) -> Result<Vec<ApplyId>, StoreError> {
        let entries = match std::fs::read_dir(self.journal_dir(udid)) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            let id = name
                .to_str()
                .and_then(|n| n.strip_suffix(".log"))
                .and_then(|n| ApplyId::parse(n).ok());
            out.extend(id);
        }
        out.sort();
        Ok(out)
    }
}

impl PinLedger for FileStore {
    fn load(&self, udid: &Udid) -> Result<PinBook, StoreError> {
        match read_capped(&self.phone(udid).join("pins.ledger"))? {
            Some(bytes) => {
                let text = String::from_utf8(bytes)
                    .map_err(|_| StoreError::Pins(tidy_core::PinBookError::Corrupt))?;
                Ok(PinBook::decode(udid, &text)?)
            }
            None => Ok(PinBook::new(udid.clone())),
        }
    }

    fn save(&self, book: &PinBook) -> Result<(), StoreError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = self.phone(book.udid());
        private_dir(&dir)?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".pins-{}-{n}.tmp", std::process::id()));
        let written = (|| {
            let mut f = private_options().write(true).create_new(true).open(&tmp)?;
            f.write_all(book.encode().as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, dir.join("pins.ledger"))
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written?;
        sync_dir(&dir)?;
        Ok(())
    }
}
