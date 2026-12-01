//! The file stores, under one root:
//!
//! - `<root>/device-key`: 32 random bytes, made once per root. A phone's directory is named by
//!   the first 32 hex digits of SHA-256 over a fixed label, this key and the UDID in lowercase.
//!   So no path holds a UDID, one phone has one directory whatever case a transport reports,
//!   and a name says nothing outside its root.
//! - `<root>/<phone>/write.lock`: an OS advisory lock (`File::try_lock`). The OS drops it when
//!   the process dies.
//! - `<root>/<phone>/journal/<apply>.log`: `begin` creates it exclusively with the intent;
//!   `append` cuts a torn last line off, appends, syncs and reads it back.
//! - `<root>/<phone>/pins.ledger`: a new temp file, synced, then renamed over the old one.
//!
//! Durability. On Unix a record is synced (`fsync`) before `begin` or `append` returns, and so is
//! every directory that holds a name the call made: the parent of each new directory, the
//! journal directory after a new journal, the phone's directory after the pin book's rename. On
//! Windows a file's own data is flushed (`sync_all` is `FlushFileBuffers`), but no directory is:
//! after a power loss a new journal, directory or pin book name may be missing even though the
//! call returned. That is weaker than on Unix: an intent can be lost, and with it the block on new
//! writes. tidy ships writes on macOS only, and Windows builds keep it compiling and tested.
//!
//! On Unix every directory is `0700` and every file `0600`: the pin book holds app ids. Other
//! targets get the platform's defaults.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use tidy_core::{PinBook, Record, Udid, append_point, decode_journal};

use crate::store::{ApplyId, Journals, Locks, PinLedger, StoreError, WriteLock, confirm};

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

    /// The directory of `udid`: an opaque name, see the module docs.
    fn phone(&self, udid: &Udid) -> Result<PathBuf, StoreError> {
        let key = device_key(&self.root)?;
        let mut h = Sha256::new();
        h.update(b"tidy-device-dir-1\0");
        h.update(key);
        h.update(udid.as_str().to_ascii_lowercase().as_bytes());
        let name = h.finalize()[..16]
            .iter()
            .fold(String::with_capacity(32), |mut s, b| {
                use std::fmt::Write;
                let _ = write!(s, "{b:02x}");
                s
            });
        Ok(self.root.join(name))
    }

    fn journal_dir(&self, udid: &Udid) -> Result<PathBuf, StoreError> {
        Ok(self.phone(udid)?.join("journal"))
    }

    fn journal_path(&self, udid: &Udid, apply: &ApplyId) -> Result<PathBuf, StoreError> {
        Ok(self
            .journal_dir(udid)?
            .join(format!("{}.log", apply.as_str())))
    }
}

/// The key of `root`, made on first use. Two processes that make it at once agree: the key goes
/// to a temp file first and is linked to its name only if no key is there.
fn device_key(root: &Path) -> Result<[u8; 32], StoreError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = root.join("device-key");
    if let Some(bytes) = read_capped(&path)? {
        return bytes.try_into().map_err(|_| StoreError::BadKey);
    }
    private_dirs(root)?;
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|_| StoreError::Io(io::ErrorKind::Other))?;
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = root.join(format!(".device-key-{}-{n}.tmp", std::process::id()));
    let made = (|| {
        let mut f = private_options().write(true).create_new(true).open(&tmp)?;
        f.write_all(&key)?;
        f.sync_all()?;
        match std::fs::hard_link(&tmp, &path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
            _ => Ok(()),
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    made?;
    #[cfg(unix)]
    sync_dir(root)?;
    // Another process may have linked its key first: the one on disk counts.
    let bytes = read_capped(&path)?.ok_or(StoreError::BadKey)?;
    bytes.try_into().map_err(|_| StoreError::BadKey)
}

#[cfg(unix)]
fn dir_builder() -> DirBuilder {
    let mut b = DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b
}

#[cfg(not(unix))]
fn dir_builder() -> DirBuilder {
    DirBuilder::new()
}

#[cfg(unix)]
fn private_options() -> OpenOptions {
    let mut o = OpenOptions::new();
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o
}

#[cfg(not(unix))]
fn private_options() -> OpenOptions {
    OpenOptions::new()
}

/// Make `dir` and every missing parent, one at a time, each private. On Unix the parent of each
/// new directory is synced, so the new name survives a crash.
fn private_dirs(dir: &Path) -> io::Result<()> {
    let mut missing = Vec::new();
    let mut at = dir;
    loop {
        match std::fs::metadata(at) {
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                missing.push(at);
                match at.parent() {
                    Some(p) if !p.as_os_str().is_empty() => at = p,
                    _ => break,
                }
            }
            Err(e) => return Err(e),
        }
    }
    for d in missing.into_iter().rev() {
        match dir_builder().create(d) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        #[cfg(unix)]
        sync_dir(
            d.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
    }
    Ok(())
}

/// Make the names in `dir` durable: a new file, a new directory, a rename. See the module docs
/// for Windows.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// The rest of `f` from where it is, capped: the size is checked before the read.
fn read_all(f: &mut File) -> Result<Vec<u8>, StoreError> {
    if f.metadata()?.len() > MAX_FILE {
        return Err(StoreError::TooLarge);
    }
    let mut out = Vec::new();
    Read::by_ref(f).take(MAX_FILE + 1).read_to_end(&mut out)?;
    if out.len() as u64 > MAX_FILE {
        return Err(StoreError::TooLarge);
    }
    Ok(out)
}

/// The bytes of `path`, `None` when it does not exist.
fn read_capped(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
    match File::open(path) {
        Ok(mut f) => read_all(&mut f).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl Locks for FileStore {
    fn try_lock(&self, udid: &Udid) -> Result<Option<WriteLock>, StoreError> {
        let dir = self.phone(udid)?;
        private_dirs(&dir)?;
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
    fn begin(&self, udid: &Udid, apply: &ApplyId, record: &Record) -> Result<(), StoreError> {
        append_point(&[], record)?;
        let dir = self.journal_dir(udid)?;
        private_dirs(&dir)?;
        let path = dir.join(format!("{}.log", apply.as_str()));
        let mut f = match private_options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(StoreError::Exists),
            Err(e) => return Err(e.into()),
        };
        f.write_all(record.encode().as_bytes())?;
        f.sync_all()?;
        #[cfg(unix)]
        sync_dir(&dir)?;
        f.seek(SeekFrom::Start(0))?;
        confirm(&read_all(&mut f)?, record)
    }

    fn append(&self, udid: &Udid, apply: &ApplyId, record: &Record) -> Result<(), StoreError> {
        let path = self.journal_path(udid, apply)?;
        let mut f = private_options().read(true).write(true).open(&path)?;
        let bytes = read_all(&mut f)?;
        let at = append_point(&bytes, record)?;
        if at < bytes.len() {
            f.set_len(at as u64)?;
        }
        f.seek(SeekFrom::Start(at as u64))?;
        f.write_all(record.encode().as_bytes())?;
        f.sync_all()?;
        f.seek(SeekFrom::Start(0))?;
        confirm(&read_all(&mut f)?, record)
    }

    fn records(&self, udid: &Udid, apply: &ApplyId) -> Result<Vec<Record>, StoreError> {
        match read_capped(&self.journal_path(udid, apply)?)? {
            Some(bytes) => Ok(decode_journal(&bytes)?),
            None => Ok(Vec::new()),
        }
    }

    fn applies(&self, udid: &Udid) -> Result<Vec<ApplyId>, StoreError> {
        let entries = match std::fs::read_dir(self.journal_dir(udid)?) {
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
        match read_capped(&self.phone(udid)?.join("pins.ledger"))? {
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
        let dir = self.phone(book.udid())?;
        private_dirs(&dir)?;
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
        #[cfg(unix)]
        sync_dir(&dir)?;
        Ok(())
    }
}
